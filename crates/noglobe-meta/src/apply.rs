//! Deterministic command semantics on a redb write transaction.

use std::io;

use noglobe_core::bucket::{ObjectLock, check_rules};
use noglobe_core::checksum::Checksum;
use noglobe_core::id::{ChunkId, DiskId, IntentId, UploadId};
use noglobe_core::manifest::{
    BucketRecord, ChunkLayout, ChunkRef, MANIFEST_FORMAT_VERSION, MultipartUpload, ObjectData,
    ObjectManifest, ObjectVersion, Shard, UploadedPart, VersionBody, VersioningState,
};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::{DurabilityPolicy, Redundancy};
use noglobe_core::time::Timestamp;
use noglobe_core::topology::PlacementTarget;
use noglobe_iam::policy::{Policy, PolicyKind};
use redb::{ReadableTable, Table, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize};

use crate::codec::{decode_value, encode_value};
use crate::command::{Command, CommandError, CommandResult, Outcome, Setting, WriteCondition};
use crate::events::{self, Entry, EventKind};
use crate::payloads::{self, PayloadRef};
use crate::{keys, versions};

/// Ordered metadata keyspace.
pub const KV: TableDefinition<&[u8], &[u8]> = TableDefinition::new("kv");

/// Delay before superseded/deleted chunks become deletable: an operator
/// recovery window (ADR-004). Part of state machine v1 semantics.
pub const GC_DELAY_NANOS: i64 = 24 * 3600 * 1_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentRecord {
    pub intent_id: IntentId,
    pub expires_at: Timestamp,
}

/// Points at the current version of an object (`P + 'L'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestPointer {
    pub inv_seq: u64,
}

/// A chunk awaiting deletion after its delay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcEntry {
    pub chunk_id: ChunkId,
    pub targets: Vec<PlacementTarget>,
    pub bucket: BucketName,
    pub key: ObjectKey,
    pub due: Timestamp,
}

/// An aborted intent; chunks whose header names it may be reclaimed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbortedIntent {
    pub intent_id: IntentId,
    pub bucket: BucketName,
    pub key: ObjectKey,
    pub at: Timestamp,
}

/// Reverse-index value (`disk → chunk`), carrying the owning object key so a
/// range split can partition it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskRef {
    pub bucket: BucketName,
    pub key: ObjectKey,
}

pub(crate) type Kv<'t> = Table<'t, &'static [u8], &'static [u8]>;

pub(crate) fn store_err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("redb: {e}"))
}

pub(crate) fn get<T: serde::de::DeserializeOwned>(
    kv: &Kv<'_>,
    key: &[u8],
) -> io::Result<Option<T>> {
    match kv.get(key).map_err(store_err)? {
        Some(v) => Ok(Some(decode_value(v.value())?)),
        None => Ok(None),
    }
}

pub(crate) fn put<T: Serialize>(kv: &mut Kv<'_>, key: &[u8], value: &T) -> io::Result<()> {
    kv.insert(key, encode_value(value)?.as_slice())
        .map_err(store_err)?;
    Ok(())
}

pub(crate) fn del(kv: &mut Kv<'_>, key: &[u8]) -> io::Result<bool> {
    Ok(kv.remove(key).map_err(store_err)?.is_some())
}

pub(crate) fn has_prefix(kv: &Kv<'_>, prefix: &[u8]) -> io::Result<bool> {
    let end = keys::prefix_end(prefix);
    Ok(kv
        .range(prefix..end.as_slice())
        .map_err(store_err)?
        .next()
        .is_some())
}

fn targets(c: &ChunkRef) -> Vec<PlacementTarget> {
    match &c.layout {
        ChunkLayout::Replicated { replicas } => replicas.clone(),
        ChunkLayout::ErasureCoded { shards, .. } => {
            shards.iter().flatten().map(|s| s.target).collect()
        }
        ChunkLayout::Inline { .. } => Vec::new(),
    }
}

/// Record that `chunks` belong to `key` (reverse index per disk), and queue
/// those with fewer than `copies` replicas for repair.
fn index_chunks(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    chunks: &[ChunkRef],
    policy: DurabilityPolicy,
) -> io::Result<()> {
    for c in chunks {
        if missing_replicas(c, policy) > 0 {
            put(
                kv,
                &keys::repair(c.chunk_id),
                &DiskRef {
                    bucket: bucket.clone(),
                    key: key.clone(),
                },
            )?;
        }
        for t in targets(c) {
            put(
                kv,
                &keys::disk_index(t.disk_id, c.chunk_id),
                &DiskRef {
                    bucket: bucket.clone(),
                    key: key.clone(),
                },
            )?;
        }
    }
    Ok(())
}

