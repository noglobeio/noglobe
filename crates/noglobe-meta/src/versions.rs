//! Versions of objects: publication, deletion, delete markers and locks.
//!
//! The versions of a key sort newest first, so the current one is always the
//! first; [`LatestPointer`] repeats which it is. A bucket that never had
//! versioning keeps one version per key and no version index, which costs its
//! writes nothing.
//!
//! Ids are chosen the same way on every replica: a data version has the id of
//! its object, a delete marker one made of its time and log position.

use std::io;

use noglobe_core::bucket::{Lock, ObjectLock, TAGGING};
use noglobe_core::id::VersionId;
use noglobe_core::manifest::{
    BucketRecord, ObjectData, ObjectVersion, VersionBody, VersioningState,
};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;

use crate::apply::{GC_DELAY_NANOS, Kv, LatestPointer, add_usage, del, get, put, queue_chunks};
use crate::apply::{store_err, sub_usage};
use crate::codec::{decode_value, invalid};
use crate::command::{
    CommandError, CommandResult, Expired, ExpiredKind, LockChange, Outcome, WhichVersion,
};
use crate::events::{COPIED, Entry, EventKind, emit};
use crate::keys;

type Found = Option<(u64, ObjectVersion)>;

/// A version that ends by itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObjectExpiry {
    pub at: Timestamp,
    pub bucket: BucketName,
    pub key: ObjectKey,
    pub seq: u64,
}

fn load(kv: &Kv<'_>, b: &BucketName, k: &ObjectKey, inv: u64) -> io::Result<ObjectVersion> {
    get(kv, &keys::version(b, k, inv))?
        .ok_or_else(|| invalid("a pointer refers to a missing version"))
}

/// The current version, which may be a delete marker.
pub(crate) fn current(kv: &Kv<'_>, b: &BucketName, k: &ObjectKey) -> io::Result<Found> {
    match get::<LatestPointer>(kv, &keys::latest(b, k))? {
        Some(p) => Ok(Some((p.inv_seq, load(kv, b, k, p.inv_seq)?))),
        None => Ok(None),
    }
}

/// `None` is the null version.
pub(crate) fn find(
    kv: &Kv<'_>,
    b: &BucketName,
    k: &ObjectKey,
    id: Option<VersionId>,
) -> io::Result<Found> {
    if let Some(inv) = get::<u64>(kv, &keys::version_index(b, k, id))? {
        return Ok(Some((inv, load(kv, b, k, inv)?)));
    }
    // From before versioning, or without it: not in the index.
    Ok(current(kv, b, k)?.filter(|(_, v)| id.is_none() && v.version_id.is_none()))
}

/// All versions, newest first, until `f` returns false.
pub(crate) fn each_version(
    kv: &Kv<'_>,
    b: &BucketName,
    k: &ObjectKey,
    mut f: impl FnMut(u64, ObjectVersion) -> bool,
) -> io::Result<()> {
    use redb::ReadableTable;
    let prefix = keys::versions(b, k);
    let end = keys::prefix_end(&prefix);
    for item in kv
        .range(prefix.as_slice()..end.as_slice())
        .map_err(store_err)?
    {
        let (key, v) = item.map_err(store_err)?;
        let inv = key.value()[prefix.len()..]
            .try_into()
            .map_err(|_| invalid("malformed version key"))?;
        if !f(u64::from_be_bytes(inv), decode_value(v.value())?) {
            break;
        }
    }
    Ok(())
}

/// Queue the chunks of a version for deletion.
fn release(
    kv: &mut Kv<'_>,
    b: &BucketName,
    k: &ObjectKey,
    (inv, version): (u64, &ObjectVersion),
    at: Timestamp,
) -> io::Result<()> {
    if let VersionBody::Data(d) = &version.body {
        if let Some(t) = d.expires_at() {
            del(kv, &keys::object_expiry(t, b, k, inv))?;
        }
        let due = Timestamp(at.0.saturating_add(GC_DELAY_NANOS));
        for p in &d.manifest.parts {
            queue_chunks(kv, b, k, &p.chunks, due)?;
        }
        sub_usage(kv, b, d.manifest.size)?;
    }
    Ok(())
}

