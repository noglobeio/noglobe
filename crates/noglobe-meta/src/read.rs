//! Read access to applied metadata. Callers obtain a [`ReadView`] from
//! [`crate::MetaGroup::read`], which first establishes linearizability.

use std::io;

use bytes::Bytes;
use noglobe_core::bucket::{self, LifecycleRule, Lock, ObjectLock};
use noglobe_core::id::{ChunkId, DiskId, IntentId, UploadId, VersionId};
use noglobe_core::manifest::{
    BucketRecord, ChunkLayout, MultipartUpload, ObjectVersion, UploadedPart, VersionBody,
};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;
use redb::{ReadOnlyTable, ReadTransaction, ReadableTable};

use crate::apply::{AbortedIntent, BucketUsage, DiskRef, GcEntry, KV, LatestPointer};
use crate::codec::{decode_value, invalid};
use crate::command::Setting;
use crate::events::{Event, EventId, QueueId, QueueState};
use crate::keys;
use crate::payloads::Payloads;
use crate::versions::ObjectExpiry;
use noglobe_iam::model::{
    AccessKeyRecord, ExternalIdentityRecord, GroupRecord, IdentityProviderRecord, PolicyRecord,
    SessionRecord, UserRecord,
};

fn store_err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("redb: {e}"))
}

/// A consistent snapshot of applied metadata (one redb read transaction).
#[derive(Debug)]
pub struct ReadView {
    payloads: Option<Payloads>,
    kv: Option<ReadOnlyTable<&'static [u8], &'static [u8]>>,
}

/// One entry of an object listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedObject {
    pub key: ObjectKey,
    pub version: ObjectVersion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListEntry {
    Object(Box<ListedObject>),
    /// A rolled-up common prefix.
    Prefix(String),
}

