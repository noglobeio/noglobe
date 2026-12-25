//! The object data path: payload in, durable chunks and one atomic metadata
//! commit; metadata out, verified bytes.
//!
//! Writes follow the publication protocol of ADR-004: intent → chunks
//! (written to staging, fsynced, linked) → metadata commit. Until the commit
//! nothing is visible, and a failed write removes what it wrote. Memory per
//! transfer is bounded by a few batches of [`BATCH`] bytes regardless of the
//! object size.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use bytes::Bytes;
use futures_util::StreamExt;
use noglobe_chunk::{ChunkReader, ChunkStore, ChunkWriter};
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::{ChunkId, DiskId, IntentId, NodeId, ObjectId, UploadId};
use noglobe_core::manifest::{
    BucketRecord, ChunkLayout, ChunkRef, MANIFEST_FORMAT_VERSION, MultipartUpload, ObjectData,
    ObjectManifest, PartManifest, UploadedPart,
};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::{DurabilityPolicy, Redundancy};
use noglobe_core::time::Timestamp;
use noglobe_core::topology::{FailureDomainLevel, PlacementTarget};
use noglobe_meta::{Command, CommandError, MetaError, WriteCondition};
use noglobe_s3::checksum::{self, Hasher};
use noglobe_s3::chunked::Decoder;
use noglobe_s3::{Code, S3Error};
use tokio::task::JoinHandle;

use crate::state::AppState;

/// Bytes handed to the disk thread at a time.
const BATCH: usize = 1024 * 1024;
const MIN_CHUNK: u64 = 8 * 1024 * 1024;
const MAX_CHUNK: u64 = 256 * 1024 * 1024;
/// A client that sends nothing for this long is disconnected.
const IDLE: Duration = Duration::from_secs(60);
const INTENT_TTL_NANOS: i64 = 24 * 3600 * 1_000_000_000;
/// Largest single PUT or part.
pub const MAX_PUT: u64 = 5 * 1024 * 1024 * 1024;

pub fn internal(e: impl std::fmt::Display) -> S3Error {
    tracing::error!(error = %e, "internal error in the object path");
    Code::InternalError.into()
}

pub fn meta_error(e: MetaError) -> S3Error {
    match e {
        MetaError::NotLeader { .. } | MetaError::Unavailable(_) => S3Error::new(
            Code::SlowDown,
            "metadata is temporarily unavailable; please retry",
        ),
        other => internal(other),
    }
}

pub fn command_error(e: CommandError) -> S3Error {
    match e {
        CommandError::NoSuchBucket => Code::NoSuchBucket.into(),
        CommandError::BucketAlreadyExists => Code::BucketAlreadyOwnedByYou.into(),
        CommandError::BucketNotEmpty => Code::BucketNotEmpty.into(),
        CommandError::PreconditionFailed => Code::PreconditionFailed.into(),
        CommandError::NoSuchUpload => Code::NoSuchUpload.into(),
        CommandError::InvalidPart(_) => Code::InvalidPart.into(),
        CommandError::PartTooSmall(_) => Code::EntityTooSmall.into(),
        CommandError::ObjectTooLarge => Code::EntityTooLarge.into(),
        CommandError::InvalidBucketPolicy(m) => S3Error::new(Code::MalformedPolicy, m),
        CommandError::NoSuchIntent => S3Error::new(
            Code::RequestTimeout,
            "the upload took too long and was abandoned",
        ),
        other => internal(other),
    }
}

/// Run a metadata command, mapping both failure kinds.
pub async fn commit(state: &AppState, c: Command) -> Result<noglobe_meta::Outcome, S3Error> {
    state
        .meta
        .write(c)
        .await
        .map_err(meta_error)?
        .map_err(command_error)
}

/// The only node of a standalone deployment, identified by its cluster.
pub fn node_id(stores: &[ChunkStore]) -> NodeId {
    stores
        .first()
        .map(|s| NodeId::from_bytes(*s.disk().superblock().cluster_id.as_bytes()))
        .unwrap_or_else(NodeId::generate)
}

