//! Metadata key layout (data-model.md §6).
//!
//! * Control keyspace `c/…`.
//! * Object keyspace: every record of one object shares the prefix
//!   `o/{bucket}\0{key}\0`, followed by a record-type byte. Range split points
//!   never fall inside an object prefix (ADR-014).
//! * Range-local system keys `\x01r/{range_id:be64}/{kind}/…`.

use noglobe_core::id::{ChunkId, DiskId, IntentId, UploadId, VersionId};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;

use crate::command::Setting;

/// P1 runs a single range (ADR-014).
pub const RANGE_ID: u64 = 1;

pub const BUCKET_PREFIX: &[u8] = b"c/bucket/";
/// Disks an operator declared permanently lost.
pub const LOST_DISK: &[u8] = b"c/lost-disk/";
pub const BUCKET_POLICY: &[u8] = b"c/bucket-policy/";
pub const OBJECT_LOCK: &[u8] = b"c/object-lock/";
pub const LIFECYCLE: &[u8] = b"c/lifecycle/";
pub const ENCRYPTION: &[u8] = b"c/encryption/";
/// `c/bucket-setting/{setting}/{bucket}` → JSON, whose form can grow.
pub const BUCKET_SETTING: &[u8] = b"c/bucket-setting/";
/// `c/share/{bucket}\0{id}` → JSON.
pub const SHARE: &[u8] = b"c/share/";
/// `c/server-setting/{name}` → JSON.
pub const SERVER_SETTING: &[u8] = b"c/server-setting/";
pub const ROUTES: &[u8] = b"c/routes/";
pub const IAM_USER: &[u8] = b"c/iam/user/";
pub const IAM_GROUP: &[u8] = b"c/iam/group/";
pub const IAM_POLICY: &[u8] = b"c/iam/policy/";
pub const IAM_KEY: &[u8] = b"c/iam/key/";
/// `c/iam/key-owner/{user}\0{access_key_id}` → empty.
pub const IAM_KEY_OWNER: &[u8] = b"c/iam/key-owner/";
pub const IAM_SESSION: &[u8] = b"c/iam/session/";
/// `c/iam/session-user/{user}\0{digest}` → empty.
pub const IAM_SESSION_USER: &[u8] = b"c/iam/session-user/";
/// `c/iam/session-exp/{expires_at BE}{digest}` → empty.
pub const IAM_SESSION_EXP: &[u8] = b"c/iam/session-exp/";
pub const IAM_PROVIDER: &[u8] = b"c/iam/provider/";
/// `c/iam/ext/{blake3(issuer, subject)}` → `ExternalIdentityRecord`.
pub const IAM_EXTERNAL: &[u8] = b"c/iam/ext/";
/// `c/iam/ext-user/{user}` → key digest in [`IAM_EXTERNAL`] (at most one per user).
pub const IAM_EXTERNAL_USER: &[u8] = b"c/iam/ext-user/";
pub const SETTING_BOOTSTRAPPED: &[u8] = b"c/setting/bootstrapped";
pub const SETTING_KEY_CHECK: &[u8] = b"c/setting/master-key-check";

/// `prefix ‖ part`.
#[must_use]
pub fn join(prefix: &[u8], part: &[u8]) -> Vec<u8> {
    [prefix, part].concat()
}

/// `prefix ‖ a ‖ 0x00 ‖ b` (names never contain NUL).
#[must_use]
pub fn join2(prefix: &[u8], a: &[u8], b: &[u8]) -> Vec<u8> {
    [prefix, a, b"\0", b].concat()
}
pub const OBJECT_SPACE: &[u8] = b"o/";
pub const RANGE_LOCAL: &[u8] = b"\x01r/";

/// Records about this node's files, which are not part of the replicated state.
pub const NODE_LOCAL: &[u8] = b"\xff";

/// `\xffp/{segment BE}` → bytes of a log segment that are referenced.
#[must_use]
pub fn live(segment: u64) -> Vec<u8> {
    [NODE_LOCAL, b"p/", &segment.to_be_bytes()].concat()
}