impl ListEntry {
    /// Position to pass as `after` to continue behind this entry.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Object(o) => o.key.as_str(),
            Self::Prefix(p) => p,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListPage {
    pub entries: Vec<ListEntry>,
    pub truncated: bool,
}

/// Position in a listing of versions: behind version `seq` of `key`, or behind
/// everything `key` stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionPosition {
    pub key: String,
    pub seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionEntry {
    Version {
        /// Smaller for newer versions of the same key.
        seq: u64,
        is_latest: bool,
        version: Box<ObjectVersion>,
    },
    /// A rolled-up common prefix.
    Prefix(String),
}

impl VersionEntry {
    #[must_use]
    pub fn position(&self) -> VersionPosition {
        match self {
            Self::Version { seq, version, .. } => VersionPosition {
                key: version.key.as_str().to_string(),
                seq: Some(*seq),
            },
            Self::Prefix(p) => VersionPosition {
                key: p.clone(),
                seq: None,
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionPage {
    pub entries: Vec<VersionEntry>,
    pub truncated: bool,
}

/// `key` up to the first `delimiter` behind `prefix`.
fn roll_up(key: &str, prefix: &str, delimiter: Option<&str>) -> Option<String> {
    let d = delimiter?;
    let rest = key.strip_prefix(prefix)?;
    let i = rest.find(d)?;
    Some(key[..prefix.len() + i + d.len()].to_string())
}

impl ReadView {
    pub(crate) fn new(txn: &ReadTransaction, payloads: Option<Payloads>) -> io::Result<Self> {
        match txn.open_table(KV) {
            Ok(t) => Ok(Self {
                kv: Some(t),
                payloads,
            }),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(Self { kv: None, payloads }),
            Err(e) => Err(store_err(e)),
        }
    }

    fn get<T: serde::de::DeserializeOwned>(&self, key: &[u8]) -> io::Result<Option<T>> {
        let Some(kv) = &self.kv else { return Ok(None) };
        match kv.get(key).map_err(store_err)? {
            Some(v) => Ok(Some(decode_value(v.value())?)),
            None => Ok(None),
        }
    }

    /// Decode every value whose key starts with `prefix`, up to `limit`.
    fn scan<T: serde::de::DeserializeOwned>(
        &self,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> io::Result<Vec<T>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for item in kv.range(start..end).map_err(store_err)? {
            if out.len() >= limit {
                break;
            }
            let (_, v) = item.map_err(store_err)?;
            out.push(decode_value(v.value())?);
        }
        Ok(out)
    }

    /// Values together with what `key` makes of the rest of their keys.
    fn scan_keys<K, T: serde::de::DeserializeOwned>(
        &self,
        prefix: &[u8],
        limit: usize,
        key: impl Fn(&[u8]) -> Option<K>,
    ) -> io::Result<Vec<(K, T)>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let end = keys::prefix_end(prefix);
        let mut out = Vec::new();
        for item in kv.range(prefix..end.as_slice()).map_err(store_err)? {
            if out.len() >= limit {
                break;
            }
            let (k, v) = item.map_err(store_err)?;
            let k = k.value().get(prefix.len()..).and_then(&key);
            let k = k.ok_or_else(|| invalid("malformed key"))?;
            out.push((k, decode_value(v.value())?));
        }
        Ok(out)
    }

    pub fn bucket(&self, name: &BucketName) -> io::Result<Option<BucketRecord>> {
        self.get(&keys::bucket(name))
    }

    pub fn buckets(&self) -> io::Result<Vec<BucketRecord>> {
        self.scan(
            keys::BUCKET_PREFIX,
            &keys::prefix_end(keys::BUCKET_PREFIX),
            usize::MAX,
        )
    }

    /// Current version of `key`, if any, with the payload of inline chunks.
    /// It may be a delete marker.
    pub fn object(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
    ) -> io::Result<Option<ObjectVersion>> {
        match self.get::<LatestPointer>(&keys::latest(bucket, key))? {
            Some(p) => self.complete(bucket, key, p.inv_seq).map(Some),
            None => Ok(None),
        }
    }

    /// Like [`Self::object`], for a certain version; `None` is the null one.
    pub fn object_version(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
        id: Option<VersionId>,
    ) -> io::Result<Option<ObjectVersion>> {
        match self.find(bucket, key, id)? {
            Some(inv) => self.complete(bucket, key, inv).map(Some),
            None => Ok(None),
        }
    }

    /// Position of a version within its key.
    fn find(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
        id: Option<VersionId>,
    ) -> io::Result<Option<u64>> {
        if let Some(inv) = self.get::<u64>(&keys::version_index(bucket, key, id))? {
            return Ok(Some(inv));
        }
        if id.is_some() {
            return Ok(None);
        }
        let Some(p) = self.get::<LatestPointer>(&keys::latest(bucket, key))? else {
            return Ok(None);
        };
        let v = self.version(bucket, key, p.inv_seq)?;
        Ok(v.version_id.is_none().then_some(p.inv_seq))
    }

    fn version(&self, b: &BucketName, k: &ObjectKey, inv: u64) -> io::Result<ObjectVersion> {
        self.get(&keys::version(b, k, inv))?
            .ok_or_else(|| invalid("a pointer refers to a missing version"))
    }

    fn payload(&self, key: &[u8]) -> io::Result<Option<Bytes>> {
        let Some(kv) = &self.kv else {
            return Ok(None);
        };
        let value = kv.get(key).map_err(store_err)?;
        value
            .map(|v| match &self.payloads {
                Some(p) => p.resolve(v.value()),
                None => decode_value(v.value()),
            })
            .transpose()
    }

    fn complete(&self, b: &BucketName, k: &ObjectKey, inv: u64) -> io::Result<ObjectVersion> {
        let mut v = self.version(b, k, inv)?;
        if let VersionBody::Data(d) = &mut v.body {
            for c in d.manifest.parts.iter_mut().flat_map(|p| &mut p.chunks) {
                if let ChunkLayout::Inline { payload } = &mut c.layout {
                    *payload = self
                        .payload(&keys::inline_data(b, k, c.chunk_id))?
                        .ok_or_else(|| invalid("inline payload is missing"))?;
                }
            }
        }
        Ok(v)
    }

    /// Protection of a version against deletion.
    pub fn lock(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
        id: Option<VersionId>,
    ) -> io::Result<Lock> {
        let Some(inv) = self.find(bucket, key, id)? else {
            return Ok(Lock::default());
        };
        self.lock_at(bucket, key, inv)
    }

    /// Protection of the version at a position reported by
    /// [`Self::list_versions`].
    pub fn lock_at(&self, bucket: &BucketName, key: &ObjectKey, seq: u64) -> io::Result<Lock> {
        Ok(self.get(&keys::lock(bucket, key, seq))?.unwrap_or_default())
    }

    /// Position of a version, as in [`VersionPosition::seq`].
    pub fn version_seq(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
        id: Option<VersionId>,
    ) -> io::Result<Option<u64>> {
        self.find(bucket, key, id)
    }

    pub fn object_lock(&self, bucket: &BucketName) -> io::Result<Option<ObjectLock>> {
        self.get(&keys::object_lock(bucket))
    }

    /// Are new objects of the bucket encrypted by default?
    pub fn encryption(&self, bucket: &BucketName) -> io::Result<bool> {
        Ok(self.get(&keys::encryption(bucket))?.unwrap_or(false))
    }

    pub fn lifecycle(&self, bucket: &BucketName) -> io::Result<Vec<LifecycleRule>> {
        if let Some(s) = self.bucket_setting(bucket, Setting::Lifecycle)? {
            return bucket::rules_from_json(&s).map_err(|e| invalid(e.to_string()));
        }
        Ok(self.get(&keys::lifecycle(bucket))?.unwrap_or_default())
    }

    /// JSON of a setting.
    pub fn bucket_setting(&self, b: &BucketName, s: Setting) -> io::Result<Option<String>> {
        self.get(&keys::bucket_setting(b, s))
    }

    pub fn share(&self, b: &BucketName, id: &str) -> io::Result<Option<String>> {
        self.get(&keys::join2(
            keys::SHARE,
            b.as_str().as_bytes(),
            id.as_bytes(),
        ))
    }

    /// What is shared of a bucket and has an id that begins with `prefix`, by
    /// the rest of the id.
    pub fn shares(
        &self,
        b: &BucketName,
        prefix: &str,
        limit: usize,
    ) -> io::Result<Vec<(String, String)>> {
        let prefix = keys::join2(keys::SHARE, b.as_str().as_bytes(), prefix.as_bytes());
        self.scan_keys(&prefix, limit, |k| String::from_utf8(k.to_vec()).ok())
    }

    /// JSON of a setting of the whole deployment.
    pub fn server_setting(&self, name: &str) -> io::Result<Option<String>> {
        self.get(&keys::join(keys::SERVER_SETTING, name.as_bytes()))
    }

    /// Settings whose name begins with `prefix`, by the rest of the name.
    pub fn server_settings(&self, prefix: &str) -> io::Result<Vec<(String, String)>> {
        let prefix = keys::join(keys::SERVER_SETTING, prefix.as_bytes());
        self.scan_keys(&prefix, usize::MAX, |k| String::from_utf8(k.to_vec()).ok())
    }

    pub fn queue(&self, queue: &QueueId) -> io::Result<QueueState> {
        Ok(self.get(&keys::queue_state(queue))?.unwrap_or_default())
    }

    /// The oldest events of a queue.
    pub fn queued(&self, queue: &QueueId, limit: usize) -> io::Result<Vec<(EventId, Event)>> {
        self.scan_keys(&keys::queue(queue), limit, |id| {
            let (log, n) = id.split_at_checked(8)?;
            let log = u64::from_be_bytes(log.try_into().ok()?);
            Some((log, u32::from_be_bytes(n.try_into().ok()?)))
        })
    }

    /// Queues that are not empty.
    pub fn queues(&self) -> io::Result<Vec<(QueueId, QueueState)>> {
        self.scan_keys(&keys::queue_states(), usize::MAX, |id| id.try_into().ok())
    }

    /// The version of `key` that `chunk` belongs to.
    pub fn version_with_chunk(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
        chunk: ChunkId,
    ) -> io::Result<Option<ObjectVersion>> {
        let Some(kv) = &self.kv else { return Ok(None) };
        let prefix = keys::versions(bucket, key);
        for item in kv
            .range(prefix.as_slice()..keys::prefix_end(&prefix).as_slice())
            .map_err(store_err)?
        {
            let v: ObjectVersion = decode_value(item.map_err(store_err)?.1.value())?;
            if crate::apply::holds(&v, chunk) {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// One page of all versions: keys in order, the versions of each newest
    /// first. `after` is the position of the last entry of the page before.
    pub fn list_versions(
        &self,
        bucket: &BucketName,
        prefix: &str,
        delimiter: Option<&str>,
        after: Option<&VersionPosition>,
        limit: usize,
    ) -> io::Result<VersionPage> {
        let mut page = VersionPage::default();
        let Some(kv) = &self.kv else { return Ok(page) };
        let delimiter = delimiter.filter(|d| !d.is_empty());
        let base = keys::bucket_objects(bucket);
        let at = |s: &str| [base.as_slice(), s.as_bytes()].concat();
        let end = keys::prefix_end(&at(prefix));
        let mut start = at(prefix);
        if let Some(p) = after {
            let rolled = roll_up(&p.key, prefix, delimiter).as_deref() == Some(&*p.key);
            let next = match p.seq {
                Some(seq) => {
                    let mut k = at(&p.key);
                    k.extend_from_slice(&[0, keys::T_VERSION]);
                    k.extend_from_slice(&seq.to_be_bytes());
                    keys::prefix_end(&k)
                }
                None if rolled => keys::prefix_end(&at(&p.key)),
                None => keys::prefix_end(&[at(&p.key).as_slice(), b"\0"].concat()),
            };
            start = start.max(next);
        }
        // The first version of a key is the current one, unless the page
        // begins in the middle of the key.
        let mut last_key = after
            .filter(|p| p.seq.is_some())
            .map(|p| p.key.clone())
            .unwrap_or_default();
        'seek: while start < end {
            for item in kv
                .range(start.as_slice()..end.as_slice())
                .map_err(store_err)?
            {
                let (k, v) = item.map_err(store_err)?;
                let Some((key, ty, rest)) = keys::parse_object_key(k.value(), base.len()) else {
                    return Err(invalid("malformed object key"));
                };
                if ty != keys::T_VERSION {
                    continue;
                }
                if page.entries.len() >= limit {
                    page.truncated = true;
                    return Ok(page);
                }
                if let Some(p) = roll_up(key, prefix, delimiter) {
                    start = keys::prefix_end(&at(&p));
                    page.entries.push(VersionEntry::Prefix(p));
                    continue 'seek;
                }
                let seq = rest
                    .try_into()
                    .map_err(|_| invalid("malformed version key"))?;
                page.entries.push(VersionEntry::Version {
                    seq: u64::from_be_bytes(seq),
                    is_latest: key != last_key,
                    version: Box::new(decode_value(v.value())?),
                });
                last_key = key.to_string();
            }
            break;
        }
        Ok(page)
    }

    /// Chunks with fewer replicas than wanted: `(chunk, owner)`.
    pub fn repair_queue(&self, limit: usize) -> io::Result<Vec<(ChunkId, DiskRef)>> {
        self.chunk_refs(&keys::repair_prefix(), None, limit)
    }

    /// Chunks stored on `disk`, in id order after `after`.
    pub fn chunks_on(
        &self,
        disk: DiskId,
        after: Option<ChunkId>,
        limit: usize,
    ) -> io::Result<Vec<(ChunkId, DiskRef)>> {
        self.chunk_refs(&keys::disk_index_prefix(disk), after, limit)
    }

    fn chunk_refs(
        &self,
        prefix: &[u8],
        after: Option<ChunkId>,
        limit: usize,
    ) -> io::Result<Vec<(ChunkId, DiskRef)>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let start = match after {
            Some(id) => keys::prefix_end(&[prefix, id.as_bytes()].concat()),
            None => prefix.to_vec(),
        };
        let mut out = Vec::new();
        for item in kv
            .range(start.as_slice()..keys::prefix_end(prefix).as_slice())
            .map_err(store_err)?
            .take(limit)
        {
            let (k, v) = item.map_err(store_err)?;
            let id: [u8; 16] = k.value()[prefix.len()..]
                .try_into()
                .map_err(|_| invalid("malformed chunk index key"))?;
            out.push((ChunkId::from_bytes(id), decode_value(v.value())?));
        }
        Ok(out)
    }

    /// Every disk on which at least one chunk is recorded.
    pub fn disks_in_use(&self) -> io::Result<Vec<DiskId>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let prefix = keys::disk_prefix();
        let end = keys::prefix_end(&prefix);
        let mut start = prefix.clone();
        let mut out = Vec::new();
        loop {
            // One lookup per disk: jump over all chunks of the last one.
            let next = kv
                .range(start.as_slice()..end.as_slice())
                .map_err(store_err)?
                .next();
            let Some(item) = next else {
                return Ok(out);
            };
            let k = item.map_err(store_err)?.0;
            let id: [u8; 16] = k
                .value()
                .get(prefix.len()..prefix.len() + 16)
                .and_then(|b| b.try_into().ok())
                .ok_or_else(|| invalid("malformed disk index key"))?;
            let id = DiskId::from_bytes(id);
            start = keys::prefix_end(&keys::disk_index_prefix(id));
            out.push(id);
        }
    }

    /// Disks declared permanently lost.
    pub fn lost_disks(&self) -> io::Result<Vec<DiskId>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for item in kv
            .range(keys::LOST_DISK..keys::prefix_end(keys::LOST_DISK).as_slice())
            .map_err(store_err)?
        {
            let k = item.map_err(store_err)?.0;
            let id: [u8; 16] = k.value()[keys::LOST_DISK.len()..]
                .try_into()
                .map_err(|_| invalid("malformed lost-disk key"))?;
            out.push(DiskId::from_bytes(id));
        }
        Ok(out)
    }

    /// Objects in key order whose key starts with `prefix` and is strictly
    /// greater than `start_after`, at most `limit`.
    pub fn list_objects(
        &self,
        bucket: &BucketName,
        prefix: &str,
        start_after: Option<&str>,
        limit: usize,
    ) -> io::Result<Vec<ListedObject>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let base = keys::bucket_objects(bucket);
        let scan_prefix = [base.as_slice(), prefix.as_bytes()].concat();
        let start = match start_after {
            // Skip every record of `start_after` itself.
            Some(s) if s.as_bytes() >= prefix.as_bytes() => {
                keys::prefix_end(&[base.as_slice(), s.as_bytes(), b"\0"].concat())
            }
            _ => scan_prefix.clone(),
        };
        let end = keys::prefix_end(&scan_prefix);
        let mut out = Vec::new();
        if start >= end {
            return Ok(out);
        }
        for item in kv
            .range(start.as_slice()..end.as_slice())
            .map_err(store_err)?
        {
            if out.len() >= limit {
                break;
            }
            let (k, v) = item.map_err(store_err)?;
            let Some((key, ty, _)) = keys::parse_object_key(k.value(), base.len()) else {
                return Err(invalid("malformed object key"));
            };
            if ty != keys::T_LATEST {
                continue;
            }
            let ptr: LatestPointer = decode_value(v.value())?;
            let key = ObjectKey::new(key).map_err(|e| invalid(e.to_string()))?;
            let version = self
                .get::<ObjectVersion>(&keys::version(bucket, &key, ptr.inv_seq))?
                .ok_or_else(|| invalid("latest pointer refers to a missing version"))?;
            if matches!(version.body, VersionBody::DeleteMarker) {
                continue;
            }
            out.push(ListedObject { key, version });
        }
        Ok(out)
    }

    /// One page of a listing in key order. Keys sharing a prefix up to
    /// `delimiter` (after `prefix`) are rolled up into one entry, which is
    /// skipped over instead of being scanned.
    pub fn list_page(
        &self,
        bucket: &BucketName,
        prefix: &str,
        delimiter: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> io::Result<ListPage> {
        let mut page = ListPage::default();
        let Some(kv) = &self.kv else { return Ok(page) };
        let delimiter = delimiter.filter(|d| !d.is_empty());
        let rollup = |key: &str| roll_up(key, prefix, delimiter);
        let base = keys::bucket_objects(bucket);
        let at = |s: &str| [base.as_slice(), s.as_bytes()].concat();
        let end = keys::prefix_end(&at(prefix));
        let mut start = at(prefix);
        if let Some(a) = after {
            let next = if rollup(a).as_deref() == Some(a) {
                // Resuming after a rolled-up prefix skips all of it.
                keys::prefix_end(&at(a))
            } else {
                keys::prefix_end(&[at(a).as_slice(), b"\0"].concat())
            };
            start = start.max(next);
        }
        'seek: while start < end {
            let mut skipped = 0;
            for item in kv
                .range(start.as_slice()..end.as_slice())
                .map_err(store_err)?
            {
                let (k, v) = item.map_err(store_err)?;
                let Some((key, ty, _)) = keys::parse_object_key(k.value(), base.len()) else {
                    return Err(invalid("malformed object key"));
                };
                if ty != keys::T_LATEST {
                    skipped += 1;
                    if skipped < 16 {
                        continue;
                    }
                    // Many versions: jump over the rest of them.
                    let latest = [at(key).as_slice(), &[0, keys::T_LATEST]].concat();
                    start = if k.value() < latest.as_slice() {
                        latest
                    } else {
                        keys::prefix_end(&[at(key).as_slice(), b"\0"].concat())
                    };
                    continue 'seek;
                }
                skipped = 0;
                let ptr: LatestPointer = decode_value(v.value())?;
                let key = ObjectKey::new(key).map_err(|e| invalid(e.to_string()))?;
                let version = self.version(bucket, &key, ptr.inv_seq)?;
                if matches!(version.body, VersionBody::DeleteMarker) {
                    continue;
                }
                if page.entries.len() >= limit {
                    page.truncated = true;
                    return Ok(page);
                }
                if let Some(p) = rollup(key.as_str()) {
                    start = keys::prefix_end(&at(&p));
                    page.entries.push(ListEntry::Prefix(p));
                    continue 'seek;
                }
                page.entries
                    .push(ListEntry::Object(Box::new(ListedObject { key, version })));
            }
            break;
        }
        Ok(page)
    }

    pub fn bucket_policy(&self, bucket: &BucketName) -> io::Result<Option<String>> {
        self.get(&keys::bucket_policy(bucket))
    }

    pub fn bucket_usage(&self, bucket: &BucketName) -> io::Result<BucketUsage> {
        Ok(self.get(&keys::usage(bucket))?.unwrap_or_default())
    }

    pub fn upload(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
        id: UploadId,
    ) -> io::Result<Option<MultipartUpload>> {
        self.get(&keys::upload(bucket, key, id))
    }

    /// Parts with a number greater than `after`, in order.
    pub fn upload_parts(
        &self,
        bucket: &BucketName,
        key: &ObjectKey,
        id: UploadId,
        after: u32,
        limit: usize,
    ) -> io::Result<Vec<UploadedPart>> {
        let start = keys::upload_part(bucket, key, id, after.saturating_add(1));
        self.scan(
            &start,
            &keys::prefix_end(&keys::upload(bucket, key, id)),
            limit,
        )
    }

    /// Open uploads of a bucket in (key, upload id) order, after the given
    /// position.
    pub fn uploads(
        &self,
        bucket: &BucketName,
        prefix: &str,
        after: Option<(&str, Option<UploadId>)>,
        limit: usize,
    ) -> io::Result<Vec<MultipartUpload>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let base = keys::upload_index_prefix(bucket);
        let from = [base.as_slice(), prefix.as_bytes()].concat();
        let end = keys::prefix_end(&from);
        let mut start = from;
        if let Some((k, id)) = after {
            let k = [base.as_slice(), k.as_bytes(), b"\0"].concat();
            start = start.max(match id {
                Some(id) => keys::prefix_end(&[k.as_slice(), id.as_bytes()].concat()),
                None => keys::prefix_end(&k),
            });
        }
        let mut out = Vec::new();
        if start >= end {
            return Ok(out);
        }
        for item in kv
            .range(start.as_slice()..end.as_slice())
            .map_err(store_err)?
        {
            if out.len() >= limit {
                break;
            }
            let k = item.map_err(store_err)?.0.value()[base.len()..].to_vec();
            let bad = || invalid("malformed upload index key");
            let split = k.len().checked_sub(17).ok_or_else(bad)?;
            let id: [u8; 16] = k[split + 1..].try_into().map_err(|_| bad())?;
            let key = std::str::from_utf8(&k[..split]).map_err(|_| bad())?;
            let key = ObjectKey::new(key).map_err(|_| bad())?;
            let up = self
                .upload(bucket, &key, UploadId::from_bytes(id))?
                .ok_or_else(|| invalid("upload index refers to a missing upload"))?;
            out.push(up);
        }
        Ok(out)
    }