/// Default durability of new buckets (ADR-005): two copies on different
/// disks when there are at least two, else a single copy.
pub fn default_policy(disks: usize) -> DurabilityPolicy {
    if disks < 2 {
        return DurabilityPolicy::SINGLE_COPY;
    }
    DurabilityPolicy {
        redundancy: Redundancy::Replicated {
            copies: 2,
            write_quorum: 2,
        },
        spread: FailureDomainLevel::Disk,
    }
}

// ------------------------------------------------------------- payload in

/// Everything the client claims about its payload, checked at the end.
#[derive(Debug)]
pub struct Verifier {
    md5: Hasher,
    sha256: Option<(Hasher, [u8; 32])>,
    checksum: Option<(ChecksumAlgorithm, Hasher)>,
    want_checksum: Option<Checksum>,
    want_md5: Option<Checksum>,
}

impl Verifier {
    /// `algorithm` without `want` means the value arrives in the trailer.
    pub fn new(
        sha256: Option<[u8; 32]>,
        md5: Option<Checksum>,
        algorithm: Option<ChecksumAlgorithm>,
        want: Option<Checksum>,
    ) -> Self {
        Self {
            md5: Hasher::md5(),
            sha256: sha256.map(|s| (Hasher::sha256(), s)),
            checksum: algorithm.and_then(|a| Some((a, Hasher::new(a)?))),
            want_checksum: want,
            want_md5: md5,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.md5.update(data);
        if let Some((h, _)) = &mut self.sha256 {
            h.update(data);
        }
        if let Some((_, h)) = &mut self.checksum {
            h.update(data);
        }
    }

    /// Returns the MD5 and the verified client checksum.
    fn finish(
        self,
        trailers: &[(String, String)],
    ) -> Result<(Checksum, Option<Checksum>), S3Error> {
        if let Some((h, want)) = self.sha256
            && h.finish().digest != want
        {
            return Err(Code::XAmzContentSHA256Mismatch.into());
        }
        let md5 = self.md5.finish();
        if self.want_md5.is_some_and(|w| w != md5) {
            return Err(Code::BadDigest.into());
        }
        let Some((algorithm, h)) = self.checksum else {
            return Ok((md5, None));
        };
        let want = match self.want_checksum {
            Some(w) => w,
            None => {
                let name = checksum::header_name(algorithm).unwrap_or_default();
                let (_, v) = trailers.iter().find(|(k, _)| k == name).ok_or_else(|| {
                    S3Error::new(Code::InvalidRequest, format!("missing trailer {name}"))
                })?;
                checksum::parse_base64(algorithm, v)?
            }
        };
        let got = h.finish();
        if got != want {
            return Err(Code::BadDigest.into());
        }
        Ok((md5, Some(got)))
    }
}

/// A request body, decoded and length-checked as it arrives.
#[derive(Debug)]
pub struct Payload {
    body: BodyDataStream,
    decoder: Option<Decoder>,
    /// Decoded length announced by the client.
    pub len: u64,
    seen: u64,
    pub verifier: Verifier,
}

impl Payload {
    pub fn new(body: Body, decoder: Option<Decoder>, len: u64, verifier: Verifier) -> Self {
        Self {
            body: body.into_data_stream(),
            decoder,
            len,
            seen: 0,
            verifier,
        }
    }

    async fn next(&mut self, out: &mut Vec<Bytes>) -> Result<bool, S3Error> {
        let frame = match tokio::time::timeout(IDLE, self.body.next()).await {
            Err(_) => return Err(Code::RequestTimeout.into()),
            Ok(None) => return Ok(false),
            Ok(Some(Err(e))) => {
                tracing::debug!(error = %e, "client aborted the upload");
                return Err(Code::IncompleteBody.into());
            }
            Ok(Some(Ok(b))) => b,
        };
        let start = out.len();
        match &mut self.decoder {
            Some(d) => d.feed(frame, out)?,
            None => out.push(frame),
        }
        self.seen += out[start..].iter().map(|b| b.len() as u64).sum::<u64>();
        if self.seen > self.len {
            return Err(Code::IncompleteBody.into());
        }
        Ok(true)
    }

    fn trailers(&mut self) -> Result<Vec<(String, String)>, S3Error> {
        if self.seen != self.len {
            return Err(Code::IncompleteBody.into());
        }
        self.decoder.take().map_or(Ok(Vec::new()), Decoder::finish)
    }

