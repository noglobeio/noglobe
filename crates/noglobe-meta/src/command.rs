//! Metadata commands: the only way metadata changes.
//!
//! Commands are deterministic: everything that depends on time or
//! randomness (timestamps, ids) is chosen by the proposer and carried inside
//! the command, so every replica applies identical effects.

use noglobe_core::bucket::{LifecycleRule, ObjectLock, Retention};
use noglobe_core::checksum::Checksum;
use noglobe_core::id::{ChunkId, DiskId, IntentId, UploadId, VersionId};
use noglobe_core::manifest::{MultipartUpload, ObjectData, Shard, UploadedPart};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::DurabilityPolicy;
use noglobe_core::time::Timestamp;
use noglobe_core::topology::PlacementTarget;
use serde::{Deserialize, Serialize};

use crate::events::{EventId, QueueId, Route};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    CreateBucket {
        name: BucketName,
        created_at: Timestamp,
        default_policy: DurabilityPolicy,
    },
    /// Fails with `BucketNotEmpty` while any object, intent or upload exists.
    DeleteBucket {
        name: BucketName,
    },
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
    ExpireIntents {
        now: Timestamp,
        limit: u32,
    },
    /// Identity and access management (control keyspace).
    Iam(crate::iam::IamCommand),
    /// Start a multipart upload.
    CreateUpload {
        upload: Box<MultipartUpload>,
    },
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
    FinishGc {
        entries: Vec<(Timestamp, ChunkId)>,
    },
    /// Forget aborted intents whose chunk files were deleted.
    FinishAborted {
        intents: Vec<IntentId>,
    },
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
    MarkDiskLost {
        disk_id: DiskId,
        at: Timestamp,
    },
    /// Shard `index` of an erasure-coded chunk was restored.
    PlaceShard {
        bucket: BucketName,
        key: ObjectKey,
        chunk_id: ChunkId,
        index: u8,
        shard: Shard,
    },
    /// Like `CreateBucket`, with versioning and object lock from the start.
    CreateLockedBucket {
        name: BucketName,
        created_at: Timestamp,
        default_policy: DurabilityPolicy,
    },
    SetVersioning {
        bucket: BucketName,
        enabled: bool,
    },
    /// Turns on object lock and with it versioning.
    SetObjectLock {
        bucket: BucketName,
        lock: ObjectLock,
    },
    /// An empty list removes the rules.
    SetLifecycle {
        bucket: BucketName,
        rules: Vec<LifecycleRule>,
    },
    /// Delete one version for good. `None` is the null version.
    DeleteVersion {
        bucket: BucketName,
        key: ObjectKey,
        version: Option<VersionId>,
        /// The caller may and wants to ignore governance retention.
        bypass: bool,
        at: Timestamp,
    },
    ChangeLock {
        bucket: BucketName,
        key: ObjectKey,
        version: WhichVersion,
        change: LockChange,
        bypass: bool,
        at: Timestamp,
    },
    /// Delete what lifecycle rules selected, unless it changed since then.
    Expire {
        bucket: BucketName,
        items: Vec<Expired>,
        at: Timestamp,
    },
    /// Encrypt new objects of a bucket unless their upload says otherwise.
    SetEncryption {
        bucket: BucketName,
        enabled: bool,
    },
    /// Replace the tags of a version, encoded as in a query string.
    SetTags {
        bucket: BucketName,
        key: ObjectKey,
        version: WhichVersion,
        tags: Option<String>,
        at: Timestamp,
    },
    SetBucketSetting {
        bucket: BucketName,
        setting: Setting,
        /// JSON; `None` removes the setting.
        value: Option<String>,
        /// Events the setting asks for.
        routes: Vec<Route>,
    },
    /// Events were delivered, or given up.
    FinishEvents {
        queue: QueueId,
        events: Vec<EventId>,
    },
    /// Queue versions that existed before their bucket was replicated.
    EnqueueExisting {
        bucket: BucketName,
        queue: QueueId,
        /// Keys with the position of the version.
        items: Vec<(ObjectKey, u64)>,
        at: Timestamp,
    },
    /// A change that came from another deployment and causes no events.
    Quiet(Box<Command>),
    /// A setting of the whole deployment; `None` removes it.
    SetServerSetting {
        name: String,
        /// JSON.
        value: Option<String>,
    },
    /// One replica or shard is durable on `to` as well; the one on `from` is
    /// deleted later, when nobody can be reading it any more.
    MoveChunk {
        bucket: BucketName,
        key: ObjectKey,
        chunk_id: ChunkId,
        from: DiskId,
        to: PlacementTarget,
        at: Timestamp,
    },
    /// Something of a bucket that is open to people without an account; the
    /// state machine does not look inside. `None` removes it.
    SetShare {
        bucket: BucketName,
        id: String,
        /// JSON.
        value: Option<String>,
    },
}