    /// Unresolved write intents, oldest expiry first.
    pub fn open_intents(&self, limit: usize) -> io::Result<Vec<(IntentId, BucketName, ObjectKey)>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let prefix = keys::intent_expiry_prefix();
        let mut out = Vec::new();
        for item in kv
            .range(prefix.as_slice()..keys::prefix_end(&prefix).as_slice())
            .map_err(store_err)?
        {
            if out.len() >= limit {
                break;
            }
            let (k, v) = item.map_err(store_err)?;
            let k = k.value();
            let id: [u8; 16] = k[k.len() - 16..]
                .try_into()
                .map_err(|_| invalid("malformed intent index key"))?;
            let r: DiskRef = decode_value(v.value())?;
            out.push((IntentId::from_bytes(id), r.bucket, r.key));
        }
        Ok(out)
    }

    /// Does any published object or uploaded part use this chunk?
    pub fn chunk_in_use(&self, disk: DiskId, chunk: ChunkId) -> io::Result<bool> {
        Ok(self
            .get::<DiskRef>(&keys::disk_index(disk, chunk))?
            .is_some())
    }

    /// GC entries due at or before `now`.
    pub fn gc_due(&self, now: Timestamp, limit: usize) -> io::Result<Vec<GcEntry>> {
        let prefix = keys::gc_prefix();
        let end = [prefix.as_slice(), &keys::ts_be(now), &[0xFF; 17]].concat();
        self.scan(&prefix, &end, limit)
    }

