//! Deterministic command semantics on a redb write transaction.

use std::io;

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
use crate::command::{Command, CommandError, CommandResult, Outcome, WriteCondition};
use crate::keys;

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
fn queue_chunks(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    chunks: &[ChunkRef],
    due: Timestamp,
) -> io::Result<()> {
    for c in chunks {
        if matches!(c.layout, ChunkLayout::Inline { .. }) {
            del(kv, &keys::inline_data(bucket, key, c.chunk_id))?;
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

fn add_usage(kv: &mut Kv<'_>, bucket: &BucketName, bytes: u64) -> io::Result<()> {
    let mut u = get::<BucketUsage>(kv, &keys::usage(bucket))?.unwrap_or_default();
    u.objects += 1;
    u.bytes = u.bytes.saturating_add(bytes);
    put(kv, &keys::usage(bucket), &u)
}

fn sub_usage(kv: &mut Kv<'_>, bucket: &BucketName, bytes: u64) -> io::Result<()> {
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
pub fn apply_command(
    txn: &WriteTransaction,
    cmd: &Command,
    log_index: u64,
) -> io::Result<CommandResult> {
    let mut kv = txn.open_table(KV).map_err(store_err)?;
    match cmd {
        Command::CreateBucket {
            name,
            created_at,
            default_policy,
        } => {
            let key = keys::bucket(name);
            if kv.get(key.as_slice()).map_err(store_err)?.is_some() {
                return Ok(Err(CommandError::BucketAlreadyExists));
            }
            let rec = BucketRecord {
                name: name.clone(),
                created_at: *created_at,
                versioning: VersioningState::Unversioned,
                default_policy: *default_policy,
                generation: log_index,
            };
            put(&mut kv, &key, &rec)?;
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
            del(&mut kv, &keys::bucket_policy(name))?;
            del(&mut kv, &keys::usage(name))?;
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
            log_index,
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
            log_index,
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
        Command::MarkDiskLost { disk_id, at } => {
            put(&mut kv, &keys::lost_disk(*disk_id), at)?;
            Ok(Ok(Outcome::Done))
        }
        Command::DeleteObject { bucket, key, at } => {
            if kv
                .get(keys::bucket(bucket).as_slice())
                .map_err(store_err)?
                .is_none()
            {
                return Ok(Err(CommandError::NoSuchBucket));
            }
            let existed = remove_current(&mut kv, bucket, key, *at)?;
            Ok(Ok(Outcome::Deleted { existed }))
        }
        Command::Iam(c) => crate::iam::apply(&mut kv, c),
        Command::CreateUpload { upload } => {
            if kv
                .get(keys::bucket(&upload.bucket).as_slice())
                .map_err(store_err)?
                .is_none()
            {
                return Ok(Err(CommandError::NoSuchBucket));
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
            log_index,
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

fn current(
    kv: &Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
) -> io::Result<Option<(u64, ObjectVersion)>> {
    let Some(ptr) = get::<LatestPointer>(kv, &keys::latest(bucket, key))? else {
        return Ok(None);
    };
    let v = get::<ObjectVersion>(kv, &keys::version(bucket, key, ptr.inv_seq))?
        .ok_or_else(|| crate::codec::invalid("latest pointer refers to a missing version"))?;
    Ok(Some((ptr.inv_seq, v)))
}

/// Remove the current (unversioned) object, queueing its chunks for GC.
fn remove_current(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    at: Timestamp,
) -> io::Result<bool> {
    let Some((inv, old)) = current(kv, bucket, key)? else {
        return Ok(false);
    };
    if let VersionBody::Data(d) = &old.body {
        let due = Timestamp(at.0.saturating_add(GC_DELAY_NANOS));
        for p in &d.manifest.parts {
            queue_chunks(kv, bucket, key, &p.chunks, due)?;
        }
        sub_usage(kv, bucket, d.manifest.size)?;
    }
    del(kv, &keys::version(bucket, key, inv))?;
    del(kv, &keys::latest(bucket, key))?;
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
    log_index: u64,
) -> io::Result<CommandResult> {
    let Some(brec) = get::<BucketRecord>(kv, &keys::bucket(bucket))? else {
        return Ok(Err(CommandError::NoSuchBucket));
    };
    let cur = current(kv, bucket, key)?;
    let ikey = keys::intent(bucket, key, intent_id);
    let Some(intent) = get::<IntentRecord>(kv, &ikey)? else {
        // Idempotent replay: the same publication was already applied.
        if let Some((_, VersionBody::Data(d))) = cur.as_ref().map(|(i, v)| (i, &v.body))
            && d.manifest.object_id == data.manifest.object_id
        {
            return Ok(Ok(Outcome::Published {
                replaced: false,
                idempotent_replay: true,
            }));
        }
        return Ok(Err(CommandError::NoSuchIntent));
    };
    if let Err(e) = data.manifest.validate() {
        return Ok(Err(CommandError::InvalidManifest(e.to_string())));
    }
    if !condition_holds(cur.as_ref().map(|(_, v)| v), condition) {
        return Ok(Err(CommandError::PreconditionFailed));
    }
    debug_assert_eq!(brec.versioning, VersioningState::Unversioned);
    let replaced = set_current(kv, bucket, key, created_at, data.clone(), log_index)?;
    for p in &data.manifest.parts {
        index_chunks(kv, bucket, key, &p.chunks, data.manifest.policy)?;
    }
    del(kv, &ikey)?;
    del(kv, &keys::intent_expiry(intent.expires_at, intent_id))?;
    Ok(Ok(Outcome::Published {
        replaced,
        idempotent_replay: false,
    }))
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
    log_index: u64,
) -> io::Result<CommandResult> {
    if kv
        .get(keys::bucket(bucket).as_slice())
        .map_err(store_err)?
        .is_none()
    {
        return Ok(Err(CommandError::NoSuchBucket));
    }
    if let Err(e) = data.manifest.validate() {
        return Ok(Err(CommandError::InvalidManifest(e.to_string())));
    }
    let cur = current(kv, bucket, key)?;
    if !condition_holds(cur.as_ref().map(|(_, v)| v), condition) {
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
    // Retire the old version first: it may own a payload record as well.
    let replaced = set_current(kv, bucket, key, created_at, data, log_index)?;
    for (id, payload) in payloads {
        put(kv, &keys::inline_data(bucket, key, id), &payload)?;
    }
    Ok(Ok(Outcome::Published {
        replaced,
        idempotent_replay: false,
    }))
}

/// Change where one chunk of a current object is stored, and keep the reverse
/// index and the repair queue in step.
fn change_chunk(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    chunk_id: ChunkId,
    change: impl FnOnce(&mut ChunkLayout, DurabilityPolicy) -> Result<(), CommandError>,
) -> io::Result<CommandResult> {
    let Some((inv, mut version)) = current(kv, bucket, key)? else {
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

fn condition_holds(cur: Option<&ObjectVersion>, condition: Option<&WriteCondition>) -> bool {
    let etag = cur.and_then(|v| match &v.body {
        VersionBody::Data(d) => Some(d.etag.as_str()),
        VersionBody::DeleteMarker => None,
    });
    match condition {
        Some(WriteCondition::IfNoneMatch) => etag.is_none(),
        Some(WriteCondition::IfMatch(want)) => etag == Some(want.as_str()),
        None => true,
    }
}

/// Make `data` the current object, retiring the previous one.
fn set_current(
    kv: &mut Kv<'_>,
    bucket: &BucketName,
    key: &ObjectKey,
    created_at: Timestamp,
    data: ObjectData,
    log_index: u64,
) -> io::Result<bool> {
    let replaced = remove_current(kv, bucket, key, created_at)?;
    add_usage(kv, bucket, data.manifest.size)?;
    let inv_seq = u64::MAX - log_index;
    let version = ObjectVersion {
        bucket: bucket.clone(),
        key: key.clone(),
        version_id: None,
        created_at,
        body: VersionBody::Data(Box::new(data)),
    };
    put(kv, &keys::version(bucket, key, inv_seq), &version)?;
    put(kv, &keys::latest(bucket, key), &LatestPointer { inv_seq })?;
    Ok(replaced)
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
pub const MAX_OBJECT_SIZE: u64 = 5 * 1024 * 1024 * 1024 * 1024;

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
    log_index: u64,
) -> io::Result<CommandResult> {
    let object_id = MultipartUpload::object_id(upload_id);
    let cur = current(kv, bucket, key)?.map(|(_, v)| v);
    let Some(up) = get::<MultipartUpload>(kv, &keys::upload(bucket, key, upload_id))? else {
        // A repeated completion of the object that is still current.
        if let Some(VersionBody::Data(d)) = cur.as_ref().map(|v| &v.body)
            && d.manifest.object_id == object_id
            && d.etag == etag
        {
            return Ok(Ok(Outcome::Published {
                replaced: false,
                idempotent_replay: true,
            }));
        }
        return Ok(Err(CommandError::NoSuchUpload));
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
    if !condition_holds(cur.as_ref(), condition) {
        return Ok(Err(CommandError::PreconditionFailed));
    }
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
    let replaced = set_current(kv, bucket, key, at, data, log_index)?;
    Ok(Ok(Outcome::Published {
        replaced,
        idempotent_replay: false,
    }))
}