/// Settings of a bucket that the state machine stores without looking inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Setting {
    Tags,
    Cors,
    Notifications,
    Replication,
    /// Takes the place of what `SetLifecycle` stored.
    Lifecycle,
    PublicAccessBlock,
}

impl Setting {
    pub const ALL: [Self; 6] = [
        Self::Tags,
        Self::Cors,
        Self::Notifications,
        Self::Replication,
        Self::Lifecycle,
        Self::PublicAccessBlock,
    ];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Tags => "tags",
            Self::Cors => "cors",
            Self::Notifications => "notifications",
            Self::Replication => "replication",
            Self::Lifecycle => "lifecycle",
            Self::PublicAccessBlock => "public-access-block",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhichVersion {
    Current,
    /// `None` is the null version.
    Id(Option<VersionId>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LockChange {
    Retention(Option<Retention>),
    LegalHold(bool),
}

/// A version whose time is over. `seq` identifies it within its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expired {
    pub key: ObjectKey,
    pub seq: u64,
    pub kind: ExpiredKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpiredKind {
    /// Deleted as by a client: with versioning, a delete marker hides it.
    Current,
    Noncurrent,
    /// A delete marker that is the only version left.
    Marker,
}

impl Command {
    /// May the command be proposed again when it is unknown whether the
    /// first proposal was applied? True only if a second application can
    /// neither change the result nor undo a later write.
    #[must_use]
    pub fn is_replayable(&self) -> bool {
        if let Self::Quiet(c) = self {
            return c.is_replayable();
        }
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
                | Self::Expire { .. }
                | Self::FinishEvents { .. }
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
    /// Published in a bucket with versioning; `None` is the null version.
    PublishedVersion {
        version: Option<VersionId>,
    },
    /// A delete marker became the current version.
    MarkerCreated {
        version: Option<VersionId>,
    },
    DeletedVersion {
        existed: bool,
        /// Was it a delete marker?
        marker: bool,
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
    #[error("object would exceed 50 TiB")]
    ObjectTooLarge,
    #[error("invalid bucket policy: {0}")]
    InvalidBucketPolicy(String),
    #[error("the chunk is not part of a current object")]
    ChunkNotCurrent,
    #[error("the version is protected by object lock")]
    ObjectLocked,
    #[error("no such version")]
    NoSuchVersion,
    #[error("{0}")]
    InvalidSetting(String),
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
            Self::MoveChunk { chunk_id, to, .. } => {
                write!(f, "MoveChunk({chunk_id} to {})", to.disk_id)
            }
            Self::MoveReplicas { chunk_id, .. } => write!(f, "MoveReplicas({chunk_id})"),
            Self::MarkDiskLost { disk_id, .. } => write!(f, "MarkDiskLost({disk_id})"),
            Self::PlaceShard {
                chunk_id, index, ..
            } => write!(f, "PlaceShard({chunk_id} #{index})"),
            Self::CreateLockedBucket { name, .. } => write!(f, "CreateLockedBucket({name})"),
            Self::SetVersioning { bucket, enabled } => {
                write!(f, "SetVersioning({bucket}: {enabled})")
            }
            Self::SetObjectLock { bucket, .. } => write!(f, "SetObjectLock({bucket})"),
            Self::SetLifecycle { bucket, rules } => {
                write!(f, "SetLifecycle({bucket}: {} rules)", rules.len())
            }
            Self::DeleteVersion { bucket, .. } => write!(f, "DeleteVersion(in {bucket})"),
            Self::ChangeLock { bucket, .. } => write!(f, "ChangeLock(in {bucket})"),
            Self::Expire { bucket, items, .. } => {
                write!(f, "Expire({} in {bucket})", items.len())
            }
            Self::SetEncryption { bucket, enabled } => {
                write!(f, "SetEncryption({bucket}: {enabled})")
            }
            Self::SetTags { bucket, .. } => write!(f, "SetTags(in {bucket})"),
            Self::SetBucketSetting {
                bucket, setting, ..
            } => write!(f, "SetBucketSetting({bucket}: {})", setting.name()),
            Self::FinishEvents { events, .. } => write!(f, "FinishEvents({})", events.len()),
            Self::EnqueueExisting { bucket, items, .. } => {
                write!(f, "EnqueueExisting({} in {bucket})", items.len())
            }
            Self::SetServerSetting { name, .. } => write!(f, "SetServerSetting({name})"),
            Self::SetShare { bucket, .. } => write!(f, "SetShare(of {bucket})"),
            Self::Quiet(c) => write!(f, "Quiet({c})"),
            Self::FinishAborted { intents } => write!(f, "FinishAborted({})", intents.len()),
        }
    }
}
