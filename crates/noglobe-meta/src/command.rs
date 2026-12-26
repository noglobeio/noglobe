//! Metadata commands: the only way metadata changes.
//!
//! Commands are deterministic: everything that depends on time or
//! randomness (timestamps, ids) is chosen by the proposer and carried inside
//! the command, so every replica applies identical effects.

use noglobe_core::checksum::Checksum;
use noglobe_core::id::{ChunkId, DiskId, IntentId, UploadId};
use noglobe_core::manifest::{MultipartUpload, ObjectData, Shard, UploadedPart};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::DurabilityPolicy;
use noglobe_core::time::Timestamp;
use noglobe_core::topology::PlacementTarget;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    CreateBucket {
        name: BucketName,
        created_at: Timestamp,
        default_policy: DurabilityPolicy,
    },
    /// Fails with `BucketNotEmpty` while any object, intent or upload exists.
    DeleteBucket { name: BucketName },
    /// Register an in-flight write before any chunk is written (ADR-004).
    BeginIntent {
        intent_id: IntentId,
        bucket: BucketName,
        key: ObjectKey,
        expires_at: Timestamp,
    },
    /// Abort an intent; its chunks become eligible for orphan reclamation.
    AbortIntent {
        intent_id: IntentId,
        bucket: BucketName,
        key: ObjectKey,
        at: Timestamp,
    },
    /// Atomically publish an object version whose chunks are durable.
    PublishVersion {
        intent_id: IntentId,
        bucket: BucketName,
        key: ObjectKey,
        created_at: Timestamp,
        data: Box<ObjectData>,
        condition: Option<WriteCondition>,
    },
    /// Unversioned delete: removes the object; its chunks go to delayed GC.
    DeleteObject {
        bucket: BucketName,
        key: ObjectKey,
        at: Timestamp,
    },
    /// Abort intents whose `expires_at <= now`, at most `limit` per command.
    ExpireIntents { now: Timestamp, limit: u32 },
    /// Identity and access management (control keyspace).
    Iam(crate::iam::IamCommand),
    /// Start a multipart upload.
    CreateUpload { upload: Box<MultipartUpload> },
    /// Record a part whose chunks are durable; resolves its write intent.
    PutPart {
        intent_id: IntentId,
        bucket: BucketName,
        key: ObjectKey,
        upload_id: UploadId,
        part: Box<UploadedPart>,
    },
    /// Atomically publish the listed parts as one object.
    CompleteUpload {
        bucket: BucketName,
        key: ObjectKey,
        upload_id: UploadId,
        /// `(part number, MD5)` as listed by the client.
        parts: Vec<(u32, Checksum)>,
        etag: String,
        condition: Option<WriteCondition>,
        at: Timestamp,
    },
    AbortUpload {
        bucket: BucketName,
        key: ObjectKey,
        upload_id: UploadId,
        at: Timestamp,
    },
    /// `None` removes the policy.
    SetBucketPolicy {
        bucket: BucketName,
        document: Option<String>,
    },
    /// Forget GC entries whose chunk files were deleted.
    FinishGc { entries: Vec<(Timestamp, ChunkId)> },
    /// Forget aborted intents whose chunk files were deleted.
    FinishAborted { intents: Vec<IntentId> },
    /// Publish a small object whose payload travels in the command itself
    /// ([`ChunkLayout::Inline`](noglobe_core::manifest::ChunkLayout)). There
    /// is no chunk file, hence nothing to clean up and no write intent.
    PutInline {
        bucket: BucketName,
        key: ObjectKey,
        created_at: Timestamp,
        data: Box<ObjectData>,
        condition: Option<WriteCondition>,
    },
    /// Change where one chunk of a current object is stored. `add` replicas
    /// are durable already; `drop` replicas are forgotten.
    MoveReplicas {
        bucket: BucketName,
        key: ObjectKey,
        chunk_id: ChunkId,
        add: Vec<PlacementTarget>,
        drop: Vec<DiskId>,
    },
    /// An operator declares that a disk will never come back.
    MarkDiskLost { disk_id: DiskId, at: Timestamp },
    /// Shard `index` of an erasure-coded chunk was restored.
    PlaceShard {
        bucket: BucketName,
        key: ObjectKey,
        chunk_id: ChunkId,
        index: u8,
        shard: Shard,
    },
}

impl Command {
    /// May the command be proposed again when it is unknown whether the
    /// first proposal was applied? True only if a second application can
    /// neither change the result nor undo a later write.
    #[must_use]
    pub fn is_replayable(&self) -> bool {
        matches!(
            self,
            Self::BeginIntent { .. }
                | Self::PublishVersion { .. }
                | Self::PutPart { .. }
                | Self::CompleteUpload { .. }
                | Self::ExpireIntents { .. }
                | Self::FinishGc { .. }
                | Self::FinishAborted { .. }
                | Self::MoveReplicas { .. }
                | Self::MarkDiskLost { .. }
                | Self::PlaceShard { .. }
        )
    }
}

