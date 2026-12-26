//! Metadata entities: buckets, object versions, manifests, chunks.
//!
//! The *manifest* is the authoritative description of where an object
//! version's bytes live. An object version becomes visible only when its
//! `ObjectVersion` record (which embeds the manifest) is committed to the
//! metadata store; chunks referenced by a manifest must be durable *before*
//! that commit (see consistency-and-durability.md, "publication protocol").

use std::collections::{BTreeMap, HashSet};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::ValidationError;
use crate::checksum::Checksum;
use crate::id::{ChunkId, ObjectId, UploadId, VersionId};
use crate::name::{BucketName, ObjectKey};
use crate::policy::{DurabilityPolicy, Redundancy};
use crate::time::Timestamp;
use crate::topology::PlacementTarget;

/// Current manifest encoding version. Readers must reject versions they do
/// not understand rather than guess.
pub const MANIFEST_FORMAT_VERSION: u16 = 1;
/// S3 multipart part-number range.
pub const MAX_PART_NUMBER: u32 = 10_000;

/// Name in [`ObjectData::headers`] under which an encrypted object keeps its
/// key, itself encrypted. Never shown to clients.
pub const SEALED_KEY: &str = "x-noglobe-sealed-key";
/// Header of objects whose key is sealed with a key only the client has
/// (SSE-C): the MD5 of that key, as the client names it.
pub const CUSTOMER_KEY: &str = "x-noglobe-customer-key";
/// When the object ends by itself: seconds since 1970, in decimal, among
/// [`ObjectData::headers`]. From then on nobody can read it, and the server
/// deletes it.
pub const EXPIRES_AT: &str = "x-noglobe-expires-at";
/// Encrypted payloads consist of frames of this many bytes (on-disk format).
pub const FRAME: u64 = 64 * 1024;
/// Bytes that follow each frame.
pub const TAG: u64 = 16;

/// Stored length of an encrypted payload of `len` bytes.
#[must_use]
pub fn sealed_len(len: u64) -> u64 {
    len + TAG * len.div_ceil(FRAME)
}