    /// Read a small document into memory.
    pub async fn collect(mut self, limit: u64) -> Result<Vec<u8>, S3Error> {
        if self.len > limit {
            return Err(Code::EntityTooLarge.into());
        }
        let (mut data, mut frames) = (Vec::new(), Vec::new());
        while self.next(&mut frames).await? {
            for b in frames.drain(..) {
                self.verifier.update(&b);
                data.extend_from_slice(&b);
            }
        }
        let trailers = self.trailers()?;
        self.verifier.finish(&trailers)?;
        Ok(data)
    }
}

/// Where the bytes of a new object come from.
#[derive(Debug)]
pub enum Source {
    Client(Box<Payload>),
    Copy(Box<ObjectReader>),
}

impl Source {
    fn len(&self) -> u64 {
        match self {
            Self::Client(p) => p.len,
            Self::Copy(r) => r.remaining,
        }
    }

    async fn next(&mut self, out: &mut Vec<Bytes>) -> Result<bool, S3Error> {
        match self {
            Self::Client(p) => p.next(out).await,
            Self::Copy(r) => match r.next().await {
                Some(b) => {
                    out.push(b?);
                    Ok(true)
                }
                None => Ok(false),
            },
        }
    }
}

// ------------------------------------------------------------- chunks out

struct OpenChunk {
    id: ChunkId,
    writers: Vec<(DiskId, ChunkWriter)>,
    len: u64,
}

/// Splits a payload into chunks and writes every replica. Runs on blocking
/// threads.
struct Sink {
    state: Arc<AppState>,
    object_id: ObjectId,
    intent_id: IntentId,
    copies: usize,
    quorum: usize,
    chunk_size: u64,
    verifier: Verifier,
    open: Option<OpenChunk>,
    chunks: Vec<ChunkRef>,
    size: u64,
}

impl Sink {
    fn open_chunk(&self) -> Result<OpenChunk, S3Error> {
        let id = ChunkId::generate();
        let stores = &self.state.stores;
        let first = usize::from(id.as_bytes()[0]) % stores.len().max(1);
        let mut writers = Vec::with_capacity(self.copies);
        for i in 0..stores.len() {
            if writers.len() == self.copies {
                break;
            }
            let s = &stores[(first + i) % stores.len()];
            match s.create(id, self.object_id, self.intent_id, self.chunk_size) {
                Ok(w) => writers.push((s.disk().superblock().disk_id, w)),
                Err(e) => {
                    tracing::warn!(error = %e, disk = %s.disk().layout().root().display(), "cannot create chunk");
                }
            }
        }
        self.require(writers.len())?;
        Ok(OpenChunk {
            id,
            writers,
            len: 0,
        })
    }

    fn require(&self, replicas: usize) -> Result<(), S3Error> {
        if replicas < self.quorum {
            return Err(internal(format!(
                "only {replicas} of {} required replicas could be written",
                self.quorum
            )));
        }
        Ok(())
    }

    fn write(&mut self, mut data: &[u8]) -> Result<(), S3Error> {
        self.verifier.update(data);
        self.size += data.len() as u64;
        while !data.is_empty() {
            let mut c = match self.open.take() {
                Some(c) => c,
                None => self.open_chunk()?,
            };
            let room = usize::try_from(self.chunk_size - c.len).unwrap_or(usize::MAX);
            let (now, rest) = data.split_at(room.min(data.len()));
            c.writers.retain_mut(|(disk, w)| match w.write(now) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(error = %e, disk_id = %disk, "chunk write failed");
                    false
                }
            });
            self.require(c.writers.len())?;
            c.len += now.len() as u64;
            data = rest;
            if c.len == self.chunk_size {
                self.close(c)?;
            } else {
                self.open = Some(c);
            }
        }
        Ok(())
    }

    /// Make every replica durable.
    fn close(&mut self, c: OpenChunk) -> Result<(), S3Error> {
        let results: Vec<_> = std::thread::scope(|s| {
            let jobs: Vec<_> = c
                .writers
                .into_iter()
                .map(|(disk, w)| (disk, s.spawn(move || w.finish())))
                .collect();
            jobs.into_iter()
                .map(|(d, j)| (d, j.join()))
                .collect::<Vec<_>>()
        });
        let mut digest = None;
        let mut replicas = Vec::new();
        for (disk_id, r) in results {
            match r {
                Ok(Ok(info)) => {
                    digest = Some(info.digest);
                    replicas.push(PlacementTarget {
                        node_id: self.state.node_id,
                        disk_id,
                    });
                }
                Ok(Err(e)) => tracing::warn!(error = %e, %disk_id, "chunk not durable"),
                Err(_) => tracing::error!(%disk_id, "chunk writer panicked"),
            }
        }
        let durable = replicas.len();
        if let Some(digest) = digest {
            // Recorded even below quorum, so `discard` removes it.
            self.chunks.push(ChunkRef {
                chunk_id: c.id,
                offset: self.chunks.last().map_or(0, |p| p.offset + p.len),
                len: c.len,
                digest,
                layout: ChunkLayout::Replicated { replicas },
            });
        }
        self.require(durable)
    }

    /// Remove everything written so far; nothing refers to it.
    fn discard(self) {
        drop(self.open);
        remove_chunks(&self.state, &self.chunks);
    }
}