/// Remove a version, and make the next one current if it was the current one.
fn remove(
    kv: &mut Kv<'_>,
    b: &BucketName,
    k: &ObjectKey,
    (inv, version): (u64, &ObjectVersion),
    at: Timestamp,
) -> io::Result<()> {
    release(kv, b, k, (inv, version), at)?;
    del(kv, &keys::version(b, k, inv))?;
    let latest = keys::latest(b, k);
    let was_current = get::<LatestPointer>(kv, &latest)?.is_some_and(|p| p.inv_seq == inv);
    let index = keys::version_index(b, k, version.version_id);
    if get::<u64>(kv, &index)? == Some(inv) {
        del(kv, &index)?;
        del(kv, &keys::lock(b, k, inv))?;
    }
    if was_current {
        let mut next = None;
        each_version(kv, b, k, |i, _| {
            next = Some(i);
            false
        })?;
        match next {
            Some(inv_seq) => put(kv, &latest, &LatestPointer { inv_seq })?,
            None => _ = del(kv, &latest)?,
        }
    }
    Ok(())
}

/// The lock a new version gets: what the client asked for in `headers`, from
/// which it is removed, or the default of the bucket.
pub(crate) fn lock_for(
    kv: &Kv<'_>,
    rec: &BucketRecord,
    created_at: Timestamp,
    headers: &mut std::collections::BTreeMap<String, String>,
) -> io::Result<Result<Option<Lock>, CommandError>> {
    let asked = match Lock::take(headers) {
        Ok(l) => l,
        Err(e) => return Ok(Err(CommandError::InvalidSetting(e.to_string()))),
    };
    let config = if rec.versioning == VersioningState::Enabled {
        get::<ObjectLock>(kv, &keys::object_lock(&rec.name))?
    } else {
        None
    };
    let Some(config) = config else {
        return Ok(match asked {
            None => Ok(None),
            Some(_) => Err(CommandError::InvalidSetting(
                "the bucket has no object lock".into(),
            )),
        });
    };
    let mut lock = asked.unwrap_or_default();
    if lock.retention.is_none() {
        lock.retention = config.default.map(|d| d.from(created_at));
    }
    Ok(Ok(Some(lock).filter(|l| *l != Lock::default())))
}

/// Before a new version is added: retire what it takes the place of.
/// Returns the version that is gone for good, if any.
fn make_room(
    kv: &mut Kv<'_>,
    rec: &BucketRecord,
    k: &ObjectKey,
    at: Timestamp,
) -> io::Result<Found> {
    let b = &rec.name;
    if rec.versioning == VersioningState::Enabled {
        // A version from before versioning can be found by its id from now on.
        if let Some((inv, v)) = current(kv, b, k)?
            && v.version_id.is_none()
        {
            put(kv, &keys::version_index(b, k, None), &inv)?;
        }
        return Ok(None);
    }
    if rec.versioning == VersioningState::Unversioned {
        // The common case: there is one version, and nothing else to look up.
        let Some((inv, old)) = current(kv, b, k)? else {
            return Ok(None);
        };
        release(kv, b, k, (inv, &old), at)?;
        del(kv, &keys::version(b, k, inv))?;
        del(kv, &keys::latest(b, k))?;
        return Ok(Some((inv, old)));
    }
    let Some((inv, old)) = find(kv, b, k, None)? else {
        return Ok(None);
    };
    remove(kv, b, k, (inv, &old), at)?;
    Ok(Some((inv, old)))
}

fn add(
    kv: &mut Kv<'_>,
    rec: &BucketRecord,
    version: &ObjectVersion,
    log_index: u64,
) -> io::Result<u64> {
    let (b, k, inv_seq) = (&rec.name, &version.key, u64::MAX - log_index);
    put(kv, &keys::version(b, k, inv_seq), version)?;
    put(kv, &keys::latest(b, k), &LatestPointer { inv_seq })?;
    if let VersionBody::Data(d) = &version.body
        && let Some(at) = d.expires_at()
    {
        let entry = ObjectExpiry {
            at,
            bucket: b.clone(),
            key: k.clone(),
            seq: inv_seq,
        };
        put(kv, &keys::object_expiry(at, b, k, inv_seq), &entry)?;
    }
    if rec.versioning != VersioningState::Unversioned {
        put(kv, &keys::version_index(b, k, version.version_id), &inv_seq)?;
    }
    Ok(inv_seq)
}

