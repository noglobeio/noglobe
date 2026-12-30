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
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use bytes::Bytes;
use futures_util::StreamExt;
use noglobe_chunk::erasure::{self, Code as Erasure, STRIPE};
use noglobe_chunk::{ChunkStore, ChunkWriter, PACK_MAX};
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::{ChunkId, DiskId, IntentId, NodeId, ObjectId, UploadId, VersionId};
use noglobe_core::manifest::{
    BucketRecord, ChunkLayout, ChunkRef, MANIFEST_FORMAT_VERSION, MultipartUpload, ObjectData,
    ObjectManifest, PartManifest, SEALED_KEY, Shard, UploadedPart, sealed_len, shard_len,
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

use crate::cluster::{Confirmed, NewChunk, Peer, RemoteWriter};
use crate::sealing::{CustomerKey, DataKey, Opener, Sealer};
use crate::state::{AppState, UPLOAD_UNIT};

/// Bytes handed to the disk thread at a time.
const BATCH: usize = 1024 * 1024;
const MIN_CHUNK: u64 = 8 * 1024 * 1024;
const MAX_CHUNK: u64 = 256 * 1024 * 1024;
/// An object that arrives in one piece is split into about this many chunks,
/// a part of an object into this many. Up to 10,000 parts end up in one
/// manifest, which is read for every request.
const OBJECT_PIECES: u64 = 8;
const PART_PIECES: u64 = 1;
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
        CommandError::NoSuchVersion => Code::NoSuchVersion.into(),
        CommandError::ObjectLocked => S3Error::new(
            Code::AccessDenied,
            "the object version is protected by object lock",
        ),
        CommandError::InvalidSetting(m) => S3Error::new(Code::InvalidRequest, m),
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

/// Durability of one object. What is too large for a pack is erasure-coded in
/// a cluster of four and more nodes: two of four nodes may be lost as with
/// three copies, for two thirds of the space and of the disk writes. Decided
/// by the nodes that can be reached now, so that writes go on without some.
pub fn policy_for(state: &AppState, bucket: DurabilityPolicy, len: u64) -> DurabilityPolicy {
    let Redundancy::Replicated { copies: 3.., .. } = bucket.redundancy else {
        return bucket;
    };
    let Some(cluster) = &state.cluster else {
        return bucket;
    };
    // An older version could not read the result.
    let known = cluster
        .peers
        .values()
        .all(|p| p.info().is_some_and(|i| i.version == noglobe_core::VERSION));
    if !state.config.storage.erasure_coding
        || !known
        || len <= PACK_MAX
        || bucket.spread != FailureDomainLevel::Host
    {
        return bucket;
    }
    let (data, parity) = match cluster.peers.values().filter(|p| p.is_alive()).count() + 1 {
        0..=3 => return bucket,
        4 | 5 => (2, 2),
        _ => (4, 2),
    };
    DurabilityPolicy {
        redundancy: Redundancy::ErasureCoded {
            data,
            parity,
            write_quorum: data + 1,
        },
        spread: bucket.spread,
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
    /// Is there space for new data?
    pub room: bool,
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

/// Disks for the replicas of a new chunk, best first: rendezvous hashing, one
/// disk per node before any node gets a second replica (which only policies
/// that spread over disks allow).
pub fn candidates(state: &AppState, chunk: ChunkId, spread: FailureDomainLevel) -> Vec<Candidate> {
    let mut all = ranked(state, chunk);
    all.retain(|c| c.room);
    spread_out(all, spread)
}

/// Where the replicas of a chunk belong, whether there is space or not.
pub fn homes(state: &AppState, chunk: ChunkId, spread: FailureDomainLevel) -> Vec<Candidate> {
    spread_out(ranked(state, chunk), spread)
}

/// May uploads be accepted at all? The metadata of every object is on the
/// first disk of each node.
fn check_space(state: &AppState) -> Result<(), S3Error> {
    let here = state.space.read(&state.stores, 0).full;
    let mut peers = state.cluster.iter().flat_map(|c| c.peers.values());
    let full = |p: &Arc<Peer>| p.is_alive() && p.space().first().is_some_and(|s| s.full);
    if here || peers.any(full) {
        return Err(Code::InsufficientStorage.into());
    }
    Ok(())
}

fn ranked(state: &AppState, chunk: ChunkId) -> Vec<Candidate> {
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
        .map(|(i, s)| Candidate {
            disk: s.disk().superblock().disk_id,
            node: me,
            place: Place::Here(i),
            room: !state.space.read(&state.stores, i).tight,
        })
        .collect();
    for p in state.cluster.iter().flat_map(|c| c.peers.values()) {
        if p.is_alive()
            && let Some(info) = p.info()
        {
            let space = p.space();
            all.extend(info.disks.iter().enumerate().map(|(i, d)| Candidate {
                disk: *d,
                node: p.id,
                place: Place::There(p.clone()),
                room: space.get(i).is_none_or(|s| !s.tight),
            }));
        }
    }
    all.retain(|c| !lost.contains(&c.disk));
    all.sort_by_cached_key(|c| {
        let silent = matches!(&c.place, Place::There(p) if !p.answers());
        let hash = blake3::hash(&[&chunk.as_bytes()[..], c.disk.as_bytes()].concat());
        (silent, *hash.as_bytes())
    });
    all
}

fn spread_out(all: Vec<Candidate>, spread: FailureDomainLevel) -> Vec<Candidate> {
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for c in all {
        let used = first.iter().any(|f: &Candidate| f.node == c.node);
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
    /// Decoded length announced by the client. In streaming mode this is only a
    /// hint for sizing decisions; the real size is counted as it is written.
    pub len: u64,
    seen: u64,
    pub verifier: Verifier,
    /// Set for an upload whose length is not known up front (a browser POST):
    /// the stream runs until it ends, refused only if it ends before the first
    /// or passes the second number of bytes.
    range: Option<(u64, u64)>,
}

impl Payload {
    pub fn new(body: Body, decoder: Option<Decoder>, len: u64, verifier: Verifier) -> Self {
        Self {
            body: body.into_data_stream(),
            decoder,
            len,
            seen: 0,
            verifier,
            range: None,
        }
    }

    /// A source whose length is not declared. `hint` sizes the storage (use
    /// `MIN_CHUNK` to keep memory bounded and force chunked storage); `range`
    /// is the least and the most that is accepted.
    pub fn streaming(body: Body, hint: u64, range: (u64, u64), verifier: Verifier) -> Self {
        Self {
            body: body.into_data_stream(),
            decoder: None,
            len: hint,
            seen: 0,
            verifier,
            range: Some(range),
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
        match self.range {
            Some((_, max)) if self.seen > max => return Err(Code::EntityTooLarge.into()),
            None if self.seen > self.len => return Err(Code::IncompleteBody.into()),
            _ => {}
        }
        Ok(true)
    }

    fn trailers(&mut self) -> Result<Vec<(String, String)>, S3Error> {
        // A declared-length upload must arrive in full; a streaming one ends
        // when it ends.
        match self.range {
            None if self.seen != self.len => return Err(Code::IncompleteBody.into()),
            Some((min, _)) if self.seen < min => {
                return Err(noglobe_s3::post_policy::too_small());
            }
            _ => {}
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

    /// Receive a small payload completely, verify it, and encrypt it.
    async fn collect(mut self, state: &AppState, sealer: Option<Sealer>) -> Result<Small, S3Error> {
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
            let (md5, checksum) = verifier.finish(&trailers)?;
            let data = match sealer {
                Some(mut s) => s.seal(&data)?,
                None => data,
            };
            let digest = *blake3::hash(&data).as_bytes();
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
    /// BLAKE3 of `data`; the other two are about what the client sent.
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

    /// Make the replica durable; returns what was stored.
    fn finish(self, rt: &Handle) -> Result<Confirmed, String> {
        match self {
            Self::Here(w) => {
                let i = w.finish().map_err(|e| e.to_string())?;
                Ok(Confirmed {
                    digest: i.digest,
                    crc32c: Some(i.crc32c),
                })
            }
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

/// Where one replica or shard of an open chunk goes.
struct Slot {
    disk: DiskId,
    /// Shard number; for whole copies without meaning.
    index: usize,
    writer: Writer,
    /// CRC32C of what was handed to the writer. Kept for shards only: whole
    /// copies are compared with each other.
    sent: u32,
}

struct OpenChunk {
    id: ChunkId,
    slots: Vec<Slot>,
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
    /// Replicas or shards of each chunk.
    copies: usize,
    quorum: usize,
    code: Option<erasure::Encoder>,
    chunk_size: u64,
    open: Option<OpenChunk>,
    chunks: Vec<ChunkRef>,
    /// Id of the first chunk.
    first: ChunkId,
    sealer: Option<Sealer>,
    /// Encrypted bytes that do not fill a batch yet.
    pending: Pooled,
    /// Every place a finished chunk file may exist.
    touched: Vec<(DiskId, ChunkId)>,
    size: u64,
}

impl Sink {
    fn open_chunk(&self) -> Result<OpenChunk, S3Error> {
        let code = self.code.as_ref().map(|e| e.code);
        let chunk = NewChunk {
            id: if self.chunks.is_empty() {
                self.first
            } else {
                ChunkId::generate()
            },
            object: self.object_id,
            intent: self.intent_id,
            max: code.map_or(self.chunk_size, |c| shard_len(self.chunk_size, c.data)),
        };
        let mut slots = Vec::with_capacity(self.copies);
        for c in candidates(&self.state, chunk.id, self.policy.spread) {
            if slots.len() == self.copies {
                break;
            }
            match Writer::open(&self.state, &self.rt, &c, chunk) {
                Ok(writer) => slots.push(Slot {
                    disk: c.disk,
                    index: slots.len(),
                    writer,
                    sent: 0,
                }),
                Err(e) => tracing::warn!(error = %e, disk_id = %c.disk, "cannot create chunk"),
            }
        }
        require(&self.state, self.quorum, slots.len())?;
        Ok(OpenChunk {
            id: chunk.id,
            slots,
            len: 0,
        })
    }

    fn write(&mut self, data: Bytes) -> Result<(), S3Error> {
        let Some(sealer) = &mut self.sealer else {
            return self.store(data);
        };
        // Tags make the data longer, but it is stored in the same batches.
        let mut data = sealer.seal(&data)?;
        while !data.is_empty() {
            let now = data.split_to(data.len().min(BATCH - self.pending.len()));
            self.pending.extend_from_slice(&now);
            if self.pending.len() == BATCH {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), S3Error> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let full = std::mem::replace(&mut self.pending, Pooled::with_capacity(BATCH));
        self.store(full.into_bytes())
    }

    /// Everything was written.
    fn end(&mut self) -> Result<(), S3Error> {
        self.flush()?;
        match self.open.take() {
            Some(c) => self.close(c),
            None => Ok(()),
        }
    }

    fn store(&mut self, mut data: Bytes) -> Result<(), S3Error> {
        self.size += data.len() as u64;
        while !data.is_empty() {
            let mut c = match self.open.take() {
                Some(c) => c,
                None => self.open_chunk()?,
            };
            let mut room = self.chunk_size - c.len;
            if self.code.is_some() {
                // Only the last stripe may be short, and batches are as long
                // as stripes, so none has to be put together here.
                if !c.len.is_multiple_of(STRIPE) {
                    return Err(internal("data after an incomplete stripe"));
                }
                room = room.min(STRIPE);
            }
            let room = usize::try_from(room).unwrap_or(usize::MAX);
            let now = data.split_to(room.min(data.len()));
            let units = match &mut self.code {
                Some(e) => e.encode(&now).map_err(internal)?,
                None => Vec::new(),
            };
            // What goes to a slot: its unit, or everything.
            let piece = |index: usize| units.get(index).unwrap_or(&now).clone();
            let (mut here, mut there) = (Vec::new(), Vec::new());
            for s in &mut c.slots {
                let b = piece(s.index);
                if !units.is_empty() {
                    s.sent = crc32c::crc32c_append(s.sent, &b);
                }
                match &mut s.writer {
                    Writer::Here(w) => here.push((s.disk, w, b)),
                    Writer::There(w) => there.push((s.disk, &*w, b)),
                }
            }
            // Other nodes receive the data while it is written here.
            let mut results = Vec::with_capacity(self.copies);
            if !there.is_empty() {
                let sent = there
                    .into_iter()
                    .map(|(disk, w, b)| async move { (disk, w.write(b).await) });
                results.extend(self.rt.block_on(futures_util::future::join_all(sent)));
            }
            let state = &self.state;
            let write = |(disk, w, b): (DiskId, &mut Box<ChunkWriter>, Bytes)| {
                if state.disk_is_full(disk) {
                    return (disk, Err("the disk has no space left".into()));
                }
                (disk, w.write(&b).map_err(|e| e.to_string()))
            };
            if now.len() >= PARALLEL / 4 {
                results.extend(side_by_side(here, write).into_iter().flatten());
            } else {
                results.extend(here.into_iter().map(write));
            }
            // A writer without a result has panicked.
            c.slots
                .retain(|s| match results.iter().find(|(d, _)| *d == s.disk) {
                    Some((_, Ok(()))) => true,
                    Some((_, Err(e))) => {
                        tracing::warn!(error = %e, disk_id = %s.disk, "chunk write failed");
                        false
                    }
                    None => false,
                });
            require(&self.state, self.quorum, c.slots.len())?;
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
        self.touched.extend(c.slots.iter().map(|s| (s.disk, c.id)));
        let (mut here, mut there) = (Vec::new(), Vec::new());
        for s in c.slots {
            match s.writer {
                Writer::Here(w) => here.push((s.index, s.disk, s.sent, w)),
                Writer::There(w) => there.push((s.index, s.disk, s.sent, w)),
            }
        }
        if !there.is_empty() {
            let ends = there.iter_mut().map(|(.., w)| w.end());
            self.rt.block_on(futures_util::future::join_all(ends));
        }
        let coded = self.code.is_some();
        let check = |sent: u32, digest: Checksum, crc32c: Option<u32>| {
            if coded && crc32c != Some(sent) {
                return Err("the shard is not what was sent".to_string());
            }
            Ok(digest)
        };
        let done = side_by_side(here, |(index, disk, sent, w)| {
            let r = w.finish().map_err(|e| e.to_string());
            (
                index,
                disk,
                r.and_then(|i| check(sent, i.digest, Some(i.crc32c))),
            )
        });
        let mut results: Vec<_> = done.into_iter().flatten().collect();
        if !there.is_empty() {
            let answers = there.into_iter().map(|(index, disk, sent, w)| async move {
                let r = w.finish().await;
                (index, disk, r.and_then(|s| check(sent, s.digest, s.crc32c)))
            });
            let answers = futures_util::future::join_all(answers);
            results.extend(self.rt.block_on(answers));
        }
        let mut durable = Vec::with_capacity(results.len());
        for (index, disk, r) in results {
            match r {
                Ok(digest) => durable.push((index, disk, digest)),
                Err(e) => tracing::warn!(error = %e, disk_id = %disk, "chunk not durable"),
            }
        }
        let (digest, layout) = match &self.code {
            Some(e) => {
                require(&self.state, self.quorum, durable.len())?;
                let mut shards = vec![None; e.code.width()];
                for (index, disk, digest) in durable {
                    let target = self.state.target(disk);
                    shards[index] = Some(Shard { target, digest });
                }
                let digest = erasure::shards_digest(&shards);
                let layout = ChunkLayout::ErasureCoded {
                    shard_len: shard_len(c.len, e.code.data),
                    shards,
                };
                (digest, layout)
            }
            None => {
                let Some((.., digest)) = durable.first().cloned() else {
                    return require(&self.state, self.quorum, 0);
                };
                durable.retain(|(_, disk, d)| {
                    if *d != digest {
                        tracing::error!(disk_id = %disk, "a replica stored different bytes");
                    }
                    *d == digest
                });
                require(&self.state, self.quorum, durable.len())?;
                let replicas = durable
                    .iter()
                    .map(|(_, disk, _)| self.state.target(*disk))
                    .collect();
                (digest, ChunkLayout::Replicated { replicas })
            }
        };
        self.chunks.push(ChunkRef {
            chunk_id: c.id,
            offset: self.chunks.last().map_or(0, |p| p.offset + p.len),
            len: c.len,
            digest,
            layout,
        });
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

/// Bytes that a payload takes on a disk.
fn stored_len(len: u64, encrypted: bool) -> u64 {
    if encrypted { sealed_len(len) } else { len }
}

/// Chunk length for a payload that is to have about `pieces` chunks: large
/// payloads use larger chunks so the manifest stays small.
fn chunk_size(len: u64, pieces: u64) -> u64 {
    (len / pieces)
        .checked_next_power_of_two()
        .unwrap_or(MAX_CHUNK)
        .clamp(MIN_CHUNK, MAX_CHUNK)
}

/// Receive and store a payload. On failure also tells whether everything it
/// wrote is gone again.
async fn store(
    state: &Arc<AppState>,
    mut source: Source,
    (object_id, intent_id): (ObjectId, IntentId),
    intent: oneshot::Receiver<Result<(), S3Error>>,
    (policy, pieces): (DurabilityPolicy, u64),
    key: Option<&DataKey>,
) -> Result<Stored, (S3Error, bool)> {
    let code = Erasure::of(policy).map_err(|e| (internal(e), true))?;
    let (copies, quorum) = (
        usize::from(policy.width()),
        usize::from(policy.write_quorum()),
    );
    let first = ChunkId::generate();
    let sealer = key.map(|k| Sealer::new(k, first, source.len()));
    let sealer = sealer.transpose().map_err(|e| (e, true))?;
    let len = stored_len(source.len(), key.is_some());
    if code.is_none() && (1..=PACK_MAX).contains(&len) {
        let wanted = (copies, quorum);
        let chunk = NewChunk {
            id: first,
            object: object_id,
            intent: intent_id,
            max: PACK_MAX,
        };
        return store_small(state, (source, sealer), chunk, intent, policy, wanted).await;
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
            code: code.map(erasure::Encoder::new),
            chunk_size: chunk_size(len, pieces),
            open: None,
            chunks: Vec::new(),
            first,
            sealer,
            pending: Pooled::default(),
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
            sink.end()?;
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
    (source, sealer): (Source, Option<Sealer>),
    chunk: NewChunk,
    intent: oneshot::Receiver<Result<(), S3Error>>,
    policy: DurabilityPolicy,
    (copies, quorum): (usize, usize),
) -> Result<Stored, (S3Error, bool)> {
    let begun = async {
        let small = source.collect(state, sealer).await?;
        intent.await.map_err(|_| internal("intent task ended"))??;
        Ok(small)
    };
    let small = begun.await.map_err(|e| (e, true))?;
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
    if let Err(e) = require(state, quorum, replicas.len()) {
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
fn require(state: &AppState, quorum: usize, replicas: usize) -> Result<(), S3Error> {
    if replicas < quorum {
        if ranked(state, ChunkId::generate()).iter().any(|c| !c.room) {
            return Err(Code::InsufficientStorage.into());
        }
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
    check_space(state)?;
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
#[allow(clippy::too_many_arguments)]
async fn write_with_intent<T>(
    state: &Arc<AppState>,
    (bucket, key): (&BucketName, &ObjectKey),
    source: Source,
    object_id: ObjectId,
    (policy, pieces): (DurabilityPolicy, u64),
    data_key: Option<DataKey>,
    publish: impl FnOnce(IntentId, Stored) -> (Command, T),
) -> Result<(T, noglobe_meta::Outcome), S3Error> {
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
    let (e, clean) = match store(
        state,
        source,
        (object_id, intent_id),
        intent,
        (policy, pieces),
        data_key.as_ref(),
    )
    .await
    {
        Ok(mut stored) => {
            let touched = std::mem::take(&mut stored.touched);
            let (cmd, out) = publish(intent_id, stored);
            match state.meta.write(cmd).await {
                Ok(Ok(done)) => return Ok((out, done)),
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
    /// Is the object to be encrypted?
    pub encrypt: bool,
    /// With this key, if so.
    pub customer: Option<CustomerKey>,
}

/// Give a new object a key of its own.
pub fn create_key(
    state: &AppState,
    customer: Option<&CustomerKey>,
    object: ObjectId,
    headers: &mut BTreeMap<String, String>,
) -> Result<(), S3Error> {
    // A node of an older version would hand out ciphertext.
    let mut peers = state.cluster.iter().flat_map(|c| c.peers.values());
    if peers.any(|p| p.info().is_some_and(|i| i.version != noglobe_core::VERSION)) {
        return Err(S3Error::new(
            Code::SlowDown,
            "objects cannot be encrypted while the cluster is being upgraded",
        ));
    }
    DataKey::create(&state.identity.master_keys, customer, object, headers)
}

/// What a finished write reports back to the client.
#[derive(Debug, Clone)]
pub struct Written {
    pub etag: String,
    pub checksum: Option<Checksum>,
    pub at: Timestamp,
    /// Id of the new version in a bucket with versioning.
    pub version: Option<Option<VersionId>>,
    pub encrypted: bool,
    /// MD5 of the key, if it is one of the client.
    pub customer: Option<String>,
}

/// The id a publication reports, in a bucket with versioning.
pub fn new_version(o: &noglobe_meta::Outcome) -> Option<Option<VersionId>> {
    match o {
        noglobe_meta::Outcome::PublishedVersion { version } => Some(*version),
        _ => None,
    }
}

/// How the MD5 of the content becomes the ETag.
fn etag_of(key: Option<&DataKey>) -> impl FnOnce(Checksum) -> Checksum + Send + 'static {
    let key = key.cloned();
    move |md5| match key {
        Some(k) => k.etag(md5),
        None => md5,
    }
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
            version: None,
            encrypted: self.attributes.encrypt,
            customer: self.attributes.customer.map(|c| c.md5),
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
    (bucket, name): (BucketName, ObjectKey),
    new: NewObject,
    key: Option<DataKey>,
    condition: Option<WriteCondition>,
    source: Source,
) -> Result<Written, S3Error> {
    let _slot = upload_slot(state, source.len()).await?;
    let chunk_id = ChunkId::generate();
    let etag = etag_of(key.as_ref());
    let sealer = key.map(|k| Sealer::new(&k, chunk_id, source.len()));
    let small = source.collect(state, sealer.transpose()?).await?;
    let size = small.data.len() as u64;
    let chunk = ChunkRef {
        chunk_id,
        offset: 0,
        len: size,
        digest: small.digest(),
        layout: ChunkLayout::Inline {
            payload: small.data,
        },
    };
    let created_at = new.at;
    let (data, mut written) = new.finish(size, etag(small.md5), small.checksum, vec![chunk]);
    let cmd = Command::PutInline {
        bucket,
        key: name,
        created_at,
        data: Box::new(data),
        condition,
    };
    written.version = new_version(&commit(state, cmd).await?);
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
    mut attributes: Attributes,
    condition: Option<WriteCondition>,
    source: Source,
) -> Result<Written, S3Error> {
    tokio::spawn(async move {
        let object_id = ObjectId::generate();
        let customer = attributes.customer.clone();
        let customer = customer.as_ref();
        if attributes.encrypt {
            create_key(&state, customer, object_id, &mut attributes.headers)?;
        }
        let len = stored_len(source.len(), attributes.encrypt);
        let keys = &state.identity.master_keys;
        let data_key = DataKey::of(keys, customer, object_id, &attributes.headers)?;
        let etag = etag_of(data_key.as_ref());
        let new = NewObject {
            object_id,
            policy: policy_for(&state, bucket.default_policy, len),
            at: state.clock.now(),
            attributes,
        };
        if len <= INLINE_MAX {
            let name = (bucket.name, key);
            return put_inline(&state, name, new, data_key, condition, source).await;
        }
        let target = (&bucket.name, &key);
        let policy = new.policy;
        let publish = |intent_id, s: Stored| {
            let created_at = new.at;
            let (data, written) = new.finish(s.size, etag(s.md5), s.checksum, s.chunks);
            let cmd = Command::PublishVersion {
                intent_id,
                bucket: bucket.name.clone(),
                key: key.clone(),
                created_at,
                data: Box::new(data),
                condition,
            };
            (cmd, written)
        };
        let (mut written, done) = write_with_intent(
            &state,
            target,
            source,
            object_id,
            (policy, OBJECT_PIECES),
            data_key,
            publish,
        )
        .await?;
        written.version = new_version(&done);
        Ok(written)
    })
    .await
    .map_err(internal)?
}

/// Store one part of a multipart upload.
pub async fn put_part(
    state: Arc<AppState>,
    upload: MultipartUpload,
    part_number: u32,
    customer: Option<CustomerKey>,
    source: Source,
) -> Result<Written, S3Error> {
    tokio::spawn(async move {
        let at = state.clock.now();
        let object_id = MultipartUpload::object_id(upload.upload_id);
        let target = (&upload.bucket, &upload.key);
        let keys = &state.identity.master_keys;
        let data_key = DataKey::of(keys, customer.as_ref(), object_id, &upload.headers)?;
        let etag = etag_of(data_key.as_ref());
        write_with_intent(
            &state,
            target,
            source,
            object_id,
            (upload.policy, PART_PIECES),
            data_key,
            |intent_id, s| {
                let md5 = etag(s.md5);
                let written = Written {
                    etag: quoted(&md5),
                    checksum: s.checksum.clone(),
                    at,
                    version: None,
                    encrypted: upload.headers.contains_key(SEALED_KEY),
                    customer: customer.map(|c| c.md5),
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
                            md5,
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
        .map(|(written, _)| written)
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

/// Consecutive bytes of a chunk.
#[derive(Debug, Clone)]
struct Piece {
    chunk: Arc<ChunkRef>,
    code: Option<Erasure>,
    offset: u64,
    len: u64,
}

/// A file that holds a piece.
struct File {
    disk: DiskId,
    /// Offset of the piece in it.
    at: u64,
    /// Length and digest of the whole file.
    whole: (u64, Checksum),
}

impl Piece {
    /// Take off what is read at once: up to [`BATCH`], or to the end of the
    /// stripe. `None` if that is all of it.
    fn split(&mut self) -> Option<Self> {
        let most = self
            .code
            .map_or(BATCH as u64, |_| STRIPE - self.offset % STRIPE);
        if self.len <= most {
            return None;
        }
        let first = Self {
            len: most,
            ..self.clone()
        };
        self.offset += most;
        self.len -= most;
        Some(first)
    }

    fn files(&self) -> Vec<File> {
        match (&self.chunk.layout, self.code) {
            (ChunkLayout::Replicated { replicas }, _) => replicas
                .iter()
                .map(|t| File {
                    disk: t.disk_id,
                    at: self.offset,
                    whole: (self.chunk.len, self.chunk.digest.clone()),
                })
                .collect(),
            (ChunkLayout::ErasureCoded { shard_len, shards }, Some(code)) => {
                let p = code.find(self.chunk.len, self.offset);
                let shard = shards.get(p.shard).and_then(Option::as_ref);
                // A longer piece is in several files.
                let file = shard.filter(|_| self.len <= p.len).map(|s| File {
                    disk: s.target.disk_id,
                    at: p.at,
                    whole: (*shard_len, s.digest.clone()),
                });
                file.into_iter().collect()
            }
            _ => Vec::new(),
        }
    }
}

/// Files that turned out to be missing or damaged during one transfer.
type Failed = Arc<std::sync::Mutex<Vec<(ChunkId, DiskId)>>>;

fn has_failed(failed: &Failed, chunk: ChunkId, disk: DiskId) -> bool {
    failed.lock().is_ok_and(|f| f.contains(&(chunk, disk)))
}

/// Streams a byte range of an object as clients see it.
#[derive(Debug)]
pub struct ObjectReader {
    stored: StoredReader,
    opener: Option<Opener>,
    pub remaining: u64,
}

impl ObjectReader {
    pub fn new(
        state: Arc<AppState>,
        data: &ObjectData,
        customer: Option<&CustomerKey>,
        start: u64,
        len: u64,
    ) -> Result<Self, S3Error> {
        let keys = &state.identity.master_keys;
        let key = DataKey::of(keys, customer, data.manifest.object_id, &data.headers)?;
        let (opener, from, n) = match key {
            None => (None, start, len),
            Some(k) => {
                let (o, from, n) = Opener::new(&k, data, start, len)?;
                (Some(o), from, n)
            }
        };
        Ok(Self {
            stored: StoredReader::new(state, data, from, n),
            opener,
            remaining: len,
        })
    }

    /// The next bytes, at most [`BATCH`] and a frame.
    pub async fn next(&mut self) -> Option<Result<Bytes, S3Error>> {
        loop {
            let b = match self.stored.next().await? {
                Ok(b) => b,
                Err(e) => return Some(Err(e)),
            };
            let Some(mut o) = self.opener.take() else {
                self.remaining -= b.len() as u64;
                return Some(Ok(b));
            };
            let r = if b.len() < PARALLEL {
                o.open(&b).map(|b| (o, b))
            } else {
                let job = tokio::task::spawn_blocking(move || o.open(&b).map(|b| (o, b)));
                job.await.map_err(internal).and_then(|r| r)
            };
            match r {
                Ok((o, b)) => {
                    self.opener = Some(o);
                    if !b.is_empty() {
                        self.remaining -= b.len() as u64;
                        return Some(Ok(b));
                    }
                }
                Err(e) => {
                    tracing::error!(error = %e, "cannot decrypt an object");
                    self.stored.stop();
                    return Some(Err(e));
                }
            }
        }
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

/// Pieces of a large object that are read ahead while few clients read.
const AHEAD: usize = 4;
/// Ranges from this length on count as large.
const LONG_READ: u64 = 8 * 1024 * 1024;

/// Counts a transfer of a large object while it lasts.
#[derive(Debug)]
struct LongRead(Arc<AppState>);

impl LongRead {
    fn begin(state: &Arc<AppState>) -> Self {
        state.long_reads.fetch_add(1, Relaxed);
        Self(state.clone())
    }
}

impl Drop for LongRead {
    fn drop(&mut self) {
        self.0.long_reads.fetch_sub(1, Relaxed);
    }
}

/// Streams a range of the stored bytes of an object, verifying every block. A replica that
/// is missing or damaged is skipped in favour of the next one, a shard is
/// computed from the others. While one piece is being sent, the next is
/// already being read.
#[derive(Debug)]
struct StoredReader {
    long: Option<LongRead>,
    state: Arc<AppState>,
    /// What is still to be read of each chunk. It is cut into smaller pieces
    /// only when it is their turn: an object may have terabytes.
    pieces: std::collections::VecDeque<Piece>,
    failed: Failed,
    jobs: std::collections::VecDeque<JoinHandle<Result<Vec<Bytes>, S3Error>>>,
    /// Parts of a finished job that were not handed out yet.
    ready: std::collections::VecDeque<Bytes>,
}

impl StoredReader {
    fn new(state: Arc<AppState>, data: &ObjectData, start: u64, len: u64) -> Self {
        let (mut pieces, mut base) = (std::collections::VecDeque::new(), 0u64);
        let end = start + len;
        // An unknown code leads to pieces without files, which fail.
        let code = Erasure::of(data.manifest.policy).ok().flatten();
        for c in data.manifest.parts.iter().flat_map(|p| &p.chunks) {
            let (from, to) = (start.max(base), end.min(base + c.len));
            if from < to {
                pieces.push_back(Piece {
                    chunk: Arc::new(c.clone()),
                    code,
                    offset: from - base,
                    len: to - from,
                });
            }
            base += c.len;
        }
        Self {
            long: (len >= LONG_READ).then(|| LongRead::begin(&state)),
            state,
            pieces,
            failed: Failed::default(),
            jobs: std::collections::VecDeque::new(),
            ready: std::collections::VecDeque::new(),
        }
    }

    fn take(&mut self) -> Option<Piece> {
        match self.pieces.front_mut()?.split() {
            Some(first) => Some(first),
            None => self.pieces.pop_front(),
        }
    }

    /// Read nothing more.
    fn stop(&mut self) {
        self.pieces.clear();
        self.jobs.clear();
        self.ready.clear();
    }

    /// Begin reading the next pieces: one ahead, or several while the server
    /// has little else to do, because a single thread cannot fill a fast line.
    fn start(&mut self) {
        while !self.pieces.is_empty() {
            let most = match &self.long {
                Some(l) if l.0.long_reads.load(Relaxed) <= l.0.cpus => AHEAD,
                _ => 1,
            };
            if self.jobs.len() >= most {
                return;
            }
            let (state, failed) = (self.state.clone(), self.failed.clone());
            if let Some(p) = self.take() {
                let job = async move { read_piece(&state, &p, &failed).await };
                self.jobs.push_back(tokio::spawn(job));
            }
        }
    }

    /// The next bytes, at most [`BATCH`].
    async fn next(&mut self) -> Option<Result<Bytes, S3Error>> {
        if let Some(b) = self.ready.pop_front() {
            return Some(Ok(b));
        }
        if self.jobs.is_empty()
            && let Some(p) = self.pieces.front()
        {
            let at_once = match &p.chunk.layout {
                ChunkLayout::Inline { payload } => {
                    Some(inline_piece(&p.chunk, payload, p.offset, p.len))
                }
                _ => from_memory(&self.state, p).map(Ok),
            };
            if let Some(r) = at_once {
                self.pieces.pop_front();
                return Some(r);
            }
        }
        self.start();
        let r = match self.jobs.pop_front()?.await {
            Ok(r) => r,
            Err(e) => Err(internal(e)),
        };
        match r {
            Ok(parts) => {
                self.ready.extend(parts);
                self.start();
                self.ready.pop_front().map(Ok)
            }
            Err(e) => {
                self.stop();
                Some(Err(e))
            }
        }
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

/// A piece of a file that was read recently and is still in memory. Handing
/// such a read to another thread costs more than the read itself.
fn from_memory(state: &AppState, p: &Piece) -> Option<Bytes> {
    if p.len > AT_ONCE {
        return None;
    }
    p.files().into_iter().find_map(|f| {
        let Place::Here(i) = locate(state, f.disk)? else {
            return None;
        };
        let r = state.stores[i].already_open(p.chunk.chunk_id)?;
        if (r.len(), r.digest()) != f.whole {
            return None;
        }
        r.read_from_memory(f.at, p.len)
    })
}

/// Read `len` bytes of a file, on this node or on another.
async fn read_file(
    state: &Arc<AppState>,
    chunk: ChunkId,
    f: File,
    len: u64,
    patient: bool,
) -> Result<Vec<Bytes>, String> {
    match locate(state, f.disk).ok_or("the disk cannot be reached")? {
        Place::There(peer) => {
            let r = peer.read_chunk(f.disk, chunk, (f.at, len), patient).await;
            r.map_err(|e| e.to_string())
        }
        Place::Here(i) => {
            let s = state.clone();
            let read = move || {
                let r = s.stores[i].open_shared(chunk).map_err(|e| e.to_string())?;
                if (r.len(), r.digest()) != f.whole {
                    return Err("the file does not match its manifest".into());
                }
                r.read(f.at, len).map(|b| vec![b]).map_err(|e| {
                    s.stores[i].forget(chunk);
                    e.to_string()
                })
            };
            let r = tokio::task::spawn_blocking(read).await;
            r.map_err(|e| e.to_string())?
        }
    }
}

/// This node's own disks first, then nodes that answer.
fn nearness(state: &AppState, disk: DiskId) -> u8 {
    match locate(state, disk) {
        Some(Place::Here(_)) => 0,
        Some(Place::There(p)) if p.answers() && p.is_alive() => 1,
        Some(Place::There(_)) => 2,
        None => 3,
    }
}

/// The parts in one piece of memory.
fn joined(mut parts: Vec<Bytes>) -> Bytes {
    if parts.len() == 1 {
        return parts.swap_remove(0);
    }
    let mut all = Pooled::with_capacity(parts.iter().map(Bytes::len).sum());
    parts.iter().for_each(|p| all.extend_from_slice(p));
    all.into_bytes()
}

async fn read_piece(
    state: &Arc<AppState>,
    p: &Piece,
    failed: &Failed,
) -> Result<Vec<Bytes>, S3Error> {
    if let Some(code) = p.code {
        return read_stripe(state, p, code, failed).await;
    }
    let id = p.chunk.chunk_id;
    let mut files = p.files();
    files.retain(|f| !has_failed(failed, id, f.disk));
    files.sort_by_cached_key(|f| nearness(state, f.disk));
    let mut files = files.into_iter();
    while let Some(f) = files.next() {
        let disk = f.disk;
        let last = files.len() == 0;
        match read_file(state, id, f, p.len, last).await {
            Ok(b) => return Ok(b),
            Err(e) => note_failure(failed, id, disk, &e),
        }
    }
    Err(internal(format!("no readable replica of chunk {id}")))
}

fn note_failure(failed: &Failed, chunk: ChunkId, disk: DiskId, error: &str) {
    tracing::error!(error, disk_id = %disk, chunk_id = %chunk, "cannot read a chunk file");
    if let Ok(mut f) = failed.lock() {
        f.push((chunk, disk));
    }
}

/// Read a piece that lies within one stripe of an erasure-coded chunk.
async fn read_stripe(
    state: &Arc<AppState>,
    p: &Piece,
    code: Erasure,
    failed: &Failed,
) -> Result<Vec<Bytes>, S3Error> {
    if let Some(units) = with_own_parity(state, p, code, failed).await {
        return Ok(units);
    }
    let (mut offset, end) = (p.offset, p.offset + p.len);
    let mut parts = Vec::with_capacity(usize::from(code.data));
    while offset < end {
        let len = code.find(p.chunk.len, offset).len.min(end - offset);
        let chunk = p.chunk.clone();
        parts.push(Piece {
            chunk,
            code: Some(code),
            offset,
            len,
        });
        offset += len;
    }
    let reads = parts
        .iter()
        .map(|part| read_unit(state, part, code, failed));
    let parts = futures_util::future::try_join_all(reads).await?;
    Ok(parts.into_iter().flatten().collect())
}

/// Read a piece of one data unit, or compute it if its shard is not readable.
async fn read_unit(
    state: &Arc<AppState>,
    p: &Piece,
    code: Erasure,
    failed: &Failed,
) -> Result<Vec<Bytes>, S3Error> {
    let id = p.chunk.chunk_id;
    let file = p.files().pop();
    if let Some(f) = file.filter(|f| !has_failed(failed, id, f.disk)) {
        let disk = f.disk;
        match read_file(state, id, f, p.len, false).await {
            Ok(b) => return Ok(b),
            Err(e) => note_failure(failed, id, disk, &e),
        }
    }
    let pos = code.find(p.chunk.len, p.offset);
    let unit = restore_unit(state, &p.chunk, code, p.offset, pos.shard, failed).await?;
    let at = pos.at - code.stripe(p.chunk.len, p.offset).at;
    let at = usize::try_from(at).map_err(internal)?;
    let len = usize::try_from(p.len).map_err(internal)?;
    Ok(vec![unit.slice(at..at + len)])
}

/// Read a whole stripe with the parity that is on this node: computing a unit
/// costs less than getting it from another node, which reads, encrypts and
/// sends it. `None` if that saves nothing or does not work.
async fn with_own_parity(
    state: &Arc<AppState>,
    p: &Piece,
    code: Erasure,
    failed: &Failed,
) -> Option<Vec<Bytes>> {
    let id = p.chunk.chunk_id;
    let ChunkLayout::ErasureCoded { shard_len, shards } = &p.chunk.layout else {
        return None;
    };
    if !p.offset.is_multiple_of(STRIPE) || p.len != (p.chunk.len - p.offset).min(STRIPE) {
        return None;
    }
    let k = usize::from(code.data);
    let mut usable: Vec<_> = shards
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i, s.as_ref()?)))
        .filter(|(_, s)| !has_failed(failed, id, s.target.disk_id))
        .map(|(i, s)| (nearness(state, s.target.disk_id), i, s))
        .collect();
    if !usable.iter().any(|(near, i, _)| *near == 0 && *i >= k) {
        return None;
    }
    // Among equally near ones, data before parity.
    usable.sort_by_key(|(near, i, _)| (*near, *i >= k, *i));
    usable.truncate(k);
    if usable.len() < k || usable.iter().all(|(_, i, _)| *i < k) {
        return None;
    }
    let stripe = code.stripe(p.chunk.len, p.offset);
    let reads = usable.into_iter().map(|(_, i, s)| async move {
        let f = File {
            disk: s.target.disk_id,
            at: stripe.at,
            whole: (*shard_len, s.digest.clone()),
        };
        let disk = f.disk;
        match read_file(state, id, f, stripe.unit, false).await {
            Ok(b) => Some((i, b)),
            Err(e) => {
                note_failure(failed, id, disk, &e);
                None
            }
        }
    });
    let have = futures_util::future::join_all(reads).await;
    let have = have.into_iter().collect::<Option<Vec<_>>>()?;
    let compute = move || {
        let have: Vec<_> = have.into_iter().map(|(i, b)| (i, joined(b))).collect();
        erasure::data_units(code, &have)
    };
    let mut units = match tokio::task::spawn_blocking(compute).await {
        Ok(Ok(units)) => units,
        Ok(Err(e)) => {
            tracing::error!(error = %e, chunk_id = %id, "cannot compute a shard");
            return None;
        }
        Err(_) => return None,
    };
    // The last stripe is padded.
    let mut left = usize::try_from(p.len).ok()?;
    for u in &mut units {
        u.truncate(left);
        left -= u.len();
    }
    units.retain(|u| !u.is_empty());
    Some(units)
}

/// Compute one unit of the stripe at `offset` from those of other shards.
async fn restore_unit(
    state: &Arc<AppState>,
    chunk: &ChunkRef,
    code: Erasure,
    offset: u64,
    wanted: usize,
    failed: &Failed,
) -> Result<Bytes, S3Error> {
    let id = chunk.chunk_id;
    let ChunkLayout::ErasureCoded { shard_len, shards } = &chunk.layout else {
        return Err(internal("the chunk is not erasure-coded"));
    };
    let stripe = code.stripe(chunk.len, offset);
    let mut others: Vec<_> = shards
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i, s.as_ref()?)))
        .filter(|(i, s)| *i != wanted && !has_failed(failed, id, s.target.disk_id))
        .collect();
    others.sort_by_cached_key(|(_, s)| nearness(state, s.target.disk_id));
    let (mut others, need) = (others.into_iter(), usize::from(code.data));
    let mut have = Vec::with_capacity(need);
    while have.len() < need {
        let round: Vec<_> = others.by_ref().take(need - have.len()).collect();
        if round.is_empty() {
            return Err(internal(format!("too few readable shards of chunk {id}")));
        }
        let last = others.len() == 0;
        let reads = round.into_iter().map(|(i, s)| async move {
            let f = File {
                disk: s.target.disk_id,
                at: stripe.at,
                whole: (*shard_len, s.digest.clone()),
            };
            (i, f.disk, read_file(state, id, f, stripe.unit, last).await)
        });
        for (i, disk, r) in futures_util::future::join_all(reads).await {
            match r {
                Ok(b) => have.push((i, joined(b))),
                Err(e) => note_failure(failed, id, disk, &e),
            }
        }
    }
    let unit = tokio::task::spawn_blocking(move || erasure::restore(code, &have, wanted));
    unit.await.map_err(internal)?.map_err(internal)
}

/// Copy a chunk to `to` (which must not hold it) and check the digest.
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
    let failed = Failed::default();
    let chunk = Arc::new(chunk.clone());
    let mut offset = 0;
    while offset < chunk.len {
        let p = Piece {
            chunk: chunk.clone(),
            code: None,
            offset,
            len: (chunk.len - offset).min(BATCH as u64),
        };
        let b = rt.block_on(read_piece(state, &p, &failed));
        for b in b.map_err(|e| e.message)? {
            w.write(rt, &b)?;
        }
        offset += p.len;
    }
    if w.finish(rt)?.digest != chunk.digest {
        return Err("the copy differs from the original".into());
    }
    Ok(())
}

/// Compute shard `index` from the others and store it on `to`.
pub fn restore_shard(
    state: &Arc<AppState>,
    rt: &Handle,
    (chunk, code): (&ChunkRef, Erasure),
    index: usize,
    object: ObjectId,
    to: &Candidate,
) -> Result<Checksum, String> {
    let new = NewChunk {
        id: chunk.chunk_id,
        object,
        intent: IntentId::generate(),
        max: shard_len(chunk.len, code.data),
    };
    let mut w = Writer::open(state, rt, to, new)?;
    let failed = Failed::default();
    let (mut offset, mut sent) = (0, 0);
    while offset < chunk.len {
        let unit = rt.block_on(restore_unit(state, chunk, code, offset, index, &failed));
        let unit = unit.map_err(|e| e.message)?;
        sent = crc32c::crc32c_append(sent, &unit);
        w.write(rt, &unit)?;
        offset += STRIPE;
    }
    let stored = w.finish(rt)?;
    if stored.crc32c != Some(sent) {
        return Err("the shard is not what was sent".into());
    }
    Ok(stored.digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_ranges_are_cut_one_piece_at_a_time() {
        let layout = ChunkLayout::Replicated { replicas: vec![] };
        let chunk = Arc::new(ChunkRef {
            chunk_id: ChunkId::generate(),
            offset: 0,
            len: MAX_CHUNK,
            digest: digest(b""),
            layout,
        });
        let coded = Erasure { data: 4, parity: 2 };
        for (code, step) in [(None, BATCH as u64), (Some(coded), STRIPE)] {
            let (start, len) = (step / 2 + 3, 5 * step);
            let mut rest = Piece {
                chunk: chunk.clone(),
                code,
                offset: start,
                len,
            };
            let mut at = start;
            while let Some(p) = rest.split() {
                assert_eq!(p.offset, at);
                assert!((1..=step).contains(&p.len));
                at += p.len;
                // Never across two stripes.
                assert!(code.is_none() || p.offset / step == (at - 1) / step);
            }
            assert_eq!((rest.offset, rest.offset + rest.len), (at, start + len));
            assert!(rest.len <= step);
        }
    }

    #[test]
    fn chunk_sizes_keep_manifests_small() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(chunk_size(0, OBJECT_PIECES), 8 * MIB);
        assert_eq!(chunk_size(64 * MIB, OBJECT_PIECES), 8 * MIB);
        assert_eq!(chunk_size(MAX_PUT, OBJECT_PIECES), 256 * MIB);
        assert_eq!(chunk_size(u64::MAX, OBJECT_PIECES), 256 * MIB);
        for len in [1, 100 * MIB, 525 * MIB, MAX_PUT] {
            assert!(len.div_ceil(chunk_size(len, OBJECT_PIECES)) <= 20);
        }
        // Parts have as few chunks as possible.
        for (len, n) in [(5 * MIB, 1), (100 * MIB, 1), (525 * MIB, 3), (MAX_PUT, 20)] {
            assert_eq!(len.div_ceil(chunk_size(len, PART_PIECES)), n);
        }
    }
}