fn remove_chunks(state: &AppState, chunks: &[ChunkRef]) {
    for c in chunks {
        for s in &state.stores {
            if let Err(e) = s.remove(c.chunk_id) {
                tracing::warn!(error = %e, chunk_id = %c.chunk_id, "failed upload left a chunk behind");
            }
        }
    }
}

/// Hands batches to one blocking job at a time while the next batch is
/// being received.
struct Pump {
    job: Option<JoinHandle<(Sink, Result<(), S3Error>)>>,
    idle: Option<Sink>,
}

impl Pump {
    async fn settle(&mut self) -> Result<(), S3Error> {
        if let Some(j) = self.job.take() {
            let (sink, r) = j.await.map_err(internal)?;
            self.idle = Some(sink);
            r?;
        }
        Ok(())
    }

    async fn push(&mut self, batch: Vec<Bytes>) -> Result<(), S3Error> {
        self.settle().await?;
        let mut sink = self.idle.take().ok_or_else(|| internal("lost writer"))?;
        self.job = Some(tokio::task::spawn_blocking(move || {
            let r = batch.iter().try_for_each(|b| sink.write(b));
            (sink, r)
        }));
        Ok(())
    }
}

/// Durable, still invisible payload.
#[derive(Debug)]
struct Stored {
    size: u64,
    md5: Checksum,
    checksum: Option<Checksum>,
    chunks: Vec<ChunkRef>,
}

/// Chunk length for a payload: large payloads use larger chunks so the
/// manifest stays small.
fn chunk_size(len: u64) -> u64 {
    (len / 8)
        .checked_next_power_of_two()
        .unwrap_or(MAX_CHUNK)
        .clamp(MIN_CHUNK, MAX_CHUNK)
}