/// Replicas or shards a chunk lacks compared with its policy.
#[must_use]
pub fn missing_replicas(c: &ChunkRef, policy: DurabilityPolicy) -> usize {
    match (&c.layout, policy.redundancy) {
        (ChunkLayout::Replicated { replicas }, Redundancy::Replicated { copies, .. }) => {
            usize::from(copies).saturating_sub(replicas.len())
        }
        (ChunkLayout::ErasureCoded { shards, .. }, _) => {
            shards.iter().filter(|s| s.is_none()).count()
        }
        _ => 0,
    }
}

/// Unreference `chunks` and queue them for deletion at `due`.
pub(crate) fn queue_chunks(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    chunks: &[ChunkRef],
    due: Timestamp,
) -> io::Result<()> {
    for c in chunks {
        if matches!(c.layout, ChunkLayout::Inline { .. }) {
            payloads::remove(kv, &keys::inline_data(bucket, key, c.chunk_id))?;
            continue;
        }
        del(kv, &keys::repair(c.chunk_id))?;
        let targets = targets(c);
        for t in &targets {
            del(kv, &keys::disk_index(t.disk_id, c.chunk_id))?;
        }
        put(
            kv,
            &keys::gc(due, c.chunk_id),
            &GcEntry {
                chunk_id: c.chunk_id,
                targets,
                bucket: bucket.clone(),
                key: key.clone(),
                due,
            },
        )?;
    }
    Ok(())
}

/// Object count and logical bytes of a bucket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketUsage {
    pub objects: u64,
    pub bytes: u64,
}

pub(crate) fn add_usage(kv: &mut Kv<'_>, bucket: &BucketName, bytes: u64) -> io::Result<()> {
    let mut u = get::<BucketUsage>(kv, &keys::usage(bucket))?.unwrap_or_default();
    u.objects += 1;
    u.bytes = u.bytes.saturating_add(bytes);
    put(kv, &keys::usage(bucket), &u)
}

pub(crate) fn sub_usage(kv: &mut Kv<'_>, bucket: &BucketName, bytes: u64) -> io::Result<()> {
    let mut u = get::<BucketUsage>(kv, &keys::usage(bucket))?.unwrap_or_default();
    u.objects = u.objects.saturating_sub(1);
    u.bytes = u.bytes.saturating_sub(bytes);
    put(kv, &keys::usage(bucket), &u)
}

/// A bucket policy must parse and may only name its own bucket.
pub fn check_bucket_policy(doc: &str, bucket: &BucketName) -> Result<(), String> {
    use noglobe_iam::policy::document::Spec;
    let p = Policy::parse(doc, PolicyKind::Bucket).map_err(|e| e.to_string())?;
    let own = format!("arn:noglobe:s3:::{bucket}");
    for st in &p.statements {
        let (Spec::Is(pats) | Spec::Not(pats)) = &st.resources;
        for r in pats {
            if *r != own && !r.starts_with(&format!("{own}/")) {
                return Err(format!("resource {r:?} is not in bucket {bucket}"));
            }
        }
    }
    Ok(())
}