    /// Versions whose own time has come, soonest first. `after`: the last one
    /// of the page before.
    pub fn expired_objects(
        &self,
        now: Timestamp,
        after: Option<&ObjectExpiry>,
        limit: usize,
    ) -> io::Result<Vec<ObjectExpiry>> {
        let start = match after {
            None => keys::object_expiry_prefix(),
            Some(e) => {
                let mut k = keys::object_expiry(e.at, &e.bucket, &e.key, e.seq);
                k.push(0);
                k
            }
        };
        let end = [
            keys::object_expiry_prefix().as_slice(),
            &keys::ts_be(Timestamp(now.0.saturating_add(1))),
        ]
        .concat();
        self.scan(&start, &end, limit)
    }

    /// Where the current version of a key is, and whether it is a delete marker.
    pub fn current_seq(&self, b: &BucketName, k: &ObjectKey) -> io::Result<Option<(u64, bool)>> {
        let Some(p) = self.get::<LatestPointer>(&keys::latest(b, k))? else {
            return Ok(None);
        };
        let v = self.get::<ObjectVersion>(&keys::version(b, k, p.inv_seq))?;
        Ok(v.map(|v| (p.inv_seq, matches!(v.body, VersionBody::DeleteMarker))))
    }

    /// All queued GC entries regardless of due time.
    pub fn gc_all(&self, limit: usize) -> io::Result<Vec<GcEntry>> {
        let prefix = keys::gc_prefix();
        self.scan(&prefix, &keys::prefix_end(&prefix), limit)
    }