async fn store(
    state: &Arc<AppState>,
    mut source: Source,
    object_id: ObjectId,
    intent_id: IntentId,
    policy: DurabilityPolicy,
) -> Result<Stored, S3Error> {
    let Redundancy::Replicated {
        copies,
        write_quorum,
    } = policy.redundancy
    else {
        return Err(S3Error::new(
            Code::NotImplemented,
            "erasure-coded buckets are not implemented",
        ));
    };
    let verifier = match &mut source {
        Source::Client(p) => {
            std::mem::replace(&mut p.verifier, Verifier::new(None, None, None, None))
        }
        Source::Copy(_) => Verifier::new(None, None, None, None),
    };
    let mut pump = Pump {
        job: None,
        idle: Some(Sink {
            state: state.clone(),
            object_id,
            intent_id,
            copies: usize::from(copies),
            quorum: usize::from(write_quorum),
            chunk_size: chunk_size(source.len()),
            verifier,
            open: None,
            chunks: Vec::new(),
            size: 0,
        }),
    };
    let received = async {
        let (mut batch, mut queued) = (Vec::new(), 0usize);
        loop {
            let before = batch.len();
            let more = source.next(&mut batch).await?;
            queued += batch[before..].iter().map(Bytes::len).sum::<usize>();
            if queued >= BATCH || (!more && queued > 0) {
                pump.push(std::mem::take(&mut batch)).await?;
                queued = 0;
            }
            if !more {
                break;
            }
        }
        pump.settle().await?;
        match &mut source {
            Source::Client(p) => p.trailers(),
            Source::Copy(_) => Ok(Vec::new()),
        }
    }
    .await;
    // Whatever happened, get the writer back so it can clean up.
    let settled = pump.settle().await;
    let mut sink = pump.idle.take().ok_or_else(|| internal("lost writer"))?;
    let trailers = match received.and_then(|t| settled.map(|()| t)) {
        Ok(t) => t,
        Err(e) => {
            let _ = tokio::task::spawn_blocking(move || sink.discard()).await;
            return Err(e);
        }
    };
    tokio::task::spawn_blocking(move || {
        // Verify before the last fsync: a corrupt upload fails fast.
        let v = std::mem::replace(&mut sink.verifier, Verifier::new(None, None, None, None));
        let r = v.finish(&trailers).and_then(|sums| {
            if let Some(c) = sink.open.take() {
                sink.close(c)?;
            }
            Ok(sums)
        });
        match r {
            Ok((md5, checksum)) => Ok(Stored {
                size: sink.size,
                md5,
                checksum,
                chunks: std::mem::take(&mut sink.chunks),
            }),
            Err(e) => {
                sink.discard();
                Err(e)
            }
        }
    })
    .await
    .map_err(internal)?
}

/// Intent → payload → `publish` command, with cleanup on failure.
async fn write_with_intent<T>(
    state: &Arc<AppState>,
    (bucket, key): (&BucketName, &ObjectKey),
    source: Source,
    object_id: ObjectId,
    policy: DurabilityPolicy,
    publish: impl FnOnce(IntentId, Stored) -> (Command, T),
) -> Result<T, S3Error> {
    let _slot = state
        .uploads
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::SlowDown)?;
    let intent_id = IntentId::generate();
    commit(
        state,
        Command::BeginIntent {
            intent_id,
            bucket: bucket.clone(),
            key: key.clone(),
            expires_at: Timestamp(state.clock.now().0.saturating_add(INTENT_TTL_NANOS)),
        },
    )
    .await?;
    let e = match store(state, source, object_id, intent_id, policy).await {
        Ok(stored) => {
            let chunks = stored.chunks.clone();
            let (cmd, out) = publish(intent_id, stored);
            match state.meta.write(cmd).await {
                Ok(Ok(_)) => return Ok(out),
                // Refused: the chunks can never become visible.
                Ok(Err(e)) => {
                    let s = state.clone();
                    let _ = tokio::task::spawn_blocking(move || remove_chunks(&s, &chunks)).await;
                    command_error(e)
                }
                // The outcome is unknown, so nothing may be deleted. If the
                // commit did not happen, the intent expires and its chunks
                // are collected.
                Err(e) => return Err(meta_error(e)),
            }
        }
        Err(e) => e,
    };
    let abort = Command::AbortIntent {
        intent_id,
        bucket: bucket.clone(),
        key: key.clone(),
        at: state.clock.now(),
    };
    if let Ok(Ok(_)) = state.meta.write(abort).await {
        let done = Command::FinishAborted {
            intents: vec![intent_id],
        };
        if let Err(e) = state.meta.write(done).await {
            tracing::warn!(error = %e, "aborted intent left for the collector");
        }
    }
    Err(e)
}

/// Descriptive attributes of a new object.
#[derive(Debug, Clone, Default)]
pub struct Attributes {
    pub content_type: Option<String>,
    pub user_metadata: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}

/// What a finished write reports back to the client.
#[derive(Debug, Clone)]
pub struct Written {
    pub etag: String,
    pub checksum: Option<Checksum>,
    pub at: Timestamp,
}

fn quoted(md5: &Checksum) -> String {
    format!("\"{}\"", data_encoding::HEXLOWER.encode(&md5.digest))
}