/// Apply one command at `log_index`. `Err` means an infrastructure failure
/// and aborts the whole batch; deterministic failures are `Ok(Err(..))`.
/// `place` tells where in the log the payload of the command can stay.
pub fn apply_command(
    txn: &WriteTransaction,
    cmd: &Command,
    log_index: u64,
    place: Option<&PayloadRef>,
) -> io::Result<CommandResult> {
    let mut kv = txn.open_table(KV).map_err(store_err)?;
    let (cmd, quiet) = match cmd {
        Command::Quiet(c) => (&**c, true),
        c => (c, false),
    };
    let entry = &Entry::new(log_index, quiet);
    match cmd {
        Command::Quiet(_) => Ok(Err(CommandError::InvalidSetting(
            "a command can only be quiet once".into(),
        ))),
        Command::CreateBucket {
            name,
            created_at,
            default_policy,
        }
        | Command::CreateLockedBucket {
            name,
            created_at,
            default_policy,
        } => {
            let key = keys::bucket(name);
            if kv.get(key.as_slice()).map_err(store_err)?.is_some() {
                return Ok(Err(CommandError::BucketAlreadyExists));
            }
            let locked = matches!(cmd, Command::CreateLockedBucket { .. });
            let rec = BucketRecord {
                name: name.clone(),
                created_at: *created_at,
                versioning: if locked {
                    VersioningState::Enabled
                } else {
                    VersioningState::Unversioned
                },
                default_policy: *default_policy,
                generation: log_index,
            };
            put(&mut kv, &key, &rec)?;
            if locked {
                put(&mut kv, &keys::object_lock(name), &ObjectLock::default())?;
            }
            Ok(Ok(Outcome::Done))
        }
        Command::DeleteBucket { name } => {
            let key = keys::bucket(name);
            if kv.get(key.as_slice()).map_err(store_err)?.is_none() {
                return Ok(Err(CommandError::NoSuchBucket));
            }
            if has_prefix(&kv, &keys::bucket_objects(name))? {
                return Ok(Err(CommandError::BucketNotEmpty));
            }
            del(&mut kv, &key)?;
            for key in [
                keys::bucket_policy(name),
                keys::usage(name),
                keys::object_lock(name),
                keys::lifecycle(name),
                keys::encryption(name),
                keys::routes(name),
            ] {
                del(&mut kv, &key)?;
            }
            for s in Setting::ALL {
                del(&mut kv, &keys::bucket_setting(name, s))?;
            }
            // A new bucket of this name must not be public because of the old.
            let shares = keys::join2(keys::SHARE, name.as_str().as_bytes(), b"");
            let end = keys::prefix_end(&shares);
            kv.retain_in(shares.as_slice()..end.as_slice(), |_, _| false)
                .map_err(store_err)?;
            Ok(Ok(Outcome::Done))
        }
        Command::BeginIntent {
            intent_id,
            bucket,
            key,
            expires_at,
        } => {
            if kv
                .get(keys::bucket(bucket).as_slice())
                .map_err(store_err)?
                .is_none()
            {
                return Ok(Err(CommandError::NoSuchBucket));
            }
            put(
                &mut kv,
                &keys::intent(bucket, key, *intent_id),
                &IntentRecord {
                    intent_id: *intent_id,
                    expires_at: *expires_at,
                },
            )?;
            put(
                &mut kv,
                &keys::intent_expiry(*expires_at, *intent_id),
                &DiskRef {
                    bucket: bucket.clone(),
                    key: key.clone(),
                },
            )?;
            Ok(Ok(Outcome::Done))
        }
        Command::AbortIntent {
            intent_id,
            bucket,
            key,
            at,
        } => {
            if abort_intent(&mut kv, *intent_id, bucket, key, *at)? {
                Ok(Ok(Outcome::Done))
            } else {
                Ok(Err(CommandError::NoSuchIntent))
            }
        }
        Command::PublishVersion {
            intent_id,
            bucket,
            key,
            created_at,
            data,
            condition,
        } => publish(
            &mut kv,
            *intent_id,
            bucket,
            key,
            *created_at,
            data,
            condition.as_ref(),
            entry,
        ),
        Command::PutInline {
            bucket,
            key,
            created_at,
            data,
            condition,
        } => put_inline(
            &mut kv,
            bucket,
            key,
            *created_at,
            data,
            condition.as_ref(),
            entry,
            place,
        ),
        Command::MoveReplicas {
            bucket,
            key,
            chunk_id,
            add,
            drop,
        } => change_chunk(&mut kv, bucket, key, *chunk_id, |layout, policy| {
            move_replicas(layout, usize::from(policy.read_minimum()), add, drop)
        }),
        Command::PlaceShard {
            bucket,
            key,
            chunk_id,
            index,
            shard,
        } => change_chunk(&mut kv, bucket, key, *chunk_id, |layout, _| {
            place_shard(layout, *index, shard)
        }),
        Command::MoveChunk {
            bucket,
            key,
            chunk_id,
            from,
            to,
            at,
        } => {
            let mut left = None;
            let r = change_chunk(&mut kv, bucket, key, *chunk_id, |layout, _| {
                left = move_one(layout, *from, *to)?;
                Ok(())
            })?;
            if let (Ok(_), Some(left)) = (&r, left) {
                let due = Timestamp(at.0.saturating_add(GC_DELAY_NANOS));
                let entry = GcEntry {
                    chunk_id: *chunk_id,
                    targets: vec![left],
                    bucket: bucket.clone(),
                    key: key.clone(),
                    due,
                };
                put(&mut kv, &keys::gc(due, *chunk_id), &entry)?;
            }
            Ok(r)
        }
        Command::MarkDiskLost { disk_id, at } => {
            put(&mut kv, &keys::lost_disk(*disk_id), at)?;
            Ok(Ok(Outcome::Done))
        }
        Command::DeleteObject { bucket, key, at } => with_bucket(&mut kv, bucket, |kv, rec| {
            Ok(Ok(versions::delete(kv, rec, key, *at, (entry, false))?))
        }),
        Command::DeleteVersion {
            bucket,
            key,
            version,
            bypass,
            at,
        } => with_bucket(&mut kv, bucket, |kv, _| {
            versions::delete_version(kv, bucket, key, *version, (*at, *bypass), entry)
        }),
        Command::ChangeLock {
            bucket,
            key,
            version,
            change,
            bypass,
            at,
        } => with_bucket(&mut kv, bucket, |kv, _| {
            versions::change_lock(kv, bucket, key, *version, *change, (*at, *bypass))
        }),
        Command::Expire { bucket, items, at } => with_bucket(&mut kv, bucket, |kv, rec| {
            Ok(Ok(versions::expire(kv, rec, items, *at, entry)?))
        }),
        Command::SetVersioning { bucket, enabled } => with_bucket(&mut kv, bucket, |kv, rec| {
            if !enabled && get::<ObjectLock>(kv, &keys::object_lock(bucket))?.is_some() {
                return Ok(Err(CommandError::InvalidSetting(
                    "versioning cannot be suspended in a bucket with object lock".into(),
                )));
            }
            rec.versioning = if *enabled {
                VersioningState::Enabled
            } else {
                VersioningState::Suspended
            };
            put(kv, &keys::bucket(bucket), rec)?;
            Ok(Ok(Outcome::Done))
        }),
        Command::SetObjectLock { bucket, lock } => with_bucket(&mut kv, bucket, |kv, rec| {
            rec.versioning = VersioningState::Enabled;
            put(kv, &keys::bucket(bucket), rec)?;
            put(kv, &keys::object_lock(bucket), lock)?;
            Ok(Ok(Outcome::Done))
        }),
        Command::SetTags {
            bucket,
            key,
            version,
            tags,
            at,
        } => with_bucket(&mut kv, bucket, |kv, _| {
            versions::set_tags(kv, (bucket, key, *version), tags.as_ref(), *at, entry)
        }),
        Command::SetBucketSetting {
            bucket,
            setting,
            value,
            routes,
        } => with_bucket(&mut kv, bucket, |kv, _| {
            let key = keys::bucket_setting(bucket, *setting);
            match value {
                Some(v) => put(kv, &key, v)?,
                None => _ = del(kv, &key)?,
            }
            if *setting == Setting::Lifecycle {
                del(kv, &keys::lifecycle(bucket))?;
            }
            events::set_routes(kv, bucket, *setting, routes)?;
            Ok(Ok(Outcome::Done))
        }),
        Command::SetShare { bucket, id, value } => with_bucket(&mut kv, bucket, |kv, _| {
            let key = keys::join2(keys::SHARE, bucket.as_str().as_bytes(), id.as_bytes());
            match value {
                Some(v) => put(kv, &key, v)?,
                None => _ = del(kv, &key)?,
            }
            Ok(Ok(Outcome::Done))
        }),
        Command::SetServerSetting { name, value } => {
            let key = keys::join(keys::SERVER_SETTING, name.as_bytes());
            match value {
                Some(v) => put(&mut kv, &key, v)?,
                None => _ = del(&mut kv, &key)?,
            }
            Ok(Ok(Outcome::Done))
        }
        Command::FinishEvents { queue, events } => events::finish(&mut kv, *queue, events),
        Command::EnqueueExisting {
            bucket,
            queue,
            items,
            at,
        } => events::enqueue(&mut kv, entry, bucket, *queue, items, *at),
        Command::SetLifecycle { bucket, rules } => with_bucket(&mut kv, bucket, |kv, _| {
            del(kv, &keys::bucket_setting(bucket, Setting::Lifecycle))?;
            if rules.is_empty() {
                del(kv, &keys::lifecycle(bucket))?;
            } else if let Err(e) = check_rules(rules) {
                return Ok(Err(CommandError::InvalidSetting(e.to_string())));
            } else {
                put(kv, &keys::lifecycle(bucket), rules)?;
            }
            Ok(Ok(Outcome::Done))
        }),
        Command::SetEncryption { bucket, enabled } => with_bucket(&mut kv, bucket, |kv, _| {
            if *enabled {
                put(kv, &keys::encryption(bucket), &true)?;
            } else {
                del(kv, &keys::encryption(bucket))?;
            }
            Ok(Ok(Outcome::Done))
        }),
        Command::Iam(c) => crate::iam::apply(&mut kv, c),
        Command::CreateUpload { upload } => {
            let Some(rec) = get::<BucketRecord>(&kv, &keys::bucket(&upload.bucket))? else {
                return Ok(Err(CommandError::NoSuchBucket));
            };
            // Refused now rather than after gigabytes were transferred.
            let mut headers = upload.headers.clone();
            if let Err(e) = versions::lock_for(&kv, &rec, upload.initiated_at, &mut headers)? {
                return Ok(Err(e));
            }
            let (b, k, id) = (&upload.bucket, &upload.key, upload.upload_id);
            put(&mut kv, &keys::upload(b, k, id), upload.as_ref())?;
            put(&mut kv, &keys::upload_index(b, k, id), &())?;
            Ok(Ok(Outcome::Done))
        }
        Command::PutPart {
            intent_id,
            bucket,
            key,
            upload_id,
            part,
        } => put_part(&mut kv, *intent_id, bucket, key, *upload_id, part),
        Command::CompleteUpload {
            bucket,
            key,
            upload_id,
            parts,
            etag,
            condition,
            at,
        } => complete_upload(
            &mut kv,
            bucket,
            key,
            *upload_id,
            parts,
            etag,
            condition.as_ref(),
            *at,
            entry,
        ),
        Command::AbortUpload {
            bucket,
            key,
            upload_id,
            at,
        } => {
            if get::<MultipartUpload>(&kv, &keys::upload(bucket, key, *upload_id))?.is_none() {
                return Ok(Err(CommandError::NoSuchUpload));
            }
            for p in take_upload(&mut kv, bucket, key, *upload_id)? {
                // Never visible to anyone, so no recovery window is needed.
                queue_chunks(&mut kv, bucket, key, &p.manifest.chunks, *at)?;
            }
            Ok(Ok(Outcome::Done))
        }
        Command::SetBucketPolicy { bucket, document } => {
            if kv
                .get(keys::bucket(bucket).as_slice())
                .map_err(store_err)?
                .is_none()
            {
                return Ok(Err(CommandError::NoSuchBucket));
            }
            match document {
                Some(d) => {
                    if let Err(e) = check_bucket_policy(d, bucket) {
                        return Ok(Err(CommandError::InvalidBucketPolicy(e)));
                    }
                    put(&mut kv, &keys::bucket_policy(bucket), d)?;
                }
                None => {
                    del(&mut kv, &keys::bucket_policy(bucket))?;
                }
            }
            Ok(Ok(Outcome::Done))
        }
        Command::FinishGc { entries } => {
            for (due, chunk) in entries {
                del(&mut kv, &keys::gc(*due, *chunk))?;
            }
            Ok(Ok(Outcome::Done))
        }
        Command::FinishAborted { intents } => {
            for id in intents {
                del(&mut kv, &keys::aborted(*id))?;
            }
            Ok(Ok(Outcome::Done))
        }
        Command::ExpireIntents { now, limit } => {
            let prefix = keys::intent_expiry_prefix();
            let end = [prefix.as_slice(), &keys::ts_be(*now), &[0xFF; 17]].concat();
            let mut due = Vec::new();
            for item in kv
                .range(prefix.as_slice()..end.as_slice())
                .map_err(store_err)?
            {
                if due.len() >= *limit as usize {
                    break;
                }
                let (k, v) = item.map_err(store_err)?;
                let k = k.value();
                let id_bytes: [u8; 16] = k[k.len() - 16..].try_into().map_err(store_err)?;
                let owner: DiskRef = decode_value(v.value())?;
                due.push((IntentId::from_bytes(id_bytes), owner));
            }
            let mut count = 0;
            for (id, owner) in due {
                if abort_intent(&mut kv, id, &owner.bucket, &owner.key, *now)? {
                    count += 1;
                }
            }
            Ok(Ok(Outcome::Expired { count }))
        }
    }
}