    pub fn aborted_intents(&self, limit: usize) -> io::Result<Vec<AbortedIntent>> {
        let prefix = keys::aborted_prefix();
        self.scan(&prefix, &keys::prefix_end(&prefix), limit)
    }

    // ---------- IAM (control keyspace) ----------

    pub fn is_bootstrapped(&self) -> io::Result<bool> {
        Ok(self.get::<Timestamp>(keys::SETTING_BOOTSTRAPPED)?.is_some())
    }

    /// Value sealed under the master key at bootstrap (see `IamCommand::Bootstrap`).
    pub fn master_key_check(&self) -> io::Result<Option<Vec<u8>>> {
        self.get(keys::SETTING_KEY_CHECK)
    }

    pub fn user(&self, name: &str) -> io::Result<Option<UserRecord>> {
        self.get(&crate::iam::user_key(name))
    }

    pub fn users(&self) -> io::Result<Vec<UserRecord>> {
        self.scan(
            keys::IAM_USER,
            &keys::prefix_end(keys::IAM_USER),
            usize::MAX,
        )
    }

    pub fn group(&self, name: &str) -> io::Result<Option<GroupRecord>> {
        self.get(&crate::iam::group_key(name))
    }

    pub fn groups(&self) -> io::Result<Vec<GroupRecord>> {
        self.scan(
            keys::IAM_GROUP,
            &keys::prefix_end(keys::IAM_GROUP),
            usize::MAX,
        )
    }