/// Store and publish one object. Runs to completion even if the caller is
/// dropped (client disconnect), so cleanup always happens.
pub async fn put(
    state: Arc<AppState>,
    bucket: BucketRecord,
    key: ObjectKey,
    attributes: Attributes,
    condition: Option<WriteCondition>,
    source: Source,
) -> Result<Written, S3Error> {
    tokio::spawn(async move {
        let object_id = ObjectId::generate();
        let policy = bucket.default_policy;
        let at = state.clock.now();
        let target = (&bucket.name, &key);
        write_with_intent(&state, target, source, object_id, policy, |intent_id, s| {
            let written = Written {
                etag: quoted(&s.md5),
                checksum: s.checksum.clone(),
                at,
            };
            let parts = if s.size == 0 {
                Vec::new()
            } else {
                vec![PartManifest {
                    part_number: 1,
                    size: s.size,
                    md5: s.md5,
                    chunks: s.chunks,
                }]
            };
            let data = ObjectData {
                etag: written.etag.clone(),
                content_type: attributes.content_type,
                user_metadata: attributes.user_metadata,
                headers: attributes.headers,
                checksums: s.checksum.into_iter().collect(),
                manifest: ObjectManifest {
                    format_version: MANIFEST_FORMAT_VERSION,
                    object_id,
                    size: s.size,
                    policy,
                    parts,
                },
            };
            let cmd = Command::PublishVersion {
                intent_id,
                bucket: bucket.name.clone(),
                key: key.clone(),
                created_at: at,
                data: Box::new(data),
                condition,
            };
            (cmd, written)
        })
        .await
    })
    .await
    .map_err(internal)?
}

/// Store one part of a multipart upload.
pub async fn put_part(
    state: Arc<AppState>,
    upload: MultipartUpload,
    part_number: u32,
    source: Source,
) -> Result<Written, S3Error> {
    tokio::spawn(async move {
        let at = state.clock.now();
        let object_id = MultipartUpload::object_id(upload.upload_id);
        let target = (&upload.bucket, &upload.key);
        write_with_intent(
            &state,
            target,
            source,
            object_id,
            upload.policy,
            |intent_id, s| {
                let written = Written {
                    etag: quoted(&s.md5),
                    checksum: s.checksum.clone(),
                    at,
                };
                let cmd = Command::PutPart {
                    intent_id,
                    bucket: upload.bucket.clone(),
                    key: upload.key.clone(),
                    upload_id: upload.upload_id,
                    part: Box::new(UploadedPart {
                        manifest: PartManifest {
                            part_number,
                            size: s.size,
                            md5: s.md5,
                            chunks: s.chunks,
                        },
                        checksum: s.checksum,
                        uploaded_at: at,
                    }),
                };
                (cmd, written)
            },
        )
        .await
    })
    .await
    .map_err(internal)?
}

/// Look up an upload or fail like S3.
pub async fn upload(
    state: &AppState,
    bucket: &BucketName,
    key: &ObjectKey,
    id: UploadId,
) -> Result<MultipartUpload, S3Error> {
    let (b, k) = (bucket.clone(), key.clone());
    state
        .meta
        .read(move |v| v.upload(&b, &k, id))
        .await
        .map_err(meta_error)?
        .ok_or_else(|| Code::NoSuchUpload.into())
}

// ------------------------------------------------------------- bytes out

#[derive(Debug)]
struct Segment {
    chunk: ChunkRef,
    offset: u64,
    len: u64,
}

/// Streams a byte range of an object, verifying every block. A replica that
/// is missing or damaged is skipped in favour of the next one.
#[derive(Debug)]
pub struct ObjectReader {
    state: Arc<AppState>,
    segments: std::collections::VecDeque<Segment>,
    open: Option<(DiskId, ChunkReader)>,
    failed: Vec<DiskId>,
    pub remaining: u64,
}

impl ObjectReader {
    pub fn new(state: Arc<AppState>, data: &ObjectData, start: u64, len: u64) -> Self {
        let (mut segments, mut base) = (std::collections::VecDeque::new(), 0u64);
        let end = start + len;
        for p in &data.manifest.parts {
            for c in &p.chunks {
                let from = start.max(base);
                let to = end.min(base + c.len);
                if from < to {
                    segments.push_back(Segment {
                        chunk: c.clone(),
                        offset: from - base,
                        len: to - from,
                    });
                }
                base += c.len;
            }
        }
        Self {
            state,
            segments,
            open: None,
            failed: Vec::new(),
            remaining: len,
        }
    }