fn with_bucket(
    kv: &mut Kv<'_>,
    name: &BucketName,
    f: impl FnOnce(&mut Kv<'_>, &mut BucketRecord) -> io::Result<CommandResult>,
) -> io::Result<CommandResult> {
    match get::<BucketRecord>(kv, &keys::bucket(name))? {
        Some(mut rec) => f(kv, &mut rec),
        None => Ok(Err(CommandError::NoSuchBucket)),
    }
}

fn abort_intent(
    kv: &mut Kv<'_>,
    id: IntentId,
    bucket: &BucketName,
    key: &ObjectKey,
    at: Timestamp,
) -> io::Result<bool> {
    let ikey = keys::intent(bucket, key, id);
    let Some(rec) = get::<IntentRecord>(kv, &ikey)? else {
        return Ok(false);
    };
    del(kv, &ikey)?;
    del(kv, &keys::intent_expiry(rec.expires_at, id))?;
    put(
        kv,
        &keys::aborted(id),
        &AbortedIntent {
            intent_id: id,
            bucket: bucket.clone(),
            key: key.clone(),
            at,
        },
    )?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn publish(
    kv: &mut Kv<'_>,
    intent_id: IntentId,
    bucket: &BucketName,
    key: &ObjectKey,
    created_at: Timestamp,
    data: &ObjectData,
    condition: Option<&WriteCondition>,
    entry: &Entry,
) -> io::Result<CommandResult> {
    let Some(brec) = get::<BucketRecord>(kv, &keys::bucket(bucket))? else {
        return Ok(Err(CommandError::NoSuchBucket));
    };
    let ikey = keys::intent(bucket, key, intent_id);
    let Some(intent) = get::<IntentRecord>(kv, &ikey)? else {
        // Idempotent replay: the same publication was already applied.
        let done = versions::already_published(kv, &brec, key, data.manifest.object_id)?;
        return Ok(done.ok_or(CommandError::NoSuchIntent));
    };
    if let Err(e) = data.manifest.validate() {
        return Ok(Err(CommandError::InvalidManifest(e.to_string())));
    }
    if !condition_holds(kv, bucket, key, condition)? {
        return Ok(Err(CommandError::PreconditionFailed));
    }
    let mut data = data.clone();
    let lock = match versions::lock_for(kv, &brec, created_at, &mut data.headers)? {
        Ok(l) => l,
        Err(e) => return Ok(Err(e)),
    };
    for p in &data.manifest.parts {
        index_chunks(kv, bucket, key, &p.chunks, data.manifest.policy)?;
    }
    let done = versions::publish(
        kv,
        &brec,
        key,
        created_at,
        (data, lock),
        (entry, EventKind::Put),
    )?;
    del(kv, &ikey)?;
    del(kv, &keys::intent_expiry(intent.expires_at, intent_id))?;
    Ok(Ok(done))
}

/// Publish an object whose payload is in the command (no intent, no chunks).
#[allow(clippy::too_many_arguments)]
fn put_inline(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    created_at: Timestamp,
    data: &ObjectData,
    condition: Option<&WriteCondition>,
    entry: &Entry,
    place: Option<&PayloadRef>,
) -> io::Result<CommandResult> {
    let Some(brec) = get::<BucketRecord>(kv, &keys::bucket(bucket))? else {
        return Ok(Err(CommandError::NoSuchBucket));
    };
    if let Err(e) = data.manifest.validate() {
        return Ok(Err(CommandError::InvalidManifest(e.to_string())));
    }
    if !condition_holds(kv, bucket, key, condition)? {
        return Ok(Err(CommandError::PreconditionFailed));
    }
    let mut data = data.clone();
    let mut payloads = Vec::new();
    for c in data.manifest.parts.iter_mut().flat_map(|p| &mut p.chunks) {
        match &mut c.layout {
            ChunkLayout::Inline { payload } if payload.len() as u64 == c.len => {
                payloads.push((c.chunk_id, std::mem::take(payload)));
            }
            _ => {
                return Ok(Err(CommandError::InvalidManifest(
                    "chunk without its payload".into(),
                )));
            }
        }
    }
    let lock = match versions::lock_for(kv, &brec, created_at, &mut data.headers)? {
        Ok(l) => l,
        Err(e) => return Ok(Err(e)),
    };
    let done = versions::publish(
        kv,
        &brec,
        key,
        created_at,
        (data, lock),
        (entry, EventKind::Put),
    )?;
    for (id, payload) in payloads {
        payloads::insert(kv, &keys::inline_data(bucket, key, id), &payload, place)?;
    }
    Ok(Ok(done))
}

pub(crate) fn holds(v: &ObjectVersion, chunk: ChunkId) -> bool {
    let VersionBody::Data(d) = &v.body else {
        return false;
    };
    let mut chunks = d.manifest.parts.iter().flat_map(|p| &p.chunks);
    chunks.any(|c| c.chunk_id == chunk)
}

/// Change where one chunk of a published version is stored, and keep the
/// reverse index and the repair queue in step.
fn change_chunk(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    chunk_id: ChunkId,
    change: impl FnOnce(&mut ChunkLayout, DurabilityPolicy) -> Result<(), CommandError>,
) -> io::Result<CommandResult> {
    let mut found = None;
    versions::each_version(kv, bucket, key, |inv, v| {
        if holds(&v, chunk_id) {
            found = Some((inv, v));
        }
        found.is_none()
    })?;
    let Some((inv, mut version)) = found else {
        return Ok(Err(CommandError::ChunkNotCurrent));
    };
    let VersionBody::Data(d) = &mut version.body else {
        return Ok(Err(CommandError::ChunkNotCurrent));
    };
    let policy = d.manifest.policy;
    let chunk = d
        .manifest
        .parts
        .iter_mut()
        .flat_map(|p| &mut p.chunks)
        .find(|c| c.chunk_id == chunk_id);
    let Some(chunk) = chunk else {
        return Ok(Err(CommandError::ChunkNotCurrent));
    };
    let old = targets(chunk);
    if let Err(e) = change(&mut chunk.layout, policy) {
        return Ok(Err(e));
    }
    let next = targets(chunk);
    let missing = missing_replicas(chunk, policy);
    let owner = DiskRef {
        bucket: bucket.clone(),
        key: key.clone(),
    };
    for r in old {
        del(kv, &keys::disk_index(r.disk_id, chunk_id))?;
    }
    for r in &next {
        put(kv, &keys::disk_index(r.disk_id, chunk_id), &owner)?;
    }
    if missing == 0 {
        del(kv, &keys::repair(chunk_id))?;
    } else {
        put(kv, &keys::repair(chunk_id), &owner)?;
    }
    put(kv, &keys::version(bucket, key, inv), &version)?;
    Ok(Ok(Outcome::Done))
}

/// Fails if fewer than `least` would be left, which is what reading needs:
/// forgetting them would turn damage into certain loss.
fn move_replicas(
    layout: &mut ChunkLayout,
    least: usize,
    add: &[PlacementTarget],
    drop: &[DiskId],
) -> Result<(), CommandError> {
    let too_few = |m: &str| Err(CommandError::InvalidManifest(m.into()));
    match layout {
        ChunkLayout::Replicated { replicas } => {
            let mut next = replicas.clone();
            next.retain(|r| !drop.contains(&r.disk_id));
            for t in add {
                if !next.iter().any(|r| r.disk_id == t.disk_id) {
                    next.push(*t);
                }
            }
            if next.len() < least {
                return too_few("a chunk needs at least one replica");
            }
            *replicas = next;
            Ok(())
        }
        // A new shard needs its position: that is `PlaceShard`.
        ChunkLayout::ErasureCoded { shards, .. } if add.is_empty() => {
            let mut next = shards.clone();
            for s in &mut next {
                if s.as_ref().is_some_and(|s| drop.contains(&s.target.disk_id)) {
                    *s = None;
                }
            }
            if next.iter().flatten().count() < least {
                return too_few("too few shards would be left to read the chunk");
            }
            *shards = next;
            Ok(())
        }
        _ => Err(CommandError::ChunkNotCurrent),
    }
}

/// Let `to` take the place of `from`, which is returned. `None` if that has
/// happened already.
fn move_one(
    layout: &mut ChunkLayout,
    from: DiskId,
    to: PlacementTarget,
) -> Result<Option<PlacementTarget>, CommandError> {
    let mut all: Vec<&mut PlacementTarget> = match layout {
        ChunkLayout::Replicated { replicas } => replicas.iter_mut().collect(),
        ChunkLayout::ErasureCoded { shards, .. } => {
            shards.iter_mut().flatten().map(|s| &mut s.target).collect()
        }
        ChunkLayout::Inline { .. } => Vec::new(),
    };
    let there = all.iter().any(|t| t.disk_id == to.disk_id);
    match all.iter_mut().find(|t| t.disk_id == from) {
        Some(t) if !there => Ok(Some(std::mem::replace(*t, to))),
        None if there => Ok(None),
        _ => Err(CommandError::ChunkNotCurrent),
    }
}

fn place_shard(layout: &mut ChunkLayout, index: u8, shard: &Shard) -> Result<(), CommandError> {
    let ChunkLayout::ErasureCoded { shards, .. } = layout else {
        return Err(CommandError::ChunkNotCurrent);
    };
    let disk = shard.target.disk_id;
    let elsewhere = |(i, s): (usize, &Option<Shard>)| {
        i != usize::from(index) && s.as_ref().is_some_and(|s| s.target.disk_id == disk)
    };
    if shards.iter().enumerate().any(elsewhere) {
        return Err(CommandError::InvalidManifest(
            "two shards on one disk".into(),
        ));
    }
    match shards.get_mut(usize::from(index)) {
        Some(slot @ None) => {
            *slot = Some(shard.clone());
            Ok(())
        }
        // Repeated after a lost answer.
        Some(Some(have)) if have == shard => Ok(()),
        _ => Err(CommandError::ChunkNotCurrent),
    }
}

fn condition_holds(
    kv: &Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    condition: Option<&WriteCondition>,
) -> io::Result<bool> {
    let Some(condition) = condition else {
        return Ok(true);
    };
    let etag = versions::current(kv, bucket, key)?.and_then(|(_, v)| match v.body {
        VersionBody::Data(d) => Some(d.etag),
        VersionBody::DeleteMarker => None,
    });
    Ok(match condition {
        WriteCondition::IfNoneMatch => etag.is_none(),
        WriteCondition::IfMatch(want) => etag.as_ref() == Some(want),
    })
}

fn put_part(
    kv: &mut Kv<'_>,
    intent_id: IntentId,
    bucket: &BucketName,
    key: &ObjectKey,
    upload_id: UploadId,
    part: &UploadedPart,
) -> io::Result<CommandResult> {
    let ikey = keys::intent(bucket, key, intent_id);
    let pkey = keys::upload_part(bucket, key, upload_id, part.manifest.part_number);
    let Some(intent) = get::<IntentRecord>(kv, &ikey)? else {
        // Idempotent replay: exactly this part is already recorded.
        return Ok(match get::<UploadedPart>(kv, &pkey)? {
            Some(p) if p == *part => Ok(Outcome::Done),
            _ => Err(CommandError::NoSuchIntent),
        });
    };
    let Some(up) = get::<MultipartUpload>(kv, &keys::upload(bucket, key, upload_id))? else {
        return Ok(Err(CommandError::NoSuchUpload));
    };
    let size = part.manifest.size;
    let check = ObjectManifest {
        format_version: MANIFEST_FORMAT_VERSION,
        object_id: MultipartUpload::object_id(upload_id),
        size,
        policy: up.policy,
        parts: if size == 0 {
            vec![]
        } else {
            vec![part.manifest.clone()]
        },
    };
    if let Err(e) = check.validate() {
        return Ok(Err(CommandError::InvalidManifest(e.to_string())));
    }
    if let Some(old) = get::<UploadedPart>(kv, &pkey)? {
        queue_chunks(kv, bucket, key, &old.manifest.chunks, part.uploaded_at)?;
    }
    index_chunks(kv, bucket, key, &part.manifest.chunks, up.policy)?;
    put(kv, &pkey, part)?;
    del(kv, &ikey)?;
    del(kv, &keys::intent_expiry(intent.expires_at, intent_id))?;
    Ok(Ok(Outcome::Done))
}

/// Remove an upload's records and return its parts in order.
fn take_upload(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    id: UploadId,
) -> io::Result<Vec<UploadedPart>> {
    let ukey = keys::upload(bucket, key, id);
    let mut found = Vec::new();
    for item in kv
        .range(ukey.as_slice()..keys::prefix_end(&ukey).as_slice())
        .map_err(store_err)?
    {
        let (k, v) = item.map_err(store_err)?;
        let k = k.value().to_vec();
        if k.len() > ukey.len() {
            found.push((k, Some(decode_value::<UploadedPart>(v.value())?)));
        } else {
            found.push((k, None));
        }
    }
    let mut parts = Vec::new();
    for (k, p) in found {
        del(kv, &k)?;
        parts.extend(p);
    }
    del(kv, &keys::upload_index(bucket, key, id))?;
    Ok(parts)
}

/// Smallest part allowed anywhere but at the end (S3).
pub const MIN_PART_SIZE: u64 = 5 * 1024 * 1024;
/// Room for 10,000 parts of 5 GiB, encrypted.
pub const MAX_OBJECT_SIZE: u64 = 50 * 1024 * 1024 * 1024 * 1024;

#[allow(clippy::too_many_arguments)]
fn complete_upload(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    upload_id: UploadId,
    listed: &[(u32, Checksum)],
    etag: &str,
    condition: Option<&WriteCondition>,
    at: Timestamp,
    entry: &Entry,
) -> io::Result<CommandResult> {
    let object_id = MultipartUpload::object_id(upload_id);
    let Some(brec) = get::<BucketRecord>(kv, &keys::bucket(bucket))? else {
        return Ok(Err(CommandError::NoSuchBucket));
    };
    let Some(mut up) = get::<MultipartUpload>(kv, &keys::upload(bucket, key, upload_id))? else {
        let done = versions::already_published(kv, &brec, key, object_id)?;
        return Ok(done.ok_or(CommandError::NoSuchUpload));
    };
    let mut chosen: Vec<UploadedPart> = Vec::with_capacity(listed.len());
    let (mut prev, mut size) = (0u32, 0u64);
    for (i, (n, md5)) in listed.iter().enumerate() {
        let part = get::<UploadedPart>(kv, &keys::upload_part(bucket, key, upload_id, *n))?;
        let Some(part) = part.filter(|p| *n > prev && p.manifest.md5 == *md5) else {
            return Ok(Err(CommandError::InvalidPart(*n)));
        };
        if part.manifest.size < MIN_PART_SIZE && i + 1 < listed.len() {
            return Ok(Err(CommandError::PartTooSmall(*n)));
        }
        prev = *n;
        size = size.saturating_add(part.manifest.size);
        chosen.push(part);
    }
    if chosen.is_empty() {
        return Ok(Err(CommandError::InvalidPart(0)));
    }
    if size > MAX_OBJECT_SIZE {
        return Ok(Err(CommandError::ObjectTooLarge));
    }
    if !condition_holds(kv, bucket, key, condition)? {
        return Ok(Err(CommandError::PreconditionFailed));
    }
    let lock = match versions::lock_for(kv, &brec, at, &mut up.headers)? {
        Ok(l) => l,
        Err(e) => return Ok(Err(e)),
    };
    let manifest = ObjectManifest {
        format_version: MANIFEST_FORMAT_VERSION,
        object_id,
        size,
        policy: up.policy,
        parts: chosen
            .into_iter()
            .map(|p| p.manifest)
            .filter(|p| p.size > 0)
            .collect(),
    };
    if let Err(e) = manifest.validate() {
        return Ok(Err(CommandError::InvalidManifest(e.to_string())));
    }
    for p in take_upload(kv, bucket, key, upload_id)? {
        let n = p.manifest.part_number;
        if !listed.iter().any(|(l, _)| *l == n) {
            queue_chunks(kv, bucket, key, &p.manifest.chunks, at)?;
        }
    }
    let data = ObjectData {
        etag: etag.to_string(),
        content_type: up.content_type,
        user_metadata: up.user_metadata,
        headers: up.headers,
        checksums: Vec::new(),
        manifest,
    };
    let done = versions::publish(
        kv,
        &brec,
        key,
        at,
        (data, lock),
        (entry, EventKind::Multipart),
    )?;
    Ok(Ok(done))
}