/// Conditional-write preconditions, evaluated inside the commit (race-free).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteCondition {
    /// `If-None-Match: *` — the key must not currently exist.
    IfNoneMatch,
    /// `If-Match: <etag>` — the current object must have this ETag.
    IfMatch(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Done,
    /// `replaced` = an existing object was superseded (its chunks queued for GC).
    Published {
        replaced: bool,
        idempotent_replay: bool,
    },
    Deleted {
        existed: bool,
    },
    Expired {
        count: u32,
    },
    /// A failed console login was recorded; `Some` = the account is now locked.
    LoginFailure {
        locked_until: Option<Timestamp>,
    },
    /// An external identity was resolved to this local user.
    SignedIn {
        user: String,
        created: bool,
    },
}

/// Deterministic, client-visible command failures. Infrastructure failures
/// are not represented here; they abort the apply batch instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum CommandError {
    #[error("bucket already exists")]
    BucketAlreadyExists,
    #[error("no such bucket")]
    NoSuchBucket,
    #[error("bucket is not empty")]
    BucketNotEmpty,
    #[error("no such write intent")]
    NoSuchIntent,
    #[error("precondition failed")]
    PreconditionFailed,
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    #[error("not found: {0}")]
    IamNotFound(String),
    #[error("already exists: {0}")]
    IamAlreadyExists(String),
    #[error("conflict: {0}")]
    IamConflict(String),
    #[error("invalid: {0}")]
    IamInvalid(String),
    #[error("already bootstrapped")]
    AlreadyBootstrapped,
    #[error("no such multipart upload")]
    NoSuchUpload,
    #[error("part {0} was not uploaded or its ETag does not match")]
    InvalidPart(u32),
    #[error("part {0} is smaller than 5 MiB and not the last part")]
    PartTooSmall(u32),
    #[error("object would exceed 5 TiB")]
    ObjectTooLarge,
    #[error("invalid bucket policy: {0}")]
    InvalidBucketPolicy(String),
    #[error("the chunk is not part of a current object")]
    ChunkNotCurrent,
}

pub type CommandResult = Result<Outcome, CommandError>;

/// Short, log-safe summary (no metadata values, no user metadata).
impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CreateBucket { name, .. } => write!(f, "CreateBucket({name})"),
            Self::DeleteBucket { name } => write!(f, "DeleteBucket({name})"),
            Self::BeginIntent {
                intent_id, bucket, ..
            } => write!(f, "BeginIntent({intent_id:?} in {bucket})"),
            Self::AbortIntent {
                intent_id, bucket, ..
            } => write!(f, "AbortIntent({intent_id:?} in {bucket})"),
            Self::PublishVersion {
                intent_id, bucket, ..
            } => write!(f, "PublishVersion({intent_id:?} in {bucket})"),
            Self::DeleteObject { bucket, .. } => write!(f, "DeleteObject(in {bucket})"),
            Self::ExpireIntents { limit, .. } => write!(f, "ExpireIntents(limit {limit})"),
            Self::Iam(c) => write!(f, "Iam({})", c.kind()),
            Self::CreateUpload { upload } => write!(
                f,
                "CreateUpload({:?} in {})",
                upload.upload_id, upload.bucket
            ),
            Self::PutPart {
                upload_id, part, ..
            } => write!(f, "PutPart({upload_id:?} #{})", part.manifest.part_number),
            Self::CompleteUpload { upload_id, .. } => write!(f, "CompleteUpload({upload_id:?})"),
            Self::AbortUpload { upload_id, .. } => write!(f, "AbortUpload({upload_id:?})"),
            Self::SetBucketPolicy { bucket, .. } => write!(f, "SetBucketPolicy({bucket})"),
            Self::FinishGc { entries } => write!(f, "FinishGc({} chunks)", entries.len()),
            Self::PutInline { bucket, .. } => write!(f, "PutInline(in {bucket})"),
            Self::MoveReplicas { chunk_id, .. } => write!(f, "MoveReplicas({chunk_id})"),
            Self::MarkDiskLost { disk_id, .. } => write!(f, "MarkDiskLost({disk_id})"),
            Self::PlaceShard {
                chunk_id, index, ..
            } => write!(f, "PlaceShard({chunk_id} #{index})"),
            Self::FinishAborted { intents } => write!(f, "FinishAborted({})", intents.len()),
        }
    }
}