    pub fn policy(&self, name: &str) -> io::Result<Option<PolicyRecord>> {
        self.get(&crate::iam::policy_key(name))
    }

    pub fn policies(&self) -> io::Result<Vec<PolicyRecord>> {
        self.scan(
            keys::IAM_POLICY,
            &keys::prefix_end(keys::IAM_POLICY),
            usize::MAX,
        )
    }

    pub fn identity_provider(&self, id: &str) -> io::Result<Option<IdentityProviderRecord>> {
        self.get(&crate::iam::provider_key(id))
    }

    pub fn identity_providers(&self) -> io::Result<Vec<IdentityProviderRecord>> {
        self.scan(
            keys::IAM_PROVIDER,
            &keys::prefix_end(keys::IAM_PROVIDER),
            usize::MAX,
        )
    }

    pub fn external_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> io::Result<Option<ExternalIdentityRecord>> {
        self.get(&crate::iam::external_key(issuer, subject))
    }

    /// The external identity a user signs in with, if any.
    pub fn external_identity_of(&self, user: &str) -> io::Result<Option<ExternalIdentityRecord>> {
        match self.get::<Vec<u8>>(&crate::iam::external_user_key(user))? {
            Some(k) => self.get(&k),
            None => Ok(None),
        }
    }

    pub fn external_identities(&self) -> io::Result<Vec<ExternalIdentityRecord>> {
        self.scan(
            keys::IAM_EXTERNAL,
            &keys::prefix_end(keys::IAM_EXTERNAL),
            usize::MAX,
        )
    }