/// Payload of an inline chunk (`… D {chunk id}`).
pub const T_DATA: u8 = b'D';
pub const T_INTENT: u8 = b'I';
pub const T_LATEST: u8 = b'L';
pub const T_UPLOAD: u8 = b'U';
pub const T_VERSION: u8 = b'V';
/// `… W {version id}` → `inv_seq`; only in buckets with versioning.
pub const T_INDEX: u8 = b'W';
/// `… X {inv_seq}` → [`Lock`](noglobe_core::bucket::Lock) of a version.
pub const T_LOCK: u8 = b'X';

#[must_use]
pub fn bucket(name: &BucketName) -> Vec<u8> {
    [BUCKET_PREFIX, name.as_str().as_bytes()].concat()
}

/// `o/{bucket}\0` — all objects of a bucket.
#[must_use]
pub fn bucket_objects(b: &BucketName) -> Vec<u8> {
    [OBJECT_SPACE, b.as_str().as_bytes(), b"\0"].concat()
}

/// `o/{bucket}\0{key}\0` — the object prefix.
#[must_use]
pub fn object_prefix(b: &BucketName, k: &ObjectKey) -> Vec<u8> {
    [bucket_objects(b).as_slice(), k.as_str().as_bytes(), b"\0"].concat()
}

#[must_use]
pub fn latest(b: &BucketName, k: &ObjectKey) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_LATEST);
    v
}

/// Versions sort newest first: `inv_seq = u64::MAX - log_index`.
#[must_use]
pub fn version(b: &BucketName, k: &ObjectKey, inv_seq: u64) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_VERSION);
    v.extend_from_slice(&inv_seq.to_be_bytes());
    v
}

/// All versions of an object.
#[must_use]
pub fn versions(b: &BucketName, k: &ObjectKey) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_VERSION);
    v
}

/// Finds a version by its id; the null version has the id zero.
#[must_use]
pub fn version_index(b: &BucketName, k: &ObjectKey, id: Option<VersionId>) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_INDEX);
    v.extend_from_slice(&id.map_or([0; 16], |id| *id.as_bytes()));
    v
}

#[must_use]
pub fn lock(b: &BucketName, k: &ObjectKey, inv_seq: u64) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_LOCK);
    v.extend_from_slice(&inv_seq.to_be_bytes());
    v
}

#[must_use]
pub fn intent(b: &BucketName, k: &ObjectKey, id: IntentId) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_INTENT);
    v.extend_from_slice(id.as_bytes());
    v
}

#[must_use]
pub fn upload(b: &BucketName, k: &ObjectKey, id: UploadId) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_UPLOAD);
    v.extend_from_slice(id.as_bytes());
    v
}

#[must_use]
pub fn inline_data(b: &BucketName, k: &ObjectKey, id: ChunkId) -> Vec<u8> {
    let mut v = object_prefix(b, k);
    v.push(T_DATA);
    v.extend_from_slice(id.as_bytes());
    v
}

/// Part records follow their upload record.
#[must_use]
pub fn upload_part(b: &BucketName, k: &ObjectKey, id: UploadId, part: u32) -> Vec<u8> {
    let mut v = upload(b, k, id);
    v.extend_from_slice(&part.to_be_bytes());
    v
}

/// `upload/{bucket}\0` — index of open uploads, in (key, upload id) order.
#[must_use]
pub fn upload_index_prefix(b: &BucketName) -> Vec<u8> {
    [
        range_local(b"upload").as_slice(),
        b.as_str().as_bytes(),
        b"\0",
    ]
    .concat()
}

#[must_use]
pub fn upload_index(b: &BucketName, k: &ObjectKey, id: UploadId) -> Vec<u8> {
    [
        upload_index_prefix(b).as_slice(),
        k.as_str().as_bytes(),
        b"\0",
        id.as_bytes(),
    ]
    .concat()
}

