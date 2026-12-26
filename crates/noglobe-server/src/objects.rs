//! The object data path: payload in, durable chunks and one atomic metadata
//! commit; metadata out, verified bytes.
//!
//! Writes follow the publication protocol of ADR-004: intent → chunks
//! (written to staging, fsynced, linked) → metadata commit. The intent is
//! committed while payload is already being staged, but always before the
//! first chunk leaves staging, so every finished chunk file is accounted
//! for. Until the publishing commit nothing is visible, and a failed write
//! removes what it wrote. Memory per transfer is bounded by a few batches of
//! [`BATCH`] bytes regardless of the object size.
//!
//! Objects up to [`INLINE_MAX`] bytes skip all of that: their payload is
//! part of the publishing commit, which is one fsync (shared with concurrent
//! commits) on each metadata replica.
//!
//! In a cluster a replica may live on another node; the writer and reader
//! below treat both kinds alike.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use bytes::Bytes;
use futures_util::StreamExt;
use noglobe_chunk::{ChunkReader, ChunkStore, ChunkWriter, PACK_MAX};
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::{ChunkId, DiskId, IntentId, NodeId, ObjectId, UploadId};
use noglobe_core::manifest::{
    BucketRecord, ChunkLayout, ChunkRef, MANIFEST_FORMAT_VERSION, MultipartUpload, ObjectData,
    ObjectManifest, PartManifest, UploadedPart,
};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::{DurabilityPolicy, Redundancy};
use noglobe_core::time::Timestamp;
use noglobe_core::topology::FailureDomainLevel;
use noglobe_disk::pool::Pooled;
use noglobe_meta::{Command, CommandError, MetaError, RaftNodeId, WriteCondition};
use noglobe_s3::checksum::{self, Hasher};
use noglobe_s3::chunked::Decoder;
use noglobe_s3::md5::Md5;
use noglobe_s3::{Code, S3Error};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::cluster::{NewChunk, Peer, RemoteWriter};
use crate::state::{AppState, UPLOAD_UNIT};

/// Bytes handed to the disk thread at a time.
const BATCH: usize = 1024 * 1024;
const MIN_CHUNK: u64 = 8 * 1024 * 1024;
const MAX_CHUNK: u64 = 256 * 1024 * 1024;
/// Largest object stored in the metadata itself.
pub const INLINE_MAX: u64 = 16 * 1024;
/// Below this, splitting work across threads costs more than it saves.
const PARALLEL: usize = 256 * 1024;
/// A client that sends nothing for this long is disconnected.
const IDLE: Duration = Duration::from_secs(60);
/// The same for a small upload, for which memory is reserved.
const IDLE_SMALL: Duration = Duration::from_secs(20);
const INTENT_TTL_NANOS: i64 = 24 * 3600 * 1_000_000_000;
/// Largest single PUT or part.
pub const MAX_PUT: u64 = 5 * 1024 * 1024 * 1024;

/// Longest wait of an upload for its turn.
const UPLOAD_WAIT: Duration = Duration::from_secs(20);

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

/// Identity of a node in chunk placements: the cluster id, combined with the
/// member number for every member but the first.
pub fn node_id(stores: &[ChunkStore], member: RaftNodeId) -> NodeId {
    stores.first().map_or_else(NodeId::generate, |s| {
        let mut id = *s.disk().superblock().cluster_id.as_bytes();
        for (b, m) in id[8..].iter_mut().zip((member - 1).to_be_bytes()) {
            *b ^= m;
        }
        NodeId::from_bytes(id)
    })
}

/// Default durability of new buckets (ADR-005). In a cluster, up to three
/// copies on different nodes, two of which must be durable before a write
/// succeeds. On one node, two copies on different disks if there are at
/// least two, else a single copy.
pub fn default_policy(state: &AppState) -> DurabilityPolicy {
    let nodes = state.cluster.as_ref().map_or(1, |c| c.peers.len() + 1);
    let (copies, spread) = match (nodes, state.stores.len()) {
        (1, 1) => return DurabilityPolicy::SINGLE_COPY,
        (1, _) => (2, FailureDomainLevel::Disk),
        (2, _) => (2, FailureDomainLevel::Host),
        _ => (3, FailureDomainLevel::Host),
    };
    DurabilityPolicy {
        redundancy: Redundancy::Replicated {
            copies,
            write_quorum: 2,
        },
        spread,
    }
}

// -------------------------------------------------------------- placement

/// A disk that can be reached right now.
#[derive(Debug, Clone)]
pub enum Place {
    /// Index into [`AppState::stores`].
    Here(usize),
    There(Arc<Peer>),
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub disk: DiskId,
    pub node: RaftNodeId,
    pub place: Place,
}

/// Find a disk on this node or on a node that is known to hold it.
pub fn locate(state: &AppState, disk: DiskId) -> Option<Place> {
    if let Some(i) = state
        .stores
        .iter()
        .position(|s| s.disk().superblock().disk_id == disk)
    {
        return Some(Place::Here(i));
    }
    let peer = state.cluster.as_ref()?.owner(disk)?;
    Some(Place::There(peer.clone()))
}