/// Length of the payload of which encryption made `stored` bytes.
#[must_use]
pub fn plain_len(stored: u64) -> u64 {
    stored.saturating_sub(TAG * stored.div_ceil(FRAME + TAG))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VersioningState {
    /// Never enabled: a single "null" version per key.
    Unversioned,
    Enabled,
    Suspended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketRecord {
    pub name: BucketName,
    pub created_at: Timestamp,
    pub versioning: VersioningState,
    pub default_policy: DurabilityPolicy,
    /// Monotonic generation; bumped when a bucket is deleted and recreated so
    /// stale references to the old incarnation can be detected.
    pub generation: u64,
}

/// One version of one key. Either a data version or a delete marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectVersion {
    pub bucket: BucketName,
    pub key: ObjectKey,
    /// `None` is the S3 "null" version (unversioned / suspended buckets).
    pub version_id: Option<VersionId>,
    pub created_at: Timestamp,
    pub body: VersionBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VersionBody {
    DeleteMarker,
    Data(Box<ObjectData>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectData {
    /// S3 ETag exactly as returned to clients, including quotes.
    pub etag: String,
    pub content_type: Option<String>,
    /// `x-amz-meta-*` headers, lower-cased names without the prefix.
    pub user_metadata: BTreeMap<String, String>,
    /// Standard headers stored with the object and returned on reads
    /// (`cache-control`, `content-disposition`, …), lower-cased names.
    pub headers: BTreeMap<String, String>,
    /// Client-supplied checksums that were verified at upload time.
    pub checksums: Vec<Checksum>,
    pub manifest: ObjectManifest,
}

impl ObjectData {
    /// Is the payload encrypted? The sizes in the manifest are then those of
    /// what is stored.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        self.headers.contains_key(SEALED_KEY)
    }

    /// Can only the client's own key open it?
    #[must_use]
    pub fn needs_customer_key(&self) -> bool {
        self.headers.contains_key(CUSTOMER_KEY)
    }

    /// When the object ends by itself.
    #[must_use]
    pub fn expires_at(&self) -> Option<Timestamp> {
        let seconds: i64 = self.headers.get(EXPIRES_AT)?.parse().ok()?;
        Some(Timestamp(seconds.saturating_mul(1_000_000_000)))
    }

    #[must_use]
    pub fn has_expired(&self, now: Timestamp) -> bool {
        self.expires_at().is_some_and(|t| t <= now)
    }

    /// Bytes of the object as clients see it.
    #[must_use]
    pub fn size(&self) -> u64 {
        if self.is_encrypted() {
            self.manifest.parts.iter().map(|p| plain_len(p.size)).sum()
        } else {
            self.manifest.size
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectManifest {
    pub format_version: u16,
    pub object_id: ObjectId,
    pub size: u64,
    pub policy: DurabilityPolicy,
    /// Single-PUT objects have exactly one part, numbered 1. Zero-length
    /// objects have no parts.
    pub parts: Vec<PartManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartManifest {
    pub part_number: u32,
    pub size: u64,
    /// MD5 of the part as uploaded (multipart ETag input).
    pub md5: Checksum,
    pub chunks: Vec<ChunkRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub chunk_id: ChunkId,
    /// Byte offset of this chunk within its part.
    pub offset: u64,
    pub len: u64,
    /// BLAKE3 of the chunk's plaintext logical bytes; for an erasure-coded chunk
    /// of the digests of its shards.
    pub digest: Checksum,
    pub layout: ChunkLayout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChunkLayout {
    /// Replicas confirmed durable at publication time.
    Replicated { replicas: Vec<PlacementTarget> },
    /// `shards[i]` holds shard `i` (data shards first). `None` marks a shard
    /// that was not durably written at publication time and must be repaired.
    ErasureCoded {
        shard_len: u64,
        shards: Vec<Option<Shard>>,
    },
    /// The bytes live in the metadata store, replicated with it, and not in
    /// a chunk file. The version record itself holds an empty value; reads
    /// of a single object fill in the payload, listings do not.
    Inline { payload: Bytes },
}

/// One stored shard of an erasure-coded chunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shard {
    pub target: PlacementTarget,
    /// BLAKE3 of the shard's bytes, padding included.
    pub digest: Checksum,
}

/// Length of each shard of `len` bytes cut into `data` pieces: rounded up, and
/// even because the code works on 16-bit words.
#[must_use]
pub fn shard_len(len: u64, data: u8) -> u64 {
    len.div_ceil(u64::from(data).max(1)).next_multiple_of(2)
}

/// Largest payload that may be stored inline.
pub const MAX_INLINE: u64 = 64 * 1024;

impl ObjectManifest {
    /// Check every structural invariant. Called before a manifest is
    /// committed and after it is decoded.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let bad = |m: String| Err(ValidationError::Manifest(m));
        if self.format_version != MANIFEST_FORMAT_VERSION {
            return bad(format!(
                "unsupported manifest format {}",
                self.format_version
            ));
        }
        self.policy.validate()?;
        if self.size == 0 && !self.parts.is_empty() {
            return bad("zero-length object must have no parts".into());
        }
        if self.size > 0 && self.parts.is_empty() {
            return bad("non-empty object must have parts".into());
        }

        let mut seen_chunks = HashSet::new();
        let mut prev_part = 0u32;
        let mut total: u64 = 0;
        for part in &self.parts {
            if part.part_number <= prev_part || part.part_number > MAX_PART_NUMBER {
                return bad(format!(
                    "part numbers must increase within 1..={MAX_PART_NUMBER}"
                ));
            }
            prev_part = part.part_number;
            if part.size == 0 && self.parts.len() > 1 {
                return bad(format!("part {} is empty", part.part_number));
            }
            let mut offset = 0u64;
            for chunk in &part.chunks {
                if chunk.len == 0 {
                    return bad(format!("chunk {:?} has zero length", chunk.chunk_id));
                }
                if chunk.offset != offset {
                    return bad(format!(
                        "part {} chunk {:?} at offset {} expected {}",
                        part.part_number, chunk.chunk_id, chunk.offset, offset
                    ));
                }
                if !seen_chunks.insert(chunk.chunk_id) {
                    return bad(format!("chunk {:?} referenced twice", chunk.chunk_id));
                }
                offset = offset
                    .checked_add(chunk.len)
                    .ok_or_else(|| ValidationError::Manifest("chunk length overflow".into()))?;
                self.validate_layout(chunk)?;
            }
            if offset != part.size {
                return bad(format!(
                    "part {} chunks cover {} bytes, part size {}",
                    part.part_number, offset, part.size
                ));
            }
            total = total
                .checked_add(part.size)
                .ok_or_else(|| ValidationError::Manifest("object size overflow".into()))?;
        }
        if total != self.size {
            return bad(format!(
                "parts cover {total} bytes, object size {}",
                self.size
            ));
        }
        Ok(())
    }

    fn validate_layout(&self, chunk: &ChunkRef) -> Result<(), ValidationError> {
        let bad = |m: String| Err(ValidationError::Manifest(m));
        let quorum = usize::from(self.policy.write_quorum());
        let mut disks = HashSet::new();
        match (&chunk.layout, self.policy.redundancy) {
            (ChunkLayout::Replicated { replicas }, Redundancy::Replicated { copies, .. }) => {
                if replicas.len() < quorum || replicas.len() > usize::from(copies) {
                    return bad(format!(
                        "chunk {:?} has {} replicas, policy needs {quorum}..={copies}",
                        chunk.chunk_id,
                        replicas.len()
                    ));
                }
                for r in replicas {
                    if !disks.insert(r.disk_id) {
                        return bad(format!(
                            "chunk {:?} has two replicas on one disk",
                            chunk.chunk_id
                        ));
                    }
                }
            }
            (
                ChunkLayout::ErasureCoded {
                    shard_len: len,
                    shards,
                },
                Redundancy::ErasureCoded { data, parity, .. },
            ) => {
                if shards.len() != usize::from(data) + usize::from(parity) {
                    return bad(format!("chunk {:?} has wrong shard count", chunk.chunk_id));
                }
                let expected = shard_len(chunk.len, data);
                if *len != expected {
                    return bad(format!(
                        "chunk {:?} shard_len {len}, expected {expected}",
                        chunk.chunk_id
                    ));
                }
                let present: Vec<_> = shards.iter().flatten().collect();
                if present.len() < quorum {
                    return bad(format!(
                        "chunk {:?} has fewer shards than quorum",
                        chunk.chunk_id
                    ));
                }
                for s in present {
                    if !disks.insert(s.target.disk_id) {
                        return bad(format!(
                            "chunk {:?} has two shards on one disk",
                            chunk.chunk_id
                        ));
                    }
                }
            }
            (ChunkLayout::Inline { payload }, _) => {
                if chunk.len > MAX_INLINE
                    || !(payload.is_empty() || payload.len() as u64 == chunk.len)
                {
                    return bad(format!(
                        "inline chunk {:?} has a bad length",
                        chunk.chunk_id
                    ));
                }
            }
            _ => {
                return bad(format!(
                    "chunk {:?} layout does not match policy",
                    chunk.chunk_id
                ));
            }
        }
        Ok(())
    }
}

/// State of an in-progress multipart upload. Parts are durable but invisible
/// until `CompleteMultipartUpload` atomically publishes an `ObjectVersion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultipartUpload {
    pub upload_id: UploadId,
    pub bucket: BucketName,
    pub key: ObjectKey,
    pub initiated_at: Timestamp,
    pub policy: DurabilityPolicy,
    pub content_type: Option<String>,
    pub user_metadata: BTreeMap<String, String>,
    /// As in [`ObjectData::headers`].
    pub headers: BTreeMap<String, String>,
}

impl MultipartUpload {
    /// The completed object's id. Derived from the upload id, so a repeated
    /// completion is recognised as the same publication.
    #[must_use]
    pub fn object_id(upload_id: UploadId) -> ObjectId {
        ObjectId::from_bytes(*upload_id.as_bytes())
    }
}

/// The latest successful upload of one part number, stored in its own record
/// so uploading a part never rewrites the others. Superseded part data is
/// queued for garbage collection, never deleted inline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedPart {
    pub manifest: PartManifest,
    /// Checksum supplied by the client and verified at upload time.
    pub checksum: Option<Checksum>,
    pub uploaded_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checksum::ChecksumAlgorithm;
    use crate::id::{DiskId, NodeId};
    use crate::topology::FailureDomainLevel;
    use proptest::prelude::*;

    fn target() -> PlacementTarget {
        PlacementTarget {
            node_id: NodeId::generate(),
            disk_id: DiskId::generate(),
        }
    }

    fn digest() -> Checksum {
        Checksum::new(ChecksumAlgorithm::Blake3, vec![0; 32]).unwrap()
    }

    fn md5() -> Checksum {
        Checksum::new(ChecksumAlgorithm::Md5, vec![0; 16]).unwrap()
    }

    fn rep_chunk(offset: u64, len: u64, n: usize) -> ChunkRef {
        ChunkRef {
            chunk_id: ChunkId::generate(),
            offset,
            len,
            digest: digest(),
            layout: ChunkLayout::Replicated {
                replicas: (0..n).map(|_| target()).collect(),
            },
        }
    }

    fn manifest(policy: DurabilityPolicy, chunk_lens: &[u64], replicas: usize) -> ObjectManifest {
        let mut off = 0;
        let chunks = chunk_lens
            .iter()
            .map(|&l| {
                let c = rep_chunk(off, l, replicas);
                off += l;
                c
            })
            .collect();
        ObjectManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            object_id: ObjectId::generate(),
            size: off,
            policy,
            parts: if off == 0 {
                vec![]
            } else {
                vec![PartManifest {
                    part_number: 1,
                    size: off,
                    md5: md5(),
                    chunks,
                }]
            },
        }
    }

    fn rep3() -> DurabilityPolicy {
        DurabilityPolicy {
            redundancy: Redundancy::Replicated {
                copies: 3,
                write_quorum: 2,
            },
            spread: FailureDomainLevel::Host,
        }
    }

    #[test]
    fn valid_single_copy() {
        manifest(DurabilityPolicy::SINGLE_COPY, &[100, 50], 1)
            .validate()
            .unwrap();
    }

    #[test]
    fn zero_length_object() {
        manifest(DurabilityPolicy::SINGLE_COPY, &[], 1)
            .validate()
            .unwrap();
    }

    #[test]
    fn degraded_but_quorate_replication_is_valid() {
        manifest(rep3(), &[10], 2).validate().unwrap();
        assert!(manifest(rep3(), &[10], 1).validate().is_err());
        assert!(manifest(rep3(), &[10], 4).validate().is_err());
    }

    #[test]
    fn size_mismatch_rejected() {
        let mut m = manifest(DurabilityPolicy::SINGLE_COPY, &[100], 1);
        m.size = 101;
        assert!(m.validate().is_err());
    }

    #[test]
    fn gap_rejected() {
        let mut m = manifest(DurabilityPolicy::SINGLE_COPY, &[100, 100], 1);
        m.parts[0].chunks[1].offset = 101;
        assert!(m.validate().is_err());
    }

    #[test]
    fn duplicate_disk_rejected() {
        let mut m = manifest(rep3(), &[10], 2);
        if let ChunkLayout::Replicated { replicas } = &mut m.parts[0].chunks[0].layout {
            replicas[1].disk_id = replicas[0].disk_id;
        }
        assert!(m.validate().is_err());
    }

    #[test]
    fn layout_policy_mismatch_rejected() {
        let mut m = manifest(DurabilityPolicy::SINGLE_COPY, &[10], 1);
        m.policy = DurabilityPolicy {
            redundancy: Redundancy::ErasureCoded {
                data: 2,
                parity: 1,
                write_quorum: 3,
            },
            spread: FailureDomainLevel::Disk,
        };
        assert!(m.validate().is_err());
    }

    #[test]
    fn erasure_layout() {
        let policy = DurabilityPolicy {
            redundancy: Redundancy::ErasureCoded {
                data: 4,
                parity: 2,
                write_quorum: 5,
            },
            spread: FailureDomainLevel::Disk,
        };
        let shard = || Shard {
            target: target(),
            digest: digest(),
        };
        let mut shards: Vec<_> = (0..6).map(|_| Some(shard())).collect();
        shards[5] = None;
        let chunk = ChunkRef {
            chunk_id: ChunkId::generate(),
            offset: 0,
            len: 10,
            digest: digest(),
            layout: ChunkLayout::ErasureCoded {
                shard_len: 4,
                shards,
            },
        };
        let mut m = ObjectManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            object_id: ObjectId::generate(),
            size: 10,
            policy,
            parts: vec![PartManifest {
                part_number: 1,
                size: 10,
                md5: md5(),
                chunks: vec![chunk],
            }],
        };
        m.validate().unwrap();
        if let ChunkLayout::ErasureCoded { shards, .. } = &mut m.parts[0].chunks[0].layout {
            shards[4] = None; // below quorum
        }
        assert!(m.validate().is_err());
    }

    proptest! {
        #[test]
        fn contiguous_manifests_validate(lens in proptest::collection::vec(1u64..1_000_000, 0..20)) {
            let m = manifest(DurabilityPolicy::SINGLE_COPY, &lens, 1);
            prop_assert!(m.validate().is_ok());
            let json = serde_json::to_string(&m).unwrap();
            let back: ObjectManifest = serde_json::from_str(&json).unwrap();
            prop_assert_eq!(m, back);
        }
    }
}