/// Make `data` the current version.
pub(crate) fn publish(
    kv: &mut Kv<'_>,
    rec: &BucketRecord,
    k: &ObjectKey,
    created_at: Timestamp,
    (mut data, lock): (ObjectData, Option<Lock>),
    (entry, kind): (&Entry, EventKind),
) -> io::Result<Outcome> {
    let kind = match data.headers.remove(COPIED) {
        Some(_) => EventKind::Copy,
        None => kind,
    };
    let replaced = make_room(kv, rec, k, created_at)?.is_some();
    add_usage(kv, &rec.name, data.manifest.size)?;
    let version_id = (rec.versioning == VersioningState::Enabled)
        .then(|| VersionId::from_bytes(*data.manifest.object_id.as_bytes()));
    let version = ObjectVersion {
        bucket: rec.name.clone(),
        key: k.clone(),
        version_id,
        created_at,
        body: VersionBody::Data(Box::new(data)),
    };
    let inv = add(kv, rec, &version, entry.index)?;
    emit(kv, entry, kind, &version, inv, created_at)?;
    if let Some(l) = lock {
        put(kv, &keys::lock(&rec.name, k, inv), &l)?;
    }
    Ok(published(rec, version_id, replaced))
}

fn published(rec: &BucketRecord, version: Option<VersionId>, replaced: bool) -> Outcome {
    match rec.versioning {
        VersioningState::Unversioned => Outcome::Published {
            replaced,
            idempotent_replay: false,
        },
        _ => Outcome::PublishedVersion { version },
    }
}

/// Was the object `data` published already? Then this is a repetition.
pub(crate) fn already_published(
    kv: &Kv<'_>,
    rec: &BucketRecord,
    k: &ObjectKey,
    object: noglobe_core::id::ObjectId,
) -> io::Result<Option<Outcome>> {
    let is_it = |v: &ObjectVersion| match &v.body {
        VersionBody::Data(d) => d.manifest.object_id == object,
        VersionBody::DeleteMarker => false,
    };
    let id = VersionId::from_bytes(*object.as_bytes());
    let found = match current(kv, &rec.name, k)? {
        Some((_, v)) if is_it(&v) => Some(v),
        _ => find(kv, &rec.name, k, Some(id))?.map(|(_, v)| v),
    };
    Ok(found.map(|v| match rec.versioning {
        VersioningState::Unversioned => Outcome::Published {
            replaced: false,
            idempotent_replay: true,
        },
        _ => Outcome::PublishedVersion {
            version: v.version_id,
        },
    }))
}

/// Delete without naming a version.
pub(crate) fn delete(
    kv: &mut Kv<'_>,
    rec: &BucketRecord,
    k: &ObjectKey,
    at: Timestamp,
    (entry, expired): (&Entry, bool),
) -> io::Result<Outcome> {
    let old = make_room(kv, rec, k, at)?;
    let version_id = match rec.versioning {
        VersioningState::Unversioned => {
            if let Some((inv, v)) = &old {
                let kind = if expired {
                    EventKind::Expired
                } else {
                    EventKind::Deleted
                };
                emit(kv, entry, kind, v, *inv, at)?;
            }
            return Ok(Outcome::Deleted {
                existed: old.is_some(),
            });
        }
        VersioningState::Suspended => None,
        VersioningState::Enabled => {
            let mut id = [0; 16];
            id[..8].copy_from_slice(&at.0.to_be_bytes());
            id[8..].copy_from_slice(&entry.index.to_be_bytes());
            Some(VersionId::from_bytes(id))
        }
    };
    let marker = ObjectVersion {
        bucket: rec.name.clone(),
        key: k.clone(),
        version_id,
        created_at: at,
        body: VersionBody::DeleteMarker,
    };
    let inv = add(kv, rec, &marker, entry.index)?;
    let kind = if expired {
        EventKind::ExpiredMarker
    } else {
        EventKind::MarkerCreated
    };
    emit(kv, entry, kind, &marker, inv, at)?;
    Ok(Outcome::MarkerCreated {
        version: version_id,
    })
}

fn lock_of(kv: &Kv<'_>, b: &BucketName, k: &ObjectKey, inv: u64) -> io::Result<Lock> {
    Ok(get(kv, &keys::lock(b, k, inv))?.unwrap_or_default())
}

/// Delete one version for good.
pub(crate) fn delete_version(
    kv: &mut Kv<'_>,
    b: &BucketName,
    k: &ObjectKey,
    id: Option<VersionId>,
    (at, bypass): (Timestamp, bool),
    entry: &Entry,
) -> io::Result<CommandResult> {
    let Some((inv, version)) = find(kv, b, k, id)? else {
        return Ok(Ok(Outcome::DeletedVersion {
            existed: false,
            marker: false,
        }));
    };
    if !lock_of(kv, b, k, inv)?.permits_deletion(at, bypass) {
        return Ok(Err(CommandError::ObjectLocked));
    }
    remove(kv, b, k, (inv, &version), at)?;
    emit(kv, entry, EventKind::Deleted, &version, inv, at)?;
    Ok(Ok(Outcome::DeletedVersion {
        existed: true,
        marker: matches!(version.body, VersionBody::DeleteMarker),
    }))
}