/// Disks for the replicas of a chunk, best first: rendezvous hashing, one
/// disk per node before any node gets a second replica (which only policies
/// that spread over disks allow).
pub fn candidates(state: &AppState, chunk: ChunkId, spread: FailureDomainLevel) -> Vec<Candidate> {
    let me = state.meta.id();
    let lost = state
        .lost_disks
        .read()
        .map(|l| l.clone())
        .unwrap_or_default();
    let mut all: Vec<_> = state
        .stores
        .iter()
        .enumerate()
        .map(|(i, s)| (s.disk().superblock().disk_id, me, Place::Here(i)))
        .collect();
    for p in state.cluster.iter().flat_map(|c| c.peers.values()) {
        if p.is_alive()
            && let Some(info) = p.info()
        {
            all.extend(
                info.disks
                    .iter()
                    .map(|d| (*d, p.id, Place::There(p.clone()))),
            );
        }
    }
    all.retain(|(d, ..)| !lost.contains(d));
    all.sort_by_cached_key(|(d, ..)| {
        *blake3::hash(&[&chunk.as_bytes()[..], d.as_bytes()].concat()).as_bytes()
    });
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for (disk, node, place) in all {
        let used = first.iter().any(|c: &Candidate| c.node == node);
        let c = Candidate { disk, node, place };
        if used { rest.push(c) } else { first.push(c) }
    }
    if spread == FailureDomainLevel::Disk {
        first.extend(rest);
    }
    first
}

/// Delete one replica. `false` means it may still exist.
pub fn remove_replica(state: &AppState, rt: &Handle, disk: DiskId, chunk: ChunkId) -> bool {
    remove_all(state, rt, &[(disk, chunk)])
}

// ------------------------------------------------------------- payload in