    pub fn access_key(&self, id: &str) -> io::Result<Option<AccessKeyRecord>> {
        self.get(&crate::iam::access_key_key(id))
    }

    pub fn access_keys_of(&self, user: &str) -> io::Result<Vec<AccessKeyRecord>> {
        let prefix = keys::join2(keys::IAM_KEY_OWNER, user.as_bytes(), b"");
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for item in kv
            .range(prefix.as_slice()..keys::prefix_end(&prefix).as_slice())
            .map_err(store_err)?
        {
            let (k, _) = item.map_err(store_err)?;
            let id = String::from_utf8_lossy(&k.value()[prefix.len()..]).into_owned();
            if let Some(rec) = self.access_key(&id)? {
                out.push(rec);
            }
        }
        Ok(out)
    }

    pub fn session(&self, digest: &[u8; 32]) -> io::Result<Option<SessionRecord>> {
        self.get(&crate::iam::session_key(digest))
    }

    pub fn sessions_of(&self, user: &str) -> io::Result<Vec<SessionRecord>> {
        let prefix = keys::join2(keys::IAM_SESSION_USER, user.as_bytes(), b"");
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for item in kv
            .range(prefix.as_slice()..keys::prefix_end(&prefix).as_slice())
            .map_err(store_err)?
        {
            let (k, _) = item.map_err(store_err)?;
            let digest: [u8; 32] = k.value()[prefix.len()..]
                .try_into()
                .map_err(|_| invalid("malformed session index key"))?;
            if let Some(s) = self.session(&digest)? {
                out.push(s);
            }
        }
        Ok(out)
    }

    /// Raw dump of the replicated keyspace, for tests and diagnostics.
    pub fn dump(&self) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let Some(kv) = &self.kv else {
            return Ok(Vec::new());
        };
        kv.iter()
            .map_err(store_err)?
            .filter(|r| {
                !r.as_ref()
                    .is_ok_and(|(k, _)| k.value().starts_with(keys::NODE_LOCAL))
            })
            .map(|r| {
                let (k, v) = r.map_err(store_err)?;
                let whole = match &self.payloads {
                    Some(p) => p.portable(v.value())?,
                    None => None,
                };
                Ok((k.value().to_vec(), whole.unwrap_or(v.value().to_vec())))
            })
            .collect()
    }
}