#[must_use]
pub fn bucket_policy(b: &BucketName) -> Vec<u8> {
    join(BUCKET_POLICY, b.as_str().as_bytes())
}

#[must_use]
pub fn object_lock(b: &BucketName) -> Vec<u8> {
    join(OBJECT_LOCK, b.as_str().as_bytes())
}

#[must_use]
pub fn lifecycle(b: &BucketName) -> Vec<u8> {
    join(LIFECYCLE, b.as_str().as_bytes())
}

#[must_use]
pub fn encryption(b: &BucketName) -> Vec<u8> {
    join(ENCRYPTION, b.as_str().as_bytes())
}

#[must_use]
pub fn bucket_setting(b: &BucketName, s: Setting) -> Vec<u8> {
    [
        BUCKET_SETTING,
        s.name().as_bytes(),
        b"/",
        b.as_str().as_bytes(),
    ]
    .concat()
}

/// Which events of a bucket are queued.
#[must_use]
pub fn routes(b: &BucketName) -> Vec<u8> {
    join(ROUTES, b.as_str().as_bytes())
}

/// `queue/{id}{log index BE}{number BE}` → [`Event`](crate::events::Event).
#[must_use]
pub fn queue(id: &[u8; 16]) -> Vec<u8> {
    [range_local(b"queue").as_slice(), id].concat()
}

#[must_use]
pub fn queued(id: &[u8; 16], (log_index, n): (u64, u32)) -> Vec<u8> {
    [
        queue(id).as_slice(),
        &log_index.to_be_bytes(),
        &n.to_be_bytes(),
    ]
    .concat()
}

#[must_use]
pub fn queue_states() -> Vec<u8> {
    range_local(b"queue-state")
}

#[must_use]
pub fn queue_state(id: &[u8; 16]) -> Vec<u8> {
    [queue_states().as_slice(), id].concat()
}

/// Object count and bytes of one bucket in this range.
#[must_use]
pub fn usage(b: &BucketName) -> Vec<u8> {
    [range_local(b"usage").as_slice(), b.as_str().as_bytes()].concat()
}

/// Order-preserving encoding of a signed timestamp.
#[must_use]
pub fn ts_be(t: Timestamp) -> [u8; 8] {
    ((t.0 as u64) ^ (1 << 63)).to_be_bytes()
}

fn range_local(kind: &[u8]) -> Vec<u8> {
    [RANGE_LOCAL, &RANGE_ID.to_be_bytes(), b"/", kind, b"/"].concat()
}

#[must_use]
pub fn intent_expiry_prefix() -> Vec<u8> {
    range_local(b"intent-exp")
}

#[must_use]
pub fn intent_expiry(expires_at: Timestamp, id: IntentId) -> Vec<u8> {
    [
        intent_expiry_prefix().as_slice(),
        &ts_be(expires_at),
        id.as_bytes(),
    ]
    .concat()
}

/// `object-exp/{expires_at BE}{bucket}\0{key}\0{inv_seq}` →
/// [`ObjectExpiry`](crate::versions::ObjectExpiry): versions that end by
/// themselves, soonest first.
#[must_use]
pub fn object_expiry_prefix() -> Vec<u8> {
    range_local(b"object-exp")
}

#[must_use]
pub fn object_expiry(at: Timestamp, b: &BucketName, k: &ObjectKey, inv_seq: u64) -> Vec<u8> {
    [
        object_expiry_prefix().as_slice(),
        &ts_be(at),
        b.as_str().as_bytes(),
        b"\0",
        k.as_str().as_bytes(),
        b"\0",
        &inv_seq.to_be_bytes(),
    ]
    .concat()
}

/// Chunks with fewer replicas than their policy asks for.
#[must_use]
pub fn repair_prefix() -> Vec<u8> {
    range_local(b"repair")
}

#[must_use]
pub fn repair(id: ChunkId) -> Vec<u8> {
    [repair_prefix().as_slice(), id.as_bytes()].concat()
}

#[must_use]
pub fn lost_disk(id: DiskId) -> Vec<u8> {
    [LOST_DISK, id.as_bytes()].concat()
}