/// Everything the client claims about its payload, checked at the end.
#[derive(Debug)]
pub struct Verifier {
    md5: Md5,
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
            md5: Md5::default(),
            sha256: sha256.map(|s| (Hasher::sha256(), s)),
            checksum: algorithm.and_then(|a| Some((a, Hasher::new(a)?))),
            want_checksum: want,
            want_md5: md5,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.md5.update(data);
        self.update_rest(data);
    }

    /// Is there anything to compute besides the MD5?
    fn has_rest(&self) -> bool {
        self.sha256.is_some() || self.checksum.is_some()
    }

    /// Everything but the MD5, which [`crate::hashing`] computes.
    fn update_rest(&mut self, data: &[u8]) {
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
        let md5 = checksum::md5_checksum(self.md5);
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
        let patience = if self.len <= PACK_MAX {
            IDLE_SMALL
        } else {
            IDLE
        };
        let frame = match tokio::time::timeout(patience, self.body.next()).await {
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

    fn take_verifier(&mut self) -> Verifier {
        let none = Verifier::new(None, None, None, None);
        match self {
            Self::Client(p) => std::mem::replace(&mut p.verifier, none),
            Self::Copy(_) => none,
        }
    }

    fn trailers(&mut self) -> Result<Vec<(String, String)>, S3Error> {
        match self {
            Self::Client(p) => p.trailers(),
            Self::Copy(_) => Ok(Vec::new()),
        }
    }

    /// Receive a small payload completely and verify it.
    async fn collect(mut self, state: &AppState) -> Result<Small, S3Error> {
        let mut verifier = self.take_verifier();
        let len = usize::try_from(self.len()).unwrap_or(0);
        // One allocation of the right size: the pieces are parts of larger
        // buffers, which would stay in memory with them.
        let mut data = Vec::with_capacity(len);
        let mut pieces = Vec::new();
        while self.next(&mut pieces).await? {
            pieces.drain(..).for_each(|b| data.extend_from_slice(&b));
        }
        let trailers = self.trailers()?;
        let data = Bytes::from(data);
        let md5 = state
            .md5
            .update(std::mem::take(&mut verifier.md5), data.clone());
        verifier.md5 = md5.await.ok_or_else(|| internal("lost hasher"))?;
        let check = move || {
            let mut verifier = verifier;
            verifier.update_rest(&data);
            let digest = *blake3::hash(&data).as_bytes();
            let (md5, checksum) = verifier.finish(&trailers)?;
            Ok(Small {
                data,
                md5,
                checksum,
                digest,
            })
        };
        if len < PARALLEL {
            check()
        } else {
            tokio::task::spawn_blocking(check).await.map_err(internal)?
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

/// A verified payload in memory.
struct Small {
    data: Bytes,
    md5: Checksum,
    checksum: Option<Checksum>,
    /// BLAKE3
    digest: [u8; 32],
}

impl Small {
    fn digest(&self) -> Checksum {
        Checksum {
            algorithm: ChecksumAlgorithm::Blake3,
            digest: self.digest.to_vec(),
        }
    }
}

// ------------------------------------------------------------- chunks out

/// A replica being written.
enum Writer {
    Here(Box<ChunkWriter>),
    There(RemoteWriter),
}

impl Writer {
    fn open(state: &AppState, rt: &Handle, c: &Candidate, chunk: NewChunk) -> Result<Self, String> {
        match &c.place {
            Place::Here(i) => state.stores[*i]
                .create(chunk.id, chunk.object, chunk.intent, chunk.max)
                .map(|w| Self::Here(Box::new(w)))
                .map_err(|e| e.to_string()),
            Place::There(p) => Ok(Self::There(p.write_chunk(rt, c.disk, chunk))),
        }
    }

    fn write(&mut self, rt: &Handle, b: &Bytes) -> Result<(), String> {
        match self {
            Self::Here(w) => w.write(b).map_err(|e| e.to_string()),
            Self::There(w) => rt.block_on(w.write(b.clone())),
        }
    }

    /// Make the replica durable; returns the digest of what was stored.
    fn finish(self, rt: &Handle) -> Result<Checksum, String> {
        match self {
            Self::Here(w) => w.finish().map(|i| i.digest).map_err(|e| e.to_string()),
            Self::There(w) => rt.block_on(w.finish()),
        }
    }
}

/// Do `f` for each item at the same time. The calling thread does its share, so
/// a single item needs no other thread.
fn side_by_side<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<Option<R>> {
    let mut items = items.into_iter();
    let Some(last) = items.next_back() else {
        return Vec::new();
    };
    std::thread::scope(|s| {
        let f = &f;
        let jobs: Vec<_> = items.map(|t| s.spawn(move || f(t))).collect();
        let last = f(last);
        let others = jobs.into_iter().map(|j| j.join().ok());
        others.chain([Some(last)]).collect()
    })
}

struct OpenChunk {
    id: ChunkId,
    writers: Vec<(DiskId, Writer)>,
    len: u64,
}

/// Splits a payload into chunks and writes every replica. Runs on blocking
/// threads.
struct Sink {
    state: Arc<AppState>,
    rt: Handle,
    object_id: ObjectId,
    intent_id: IntentId,
    /// Resolves once the intent is committed; awaited before the first chunk
    /// is finished.
    intent: Option<oneshot::Receiver<Result<(), S3Error>>>,
    policy: DurabilityPolicy,
    copies: usize,
    quorum: usize,
    chunk_size: u64,
    open: Option<OpenChunk>,
    chunks: Vec<ChunkRef>,
    /// Every place a finished chunk file may exist.
    touched: Vec<(DiskId, ChunkId)>,
    size: u64,
}

impl Sink {
    fn open_chunk(&self) -> Result<OpenChunk, S3Error> {
        let chunk = NewChunk {
            id: ChunkId::generate(),
            object: self.object_id,
            intent: self.intent_id,
            max: self.chunk_size,
        };
        let mut writers = Vec::with_capacity(self.copies);
        for c in candidates(&self.state, chunk.id, self.policy.spread) {
            if writers.len() == self.copies {
                break;
            }
            match Writer::open(&self.state, &self.rt, &c, chunk) {
                Ok(w) => writers.push((c.disk, w)),
                Err(e) => tracing::warn!(error = %e, disk_id = %c.disk, "cannot create chunk"),
            }
        }
        require(self.quorum, writers.len())?;
        Ok(OpenChunk {
            id: chunk.id,
            writers,
            len: 0,
        })
    }

    fn write(&mut self, mut data: Bytes) -> Result<(), S3Error> {
        self.size += data.len() as u64;
        while !data.is_empty() {
            let mut c = match self.open.take() {
                Some(c) => c,
                None => self.open_chunk()?,
            };
            let room = usize::try_from(self.chunk_size - c.len).unwrap_or(usize::MAX);
            let now = data.split_to(room.min(data.len()));
            let (mut here, mut there) = (Vec::new(), Vec::new());
            for (disk, w) in &mut c.writers {
                match w {
                    Writer::Here(w) => here.push((*disk, w)),
                    Writer::There(w) => there.push((*disk, &*w)),
                }
            }
            // Other nodes receive the data while it is written here.
            let mut results = Vec::with_capacity(self.copies);
            if !there.is_empty() {
                let sent = there.into_iter().map(|(disk, w)| {
                    let now = now.clone();
                    async move { (disk, w.write(now).await) }
                });
                results.extend(self.rt.block_on(futures_util::future::join_all(sent)));
            }
            let write = |(disk, w): (DiskId, &mut Box<ChunkWriter>)| {
                (disk, w.write(&now).map_err(|e| e.to_string()))
            };
            if now.len() >= PARALLEL / 4 {
                results.extend(side_by_side(here, write).into_iter().flatten());
            } else {
                results.extend(here.into_iter().map(write));
            }
            // A writer without a result has panicked.
            c.writers
                .retain(|(disk, _)| match results.iter().find(|(d, _)| d == disk) {
                    Some((_, Ok(()))) => true,
                    Some((_, Err(e))) => {
                        tracing::warn!(error = %e, disk_id = %disk, "chunk write failed");
                        false
                    }
                    None => false,
                });
            require(self.quorum, c.writers.len())?;
            c.len += now.len() as u64;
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
        if let Some(intent) = self.intent.take() {
            let committed = self.rt.block_on(intent);
            committed.map_err(|_| internal("intent task ended"))??;
        }
        self.touched
            .extend(c.writers.iter().map(|(d, _)| (*d, c.id)));
        let (mut here, mut there) = (Vec::new(), Vec::new());
        for (disk, w) in c.writers {
            match w {
                Writer::Here(w) => here.push((disk, w)),
                Writer::There(w) => there.push((disk, w)),
            }
        }
        if !there.is_empty() {
            let ends = there.iter_mut().map(|(_, w)| w.end());
            self.rt.block_on(futures_util::future::join_all(ends));
        }
        let done = side_by_side(here, |(disk, w)| {
            let r = w.finish().map(|i| i.digest).map_err(|e| e.to_string());
            (disk, r)
        });
        let mut results: Vec<_> = done.into_iter().flatten().collect();
        if !there.is_empty() {
            let answers = there
                .into_iter()
                .map(|(disk, w)| async move { (disk, w.finish().await) });
            let answers = futures_util::future::join_all(answers);
            results.extend(self.rt.block_on(answers));
        }
        let mut digest: Option<Checksum> = None;
        let mut replicas = Vec::new();
        for (disk_id, r) in results {
            match r {
                Ok(d) if digest.as_ref().is_none_or(|have| *have == d) => {
                    digest = Some(d);
                    replicas.push(self.state.target(disk_id));
                }
                Ok(_) => tracing::error!(%disk_id, "a replica stored different bytes"),
                Err(e) => tracing::warn!(error = %e, %disk_id, "chunk not durable"),
            }
        }
        require(self.quorum, replicas.len())?;
        if let Some(digest) = digest {
            self.chunks.push(ChunkRef {
                chunk_id: c.id,
                offset: self.chunks.last().map_or(0, |p| p.offset + p.len),
                len: c.len,
                digest,
                layout: ChunkLayout::Replicated { replicas },
            });
        }
        Ok(())
    }

    /// Remove everything written so far; nothing refers to it. Returns
    /// whether that succeeded everywhere.
    fn discard(self) -> bool {
        drop(self.open);
        remove_all(&self.state, &self.rt, &self.touched)
    }
}

/// Try to delete every one of `replicas`; `true` if all are gone.
pub fn remove_all(state: &AppState, rt: &Handle, replicas: &[(DiskId, ChunkId)]) -> bool {
    remove_replicas(state, rt, replicas).is_empty()
}

/// Delete many replicas; returns those that may still exist.
pub fn remove_replicas(
    state: &AppState,
    rt: &Handle,
    replicas: &[(DiskId, ChunkId)],
) -> HashSet<(DiskId, ChunkId)> {
    let mut left = HashSet::new();
    let mut here: HashMap<usize, Vec<(DiskId, ChunkId)>> = HashMap::new();
    let mut there = Vec::new();
    for &(disk, chunk) in replicas {
        match locate(state, disk) {
            Some(Place::Here(i)) => here.entry(i).or_default().push((disk, chunk)),
            Some(Place::There(p)) => there.push((p, disk, chunk)),
            None => {
                left.insert((disk, chunk));
            }
        }
    }
    for (i, of_disk) in here {
        let ids: Vec<ChunkId> = of_disk.iter().map(|(_, c)| *c).collect();
        if let Err(e) = state.stores[i].remove_all(&ids) {
            tracing::warn!(error = %e, chunks = ids.len(), "cannot delete replicas now");
            left.extend(of_disk);
        }
    }
    // Several at once, so that the node can share flushes between them.
    let failed = rt.block_on(
        futures_util::stream::iter(there)
            .map(|(p, disk, chunk)| async move {
                let r = p.remove_chunk(disk, chunk).await;
                r.err().map(|e| (e, disk, chunk))
            })
            .buffer_unordered(32)
            .filter_map(std::future::ready)
            .collect::<Vec<_>>(),
    );
    for (e, disk, chunk) in failed {
        tracing::warn!(error = %e, disk_id = %disk, chunk_id = %chunk, "cannot delete a replica now");
        left.insert((disk, chunk));
    }
    left
}

type WriteJob = JoinHandle<(Sink, Result<(), S3Error>)>;

/// Hands batches to blocking jobs while the next batch is being received.
/// Hashing the payload and storing it run side by side.
struct Pump {
    writing: Option<WriteJob>,
    hashing: Option<JoinHandle<Option<Verifier>>>,
    sink: Option<Sink>,
    verifier: Option<Verifier>,
}

impl Pump {
    async fn settle(&mut self) -> Result<(), S3Error> {
        if let Some(j) = self.hashing.take() {
            let v = j.await.map_err(internal)?;
            self.verifier = Some(v.ok_or_else(|| internal("lost hasher"))?);
        }
        if let Some(j) = self.writing.take() {
            let (sink, r) = j.await.map_err(internal)?;
            self.sink = Some(sink);
            r?;
        }
        Ok(())
    }

    async fn push(&mut self, batch: Bytes) -> Result<(), S3Error> {
        self.settle().await?;
        let lost = || internal("lost writer");
        let mut sink = self.sink.take().ok_or_else(lost)?;
        let mut verifier = self.verifier.take().ok_or_else(lost)?;
        let (state, data) = (sink.state.clone(), batch.clone());
        self.hashing = Some(tokio::spawn(async move {
            let md5 = std::mem::take(&mut verifier.md5);
            let rest = verifier.has_rest().then(|| data.clone());
            let md5 = state.md5.update(md5, data);
            let rest = async {
                match rest {
                    Some(data) if data.len() >= PARALLEL => {
                        let job = tokio::task::spawn_blocking(move || {
                            verifier.update_rest(&data);
                            verifier
                        });
                        job.await.ok()
                    }
                    Some(data) => {
                        verifier.update_rest(&data);
                        Some(verifier)
                    }
                    None => Some(verifier),
                }
            };
            let (md5, verifier) = tokio::join!(md5, rest);
            let mut verifier = verifier?;
            verifier.md5 = md5?;
            Some(verifier)
        }));
        self.writing = Some(tokio::task::spawn_blocking(move || {
            let r = sink.write(batch);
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
    touched: Vec<(DiskId, ChunkId)>,
}

/// Chunk length for a payload: large payloads use larger chunks so the
/// manifest stays small.
fn chunk_size(len: u64) -> u64 {
    (len / 8)
        .checked_next_power_of_two()
        .unwrap_or(MAX_CHUNK)
        .clamp(MIN_CHUNK, MAX_CHUNK)
}

/// Receive and store a payload. On failure also tells whether everything it
/// wrote is gone again.
async fn store(
    state: &Arc<AppState>,
    mut source: Source,
    object_id: ObjectId,
    intent_id: IntentId,
    intent: oneshot::Receiver<Result<(), S3Error>>,
    policy: DurabilityPolicy,
) -> Result<Stored, (S3Error, bool)> {
    let Redundancy::Replicated {
        copies,
        write_quorum,
    } = policy.redundancy
    else {
        let e = S3Error::new(
            Code::NotImplemented,
            "erasure-coded buckets are not implemented",
        );
        return Err((e, true));
    };
    let (copies, quorum) = (usize::from(copies), usize::from(write_quorum));
    if (1..=PACK_MAX).contains(&source.len()) {
        let wanted = (copies, quorum);
        return store_small(state, source, object_id, intent_id, intent, policy, wanted).await;
    }
    let mut pump = Pump {
        writing: None,
        hashing: None,
        verifier: Some(source.take_verifier()),
        sink: Some(Sink {
            state: state.clone(),
            rt: Handle::current(),
            object_id,
            intent_id,
            intent: Some(intent),
            policy,
            copies,
            quorum,
            chunk_size: chunk_size(source.len()),
            open: None,
            chunks: Vec::new(),
            touched: Vec::new(),
            size: 0,
        }),
    };
    let received = async {
        // Batches are copied together: the pieces are parts of larger
        // buffers, and hashing is faster without seams.
        let (mut batch, mut pieces) = (Pooled::with_capacity(BATCH), Vec::new());
        while source.next(&mut pieces).await? {
            for mut b in pieces.drain(..) {
                while !b.is_empty() {
                    let now = b.split_to(b.len().min(BATCH - batch.len()));
                    batch.extend_from_slice(&now);
                    if batch.len() == BATCH {
                        let full = std::mem::replace(&mut batch, Pooled::with_capacity(BATCH));
                        pump.push(full.into_bytes()).await?;
                    }
                }
            }
        }
        if !batch.is_empty() {
            pump.push(batch.into_bytes()).await?;
        }
        pump.settle().await?;
        source.trailers()
    }
    .await;
    // Whatever happened, get the writer back so it can clean up.
    let settled = pump.settle().await;
    let Some(mut sink) = pump.sink.take() else {
        return Err((internal("lost writer"), false));
    };
    let verified = received.and_then(|trailers| {
        settled?;
        let v = pump
            .verifier
            .take()
            .ok_or_else(|| internal("lost hasher"))?;
        v.finish(&trailers)
    });
    let done = tokio::task::spawn_blocking(move || {
        // Verified before the last fsync: a corrupt upload fails fast.
        let r = verified.and_then(|sums| {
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
                touched: std::mem::take(&mut sink.touched),
            }),
            Err(e) => Err((e, sink.discard())),
        }
    });
    done.await.unwrap_or_else(|e| Err((internal(e), false)))
}

/// Like [`store`] for a payload that fits into a pack: no thread waits for
/// the network or the disk, and every replica is written at the same time.
async fn store_small(
    state: &Arc<AppState>,
    source: Source,
    object_id: ObjectId,
    intent_id: IntentId,
    intent: oneshot::Receiver<Result<(), S3Error>>,
    policy: DurabilityPolicy,
    (copies, quorum): (usize, usize),
) -> Result<Stored, (S3Error, bool)> {
    let begun = async {
        let small = source.collect(state).await?;
        intent.await.map_err(|_| internal("intent task ended"))??;
        Ok(small)
    };
    let small = begun.await.map_err(|e| (e, true))?;
    let chunk = NewChunk {
        id: ChunkId::generate(),
        object: object_id,
        intent: intent_id,
        max: PACK_MAX,
    };
    let digest = small.digest();
    let len = small.data.len() as u64;
    let mut all = candidates(state, chunk.id, policy.spread).into_iter();
    let (mut touched, mut replicas, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    // A replica that fails is replaced while there are other disks.
    while replicas.len() < copies {
        let round: Vec<_> = all.by_ref().take(copies - replicas.len()).collect();
        if round.is_empty() {
            break;
        }
        let mut jobs = futures_util::stream::FuturesUnordered::new();
        for c in round {
            touched.push((c.disk, chunk.id));
            let job = match c.place {
                Place::Here(i) => {
                    let (tx, rx) = oneshot::channel();
                    let done = Box::new(move |r| {
                        let _ = tx.send(r);
                    });
                    let ids = (chunk.id, chunk.object, chunk.intent);
                    state.stores[i].append(ids, small.digest, &[&small.data], done);
                    futures_util::future::Either::Left(async move {
                        let r = rx.await.map_err(|e| e.to_string());
                        r.and_then(|r| r.map_err(|e| e.to_string()))
                    })
                }
                Place::There(p) => {
                    let data = small.data.clone();
                    let want = digest.clone();
                    futures_util::future::Either::Right(async move {
                        match p.put_chunk(c.disk, chunk, data).await {
                            Ok(got) if got == want => Ok(()),
                            Ok(_) => Err("the node stored different bytes".into()),
                            Err(e) => Err(e.to_string()),
                        }
                    })
                }
            };
            jobs.push(async move { (c.disk, job.await) });
        }
        while let Some((disk, r)) = jobs.next().await {
            match r {
                Ok(()) => replicas.push(state.target(disk)),
                Err(e) => {
                    tracing::warn!(error = %e, disk_id = %disk, "chunk not durable");
                    failed.push((disk, chunk.id));
                }
            }
        }
    }
    if let Err(e) = require(quorum, replicas.len()) {
        let (s, rt) = (state.clone(), Handle::current());
        let gone = tokio::task::spawn_blocking(move || remove_all(&s, &rt, &touched)).await;
        return Err((e, gone.unwrap_or(false)));
    }
    if !failed.is_empty() {
        // It may exist after all, for example when only the answer was lost.
        let (s, rt) = (state.clone(), Handle::current());
        tokio::task::spawn_blocking(move || remove_all(&s, &rt, &failed));
    }
    Ok(Stored {
        size: len,
        md5: small.md5,
        checksum: small.checksum,
        chunks: vec![ChunkRef {
            chunk_id: chunk.id,
            offset: 0,
            len,
            digest,
            layout: ChunkLayout::Replicated { replicas },
        }],
        touched,
    })
}

/// Fails unless enough replicas could be written.
fn require(quorum: usize, replicas: usize) -> Result<(), S3Error> {
    if replicas < quorum {
        tracing::error!(
            replicas,
            required = quorum,
            "too few replicas can be written"
        );
        return Err(S3Error::new(
            Code::SlowDown,
            "not enough disks are available to store the object safely; please retry",
        ));
    }
    Ok(())
}

/// Wait for permission to receive an upload. The body is not read meanwhile,
/// so waiting clients cost next to no memory. They are served in order, and
/// turned away only when the wait would exceed what clients accept.
async fn upload_slot(
    state: &AppState,
    len: u64,
) -> Result<tokio::sync::OwnedSemaphorePermit, S3Error> {
    let slot = if len <= PACK_MAX {
        // The data, the record made of it, and bookkeeping.
        let units = (2 * len * state.upload_copies).div_ceil(UPLOAD_UNIT) + 1;
        let units = u32::try_from(units).unwrap_or(1);
        state.small_uploads.clone().acquire_many_owned(units)
    } else {
        state.uploads.clone().acquire_many_owned(1)
    };
    match tokio::time::timeout(UPLOAD_WAIT, slot).await {
        Ok(Ok(slot)) => Ok(slot),
        _ => Err(Code::SlowDown.into()),
    }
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
    let _slot = upload_slot(state, source.len()).await?;
    let intent_id = IntentId::generate();
    let begin = Command::BeginIntent {
        intent_id,
        bucket: bucket.clone(),
        key: key.clone(),
        expires_at: Timestamp(state.clock.now().0.saturating_add(INTENT_TTL_NANOS)),
    };
    let (tx, intent) = oneshot::channel();
    let s = state.clone();
    let begun = tokio::spawn(async move {
        let _ = tx.send(commit(&s, begin).await.map(|_| ()));
    });
    let (e, clean) = match store(state, source, object_id, intent_id, intent, policy).await {
        Ok(mut stored) => {
            let touched = std::mem::take(&mut stored.touched);
            let (cmd, out) = publish(intent_id, stored);
            match state.meta.write(cmd).await {
                Ok(Ok(_)) => return Ok(out),
                // Refused: the chunks can never become visible.
                Ok(Err(e)) => {
                    let (s, rt) = (state.clone(), Handle::current());
                    let gone =
                        tokio::task::spawn_blocking(move || remove_all(&s, &rt, &touched)).await;
                    (command_error(e), gone.unwrap_or(false))
                }
                // The outcome is unknown, so nothing may be deleted. If the
                // commit did not happen, the intent expires and its chunks
                // are collected.
                Err(e) => return Err(meta_error(e)),
            }
        }
        Err(e) => e,
    };
    let _ = begun.await;
    let abort = Command::AbortIntent {
        intent_id,
        bucket: bucket.clone(),
        key: key.clone(),
        at: state.clock.now(),
    };
    // What could not be deleted now is left to the collector.
    if let Ok(Ok(_)) = state.meta.write(abort).await
        && clean
    {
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

/// An object under construction.
struct NewObject {
    object_id: ObjectId,
    policy: DurabilityPolicy,
    at: Timestamp,
    attributes: Attributes,
}

impl NewObject {
    fn finish(
        self,
        size: u64,
        md5: Checksum,
        checksum: Option<Checksum>,
        chunks: Vec<ChunkRef>,
    ) -> (ObjectData, Written) {
        let written = Written {
            etag: quoted(&md5),
            checksum: checksum.clone(),
            at: self.at,
        };
        let part = PartManifest {
            part_number: 1,
            size,
            md5,
            chunks,
        };
        let data = ObjectData {
            etag: written.etag.clone(),
            content_type: self.attributes.content_type,
            user_metadata: self.attributes.user_metadata,
            headers: self.attributes.headers,
            checksums: checksum.into_iter().collect(),
            manifest: ObjectManifest {
                format_version: MANIFEST_FORMAT_VERSION,
                object_id: self.object_id,
                size,
                policy: self.policy,
                parts: if size == 0 { Vec::new() } else { vec![part] },
            },
        };
        (data, written)
    }
}

/// Store a small object inside the metadata: one commit, no chunk files.
async fn put_inline(
    state: &AppState,
    bucket: BucketName,
    key: ObjectKey,
    new: NewObject,
    condition: Option<WriteCondition>,
    source: Source,
) -> Result<Written, S3Error> {
    let _slot = upload_slot(state, source.len()).await?;
    let small = source.collect(state).await?;
    let size = small.data.len() as u64;
    let chunk = ChunkRef {
        chunk_id: ChunkId::generate(),
        offset: 0,
        len: size,
        digest: small.digest(),
        layout: ChunkLayout::Inline {
            payload: small.data,
        },
    };
    let created_at = new.at;
    let (data, written) = new.finish(size, small.md5, small.checksum, vec![chunk]);
    let cmd = Command::PutInline {
        bucket,
        key,
        created_at,
        data: Box::new(data),
        condition,
    };
    commit(state, cmd).await?;
    Ok(written)
}

fn digest(b: &[u8]) -> Checksum {
    Checksum {
        algorithm: ChecksumAlgorithm::Blake3,
        digest: blake3::hash(b).as_bytes().to_vec(),
    }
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
        let new = NewObject {
            object_id: ObjectId::generate(),
            policy: bucket.default_policy,
            at: state.clock.now(),
            attributes,
        };
        if source.len() <= INLINE_MAX {
            return put_inline(&state, bucket.name, key, new, condition, source).await;
        }
        let target = (&bucket.name, &key);
        let (object_id, policy) = (new.object_id, new.policy);
        write_with_intent(&state, target, source, object_id, policy, |intent_id, s| {
            let created_at = new.at;
            let (data, written) = new.finish(s.size, s.md5, s.checksum, s.chunks);
            let cmd = Command::PublishVersion {
                intent_id,
                bucket: bucket.name.clone(),
                key: key.clone(),
                created_at,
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

#[derive(Debug, Clone)]
struct Piece {
    chunk: Arc<ChunkRef>,
    offset: u64,
    len: u64,
}

/// Where the current chunk is being read from, and which replicas failed.
#[derive(Debug, Default)]
struct Cursor {
    open: Option<(ChunkId, DiskId, Replica)>,
    failed: Vec<(ChunkId, DiskId)>,
}

#[derive(Debug)]
enum Replica {
    Here(Box<ChunkReader>),
    There(Arc<Peer>),
}

type ReadJob = JoinHandle<(Cursor, Result<Bytes, S3Error>)>;

/// Streams a byte range of an object, verifying every block. A replica that
/// is missing or damaged is skipped in favour of the next one. While one
/// piece is being sent, the next one is already being read.
#[derive(Debug)]
pub struct ObjectReader {
    state: Arc<AppState>,
    pieces: std::collections::VecDeque<Piece>,
    cursor: Option<Cursor>,
    job: Option<ReadJob>,
    pub remaining: u64,
}

impl ObjectReader {
    pub fn new(state: Arc<AppState>, data: &ObjectData, start: u64, len: u64) -> Self {
        let (mut pieces, mut base) = (std::collections::VecDeque::new(), 0u64);
        let end = start + len;
        for c in data.manifest.parts.iter().flat_map(|p| &p.chunks) {
            let (mut from, to) = (start.max(base), end.min(base + c.len));
            if from < to {
                let chunk = Arc::new(c.clone());
                while from < to {
                    let len = (to - from).min(BATCH as u64);
                    pieces.push_back(Piece {
                        chunk: chunk.clone(),
                        offset: from - base,
                        len,
                    });
                    from += len;
                }
            }
            base += c.len;
        }
        Self {
            state,
            pieces,
            cursor: Some(Cursor::default()),
            job: None,
            remaining: len,
        }
    }

    /// Begin reading the next piece from disk or from another node.
    fn start(&mut self) {
        if self.job.is_some() || self.pieces.is_empty() {
            return;
        }
        let (Some(mut cursor), Some(p)) = (self.cursor.take(), self.pieces.pop_front()) else {
            return;
        };
        let (state, rt) = (self.state.clone(), Handle::current());
        self.job = Some(tokio::task::spawn_blocking(move || {
            let r = read_piece(&state, &rt, &p, &mut cursor);
            (cursor, r)
        }));
    }

    /// The next piece, at most [`BATCH`] bytes.
    pub async fn next(&mut self) -> Option<Result<Bytes, S3Error>> {
        if self.job.is_none()
            && let Some(Piece { chunk, offset, len }) = self.pieces.front()
            && let ChunkLayout::Inline { payload } = &chunk.layout
        {
            let r = inline_piece(chunk, payload, *offset, *len);
            self.remaining -= *len;
            self.pieces.pop_front();
            return Some(r);
        }
        if self.job.is_none()
            && let Some(b) = self
                .pieces
                .front()
                .and_then(|p| from_memory(&self.state, p))
        {
            self.pieces.pop_front();
            self.remaining -= b.len() as u64;
            return Some(Ok(b));
        }
        self.start();
        let r = match self.job.take()?.await {
            Ok((cursor, r)) => {
                self.cursor = Some(cursor);
                r
            }
            Err(e) => Err(internal(e)),
        };
        match &r {
            Ok(b) => {
                self.remaining -= b.len() as u64;
                self.start();
            }
            Err(_) => self.pieces.clear(),
        }
        Some(r)
    }

    /// Response body. The first piece is read now, so a damaged object fails
    /// with an error document instead of a broken transfer.
    pub async fn into_body(mut self) -> Result<Body, S3Error> {
        let Some(first) = self.next().await else {
            return Ok(Body::empty());
        };
        let first = first?;
        if self.remaining == 0 {
            return Ok(Body::from(first));
        }
        let first = futures_util::stream::once(std::future::ready(Ok(first)));
        let rest = futures_util::stream::unfold(self, |mut r| async {
            let piece = r.next().await?;
            // An error ends the connection early, which the client notices
            // because Content-Length is not reached.
            Some((piece.map_err(std::io::Error::other), r))
        });
        Ok(Body::from_stream(first.chain(rest)))
    }
}

fn inline_piece(c: &ChunkRef, payload: &Bytes, offset: u64, len: u64) -> Result<Bytes, S3Error> {
    if payload.len() as u64 != c.len || digest(payload) != c.digest {
        return Err(internal(format!("inline chunk {} is damaged", c.chunk_id)));
    }
    let at = usize::try_from(offset).map_err(internal)?;
    let len = usize::try_from(len).map_err(internal)?;
    Ok(payload.slice(at..at + len))
}

/// Largest piece that is checked and copied without a thread of its own.
const AT_ONCE: u64 = 256 * 1024;

/// A piece of a chunk that was read recently and is still in memory. Handing
/// such a read to another thread costs more than the read itself.
fn from_memory(state: &AppState, p: &Piece) -> Option<Bytes> {
    let ChunkLayout::Replicated { replicas } = &p.chunk.layout else {
        return None;
    };
    if p.len > AT_ONCE {
        return None;
    }
    replicas.iter().find_map(|t| {
        let Place::Here(i) = locate(state, t.disk_id)? else {
            return None;
        };
        let r = state.stores[i].already_open(p.chunk.chunk_id)?;
        if r.len() != p.chunk.len || r.digest() != p.chunk.digest {
            return None;
        }
        r.read_from_memory(p.offset, p.len)
    })
}

/// Open some replica that has not failed yet, preferring this node's own.
fn open_replica(
    state: &AppState,
    chunk: &ChunkRef,
    failed: &mut Vec<(ChunkId, DiskId)>,
) -> Result<(DiskId, Replica), S3Error> {
    let ChunkLayout::Replicated { replicas } = &chunk.layout else {
        return Err(internal("unsupported chunk layout"));
    };
    let id = chunk.chunk_id;
    let mut places: Vec<_> = replicas
        .iter()
        .filter(|t| !failed.contains(&(id, t.disk_id)))
        .filter_map(|t| Some((t.disk_id, locate(state, t.disk_id)?)))
        .collect();
    places.sort_by_key(|(_, p)| match p {
        Place::Here(_) => 0,
        Place::There(p) if p.is_alive() => 1,
        Place::There(_) => 2,
    });
    for (disk, place) in places {
        let i = match place {
            Place::There(p) => return Ok((disk, Replica::There(p))),
            Place::Here(i) => i,
        };
        match state.stores[i].open_shared(id) {
            Ok(r) if r.len() == chunk.len && r.digest() == chunk.digest => {
                return Ok((disk, Replica::Here(Box::new(r))));
            }
            Ok(_) => {
                tracing::error!(chunk_id = %id, disk_id = %disk, "chunk does not match its manifest");
            }
            Err(e) => tracing::error!(error = %e, disk_id = %disk, "replica unreadable"),
        }
        failed.push((id, disk));
    }
    Err(internal(format!("no readable replica of chunk {id}")))
}

fn read_piece(
    state: &AppState,
    rt: &Handle,
    p: &Piece,
    cursor: &mut Cursor,
) -> Result<Bytes, S3Error> {
    let id = p.chunk.chunk_id;
    loop {
        let (disk, replica) = match cursor.open.take() {
            Some((c, d, r)) if c == id => (d, r),
            _ => open_replica(state, &p.chunk, &mut cursor.failed)?,
        };
        let r = match &replica {
            Replica::Here(r) => r.read(p.offset, p.len).map_err(|e| e.to_string()),
            Replica::There(peer) => rt
                .block_on(peer.read_chunk(disk, id, p.offset, p.len))
                .map_err(|e| e.to_string()),
        };
        match r {
            Ok(b) => {
                cursor.open = Some((id, disk, replica));
                return Ok(b);
            }
            Err(e) => {
                tracing::error!(error = %e, disk_id = %disk, "replica failed");
                if let Some(Place::Here(i)) = locate(state, disk) {
                    state.stores[i].forget(id);
                }
                cursor.failed.push((id, disk));
            }
        }
    }
}

/// Copy a chunk to `to` (which must not hold it) and return its digest.
/// Used by repair; the source replicas are verified while being read.
pub fn copy_chunk(
    state: &Arc<AppState>,
    rt: &Handle,
    chunk: &ChunkRef,
    object: ObjectId,
    to: &Candidate,
) -> Result<(), String> {
    let new = NewChunk {
        id: chunk.chunk_id,
        object,
        intent: IntentId::generate(),
        max: chunk.len,
    };
    let mut w = Writer::open(state, rt, to, new)?;
    let mut cursor = Cursor::default();
    let chunk = Arc::new(chunk.clone());
    let mut offset = 0;
    while offset < chunk.len {
        let p = Piece {
            chunk: chunk.clone(),
            offset,
            len: (chunk.len - offset).min(BATCH as u64),
        };
        let b = read_piece(state, rt, &p, &mut cursor).map_err(|e| e.message)?;
        w.write(rt, &b)?;
        offset += p.len;
    }
    if w.finish(rt)? != chunk.digest {
        return Err("the copy differs from the original".into());
    }
    Ok(())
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