    /// The next piece, at most [`BATCH`] bytes.
    pub async fn next(&mut self) -> Option<Result<Bytes, S3Error>> {
        let seg = self.segments.front_mut()?;
        let take = seg.len.min(BATCH as u64);
        let (state, chunk, offset) = (self.state.clone(), seg.chunk.clone(), seg.offset);
        let (mut open, mut failed) = (self.open.take(), std::mem::take(&mut self.failed));
        let done = tokio::task::spawn_blocking(move || {
            let r = read_piece(&state, &chunk, offset, take, &mut open, &mut failed);
            (r, open, failed)
        })
        .await;
        let r = match done {
            Ok((r, open, failed)) => {
                self.open = open;
                self.failed = failed;
                r
            }
            Err(e) => Err(internal(e)),
        };
        match r {
            Ok(data) => {
                seg.offset += take;
                seg.len -= take;
                self.remaining -= take;
                if seg.len == 0 {
                    self.segments.pop_front();
                    self.open = None;
                    self.failed.clear();
                }
                Some(Ok(data.into()))
            }
            Err(e) => {
                self.segments.clear();
                Some(Err(e))
            }
        }
    }

    /// Response body. The first piece is read now, so a damaged object fails
    /// with an error document instead of a broken transfer.
    pub async fn into_body(mut self) -> Result<Body, S3Error> {
        let Some(first) = self.next().await else {
            return Ok(Body::empty());
        };
        let first = futures_util::stream::once(std::future::ready(Ok(first?)));
        let rest = futures_util::stream::unfold(self, |mut r| async {
            let piece = r.next().await?;
            // An error ends the connection early, which the client notices
            // because Content-Length is not reached.
            Some((piece.map_err(std::io::Error::other), r))
        });
        Ok(Body::from_stream(first.chain(rest)))
    }
}

fn read_piece(
    state: &AppState,
    chunk: &ChunkRef,
    offset: u64,
    len: u64,
    open: &mut Option<(DiskId, ChunkReader)>,
    failed: &mut Vec<DiskId>,
) -> Result<Vec<u8>, S3Error> {
    let ChunkLayout::Replicated { replicas } = &chunk.layout else {
        return Err(internal("unsupported chunk layout"));
    };
    loop {
        let (disk, mut reader) = match open.take() {
            Some(r) => r,
            None => {
                let next = replicas.iter().map(|t| t.disk_id).find_map(|d| {
                    let s = state
                        .stores
                        .iter()
                        .find(|s| s.disk().superblock().disk_id == d)?;
                    (!failed.contains(&d)).then_some((d, s))
                });
                let Some((disk, store)) = next else {
                    return Err(internal(format!(
                        "no readable replica of chunk {}",
                        chunk.chunk_id
                    )));
                };
                match store.open(chunk.chunk_id) {
                    Ok(r) if r.len() == chunk.len && r.digest() == chunk.digest => (disk, r),
                    Ok(_) => {
                        tracing::error!(chunk_id = %chunk.chunk_id, disk_id = %disk, "chunk does not match its manifest");
                        failed.push(disk);
                        continue;
                    }
                    Err(e) => {
                        tracing::error!(error = %e, disk_id = %disk, "replica unreadable");
                        failed.push(disk);
                        continue;
                    }
                }
            }
        };
        // A fresh buffer per attempt: a failed read may leave partial data.
        let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(BATCH));
        match reader.read_range(offset, len, &mut buf) {
            Ok(()) => {
                *open = Some((disk, reader));
                return Ok(buf);
            }
            Err(e) => {
                tracing::error!(error = %e, disk_id = %disk, "replica failed verification");
                failed.push(disk);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_sizes_keep_manifests_small() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(chunk_size(0), 8 * MIB);
        assert_eq!(chunk_size(64 * MIB), 8 * MIB);
        assert_eq!(chunk_size(MAX_PUT), 256 * MIB);
        assert_eq!(chunk_size(u64::MAX), 256 * MIB);
        for len in [1, 100 * MIB, 525 * MIB, MAX_PUT] {
            assert!(len.div_ceil(chunk_size(len)) <= 20);
        }
    }
}