#[must_use]
pub fn gc_prefix() -> Vec<u8> {
    range_local(b"gc")
}

#[must_use]
pub fn gc(due: Timestamp, chunk: ChunkId) -> Vec<u8> {
    [gc_prefix().as_slice(), &ts_be(due), chunk.as_bytes()].concat()
}

#[must_use]
pub fn aborted_prefix() -> Vec<u8> {
    range_local(b"aborted")
}

#[must_use]
pub fn aborted(id: IntentId) -> Vec<u8> {
    [aborted_prefix().as_slice(), id.as_bytes()].concat()
}

/// The disk index of every disk.
#[must_use]
pub fn disk_prefix() -> Vec<u8> {
    range_local(b"disk")
}

#[must_use]
pub fn disk_index_prefix(disk: DiskId) -> Vec<u8> {
    [disk_prefix().as_slice(), disk.as_bytes()].concat()
}

#[must_use]
pub fn disk_index(disk: DiskId, chunk: ChunkId) -> Vec<u8> {
    [disk_index_prefix(disk).as_slice(), chunk.as_bytes()].concat()
}

/// Smallest key strictly greater than every key starting with `prefix`.
#[must_use]
pub fn prefix_end(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < 0xFF {
            end.push(last + 1);
            return end;
        }
    }
    vec![0xFF; prefix.len() + 1]
}

/// Split an object-space key into `(key, record type, rest)` given the
/// bucket's object prefix length.
#[must_use]
pub fn parse_object_key(full: &[u8], bucket_prefix_len: usize) -> Option<(&str, u8, &[u8])> {
    let rest = full.get(bucket_prefix_len..)?;
    let nul = rest.iter().position(|&b| b == 0)?;
    let key = std::str::from_utf8(&rest[..nul]).ok()?;
    let ty = *rest.get(nul + 1)?;
    Some((key, ty, &rest[nul + 2..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> BucketName {
        BucketName::new(s).unwrap()
    }
    fn k(s: &str) -> ObjectKey {
        ObjectKey::new(s).unwrap()
    }

    #[test]
    fn object_records_share_prefix_and_sort_by_key() {
        let bk = b("photos");
        let p = object_prefix(&bk, &k("a/b"));
        for key in [
            latest(&bk, &k("a/b")),
            version(&bk, &k("a/b"), 7),
            intent(&bk, &k("a/b"), IntentId::generate()),
        ] {
            assert!(key.starts_with(&p));
        }
        // "a/b" records sort before "a/b/c" and "a/c" records: NUL terminator.
        assert!(latest(&bk, &k("a/b")) < latest(&bk, &k("a/b/c")));
        assert!(version(&bk, &k("a/b"), u64::MAX) < latest(&bk, &k("a/c")));
        // Different buckets never interleave, even with prefix-related names.
        assert!(prefix_end(&bucket_objects(&b("abc"))) <= bucket_objects(&b("abcd")));
    }

    #[test]
    fn versions_newest_first() {
        let (bk, key) = (b("bkt"), k("x"));
        assert!(version(&bk, &key, u64::MAX - 10) < version(&bk, &key, u64::MAX - 9));
    }

    #[test]
    fn timestamps_order_preserving() {
        assert!(ts_be(Timestamp(-5)) < ts_be(Timestamp(0)));
        assert!(ts_be(Timestamp(0)) < ts_be(Timestamp(7)));
    }

    #[test]
    fn prefix_end_works() {
        assert_eq!(prefix_end(b"ab"), b"ac");
        assert_eq!(prefix_end(b"a\xff"), b"b");
    }

    #[test]
    fn parse_roundtrip() {
        let bk = b("bkt");
        let full = latest(&bk, &k("dir/file.txt"));
        let (key, ty, rest) = parse_object_key(&full, bucket_objects(&bk).len()).unwrap();
        assert_eq!((key, ty, rest), ("dir/file.txt", T_LATEST, &b""[..]));
    }
}