pub(crate) fn change_lock(
    kv: &mut Kv<'_>,
    b: &BucketName,
    k: &ObjectKey,
    which: WhichVersion,
    change: LockChange,
    (at, bypass): (Timestamp, bool),
) -> io::Result<CommandResult> {
    if get::<ObjectLock>(kv, &keys::object_lock(b))?.is_none() {
        return Ok(Err(CommandError::InvalidSetting(
            "the bucket has no object lock".into(),
        )));
    }
    let found = match which {
        WhichVersion::Current => current(kv, b, k)?,
        WhichVersion::Id(id) => find(kv, b, k, id)?,
    };
    let Some((inv, v)) = found.filter(|(_, v)| matches!(v.body, VersionBody::Data(_))) else {
        return Ok(Err(CommandError::NoSuchVersion));
    };
    let mut lock = lock_of(kv, b, k, inv)?;
    match change {
        LockChange::LegalHold(on) => lock.legal_hold = on,
        LockChange::Retention(r) => {
            if !lock.permits_retention(r, at, bypass) {
                return Ok(Err(CommandError::ObjectLocked));
            }
            lock.retention = r;
        }
    }
    // The lock is removed together with the index entry, so one must exist.
    put(kv, &keys::version_index(b, k, v.version_id), &inv)?;
    put(kv, &keys::lock(b, k, inv), &lock)?;
    Ok(Ok(Outcome::Done))
}

/// Replace the tags of a version.
pub(crate) fn set_tags(
    kv: &mut Kv<'_>,
    (b, k, which): (&BucketName, &ObjectKey, WhichVersion),
    tags: Option<&String>,
    at: Timestamp,
    entry: &Entry,
) -> io::Result<CommandResult> {
    let found = match which {
        WhichVersion::Current => current(kv, b, k)?,
        WhichVersion::Id(id) => find(kv, b, k, id)?,
    };
    let Some((inv, mut v)) = found else {
        return Ok(Err(CommandError::NoSuchVersion));
    };
    let VersionBody::Data(d) = &mut v.body else {
        return Ok(Err(CommandError::NoSuchVersion));
    };
    let kind = match tags {
        Some(t) => {
            d.headers.insert(TAGGING.into(), t.clone());
            EventKind::TagsSet
        }
        None => {
            d.headers.remove(TAGGING);
            EventKind::TagsRemoved
        }
    };
    let version_id = v.version_id;
    put(kv, &keys::version(b, k, inv), &v)?;
    emit(kv, entry, kind, &v, inv, at)?;
    Ok(Ok(Outcome::PublishedVersion {
        version: version_id,
    }))
}

/// Delete what a lifecycle rule selected, if it is still as it was.
pub(crate) fn expire(
    kv: &mut Kv<'_>,
    rec: &BucketRecord,
    items: &[Expired],
    at: Timestamp,
    entry: &Entry,
) -> io::Result<Outcome> {
    let (b, mut count) = (&rec.name, 0);
    for Expired { key, seq, kind } in items {
        let is_current =
            get::<LatestPointer>(kv, &keys::latest(b, key))?.is_some_and(|p| p.inv_seq == *seq);
        let Some(v) = get::<ObjectVersion>(kv, &keys::version(b, key, *seq))? else {
            continue;
        };
        let marker = matches!(v.body, VersionBody::DeleteMarker);
        match kind {
            ExpiredKind::Current if is_current && !marker => {
                delete(kv, rec, key, at, (entry, true))?;
            }
            ExpiredKind::Noncurrent
                if !is_current && lock_of(kv, b, key, *seq)?.permits_deletion(at, false) =>
            {
                remove(kv, b, key, (*seq, &v), at)?;
                emit(kv, entry, EventKind::Expired, &v, *seq, at)?;
            }
            ExpiredKind::Marker if is_current && marker => {
                let mut versions = 0;
                each_version(kv, b, key, |_, _| {
                    versions += 1;
                    versions < 2
                })?;
                if versions > 1 {
                    continue;
                }
                remove(kv, b, key, (*seq, &v), at)?;
            }
            _ => continue,
        }
        count += 1;
    }
    Ok(Outcome::Expired { count })
}
