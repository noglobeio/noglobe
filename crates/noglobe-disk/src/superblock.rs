//! Disk superblock encoding (container version 1).
//!
//! ```text
//! offset  size  field
//! 0       8     magic  b"NOGLOBSB"
//! 8       4     container version, u32 little-endian (= 1)
//! 12      4     body length N, u32 little-endian (<= MAX_BODY_LEN)
//! 16      N     body: UTF-8 JSON encoding of `Superblock`
//! 16+N    4     CRC32C (Castagnoli) of bytes [0, 16+N), u32 little-endian
//! ```
//!
//! JSON is used for the body because the superblock is tiny, written once,
//! and must be debuggable by operators with standard tools. Unknown JSON
//! fields are rejected so that a newer writer cannot be misread by an older
//! reader; compatible additions require bumping `format_version`.

use noglobe_core::id::{ClusterId, DiskId};
use noglobe_core::time::Timestamp;
use serde::{Deserialize, Serialize};

pub const MAGIC: &[u8; 8] = b"NOGLOBSB";
pub const CONTAINER_VERSION: u32 = 1;
pub const MAX_BODY_LEN: u32 = 64 * 1024;
const HEADER_LEN: usize = 16;
const TRAILER_LEN: usize = 4;

/// Disk layout/format version this build writes. Version 2 added `packs/`.
pub const DISK_FORMAT_VERSION: u32 = 2;
/// Oldest version this build opens; [`crate::Disk::upgrade`] brings it up to date.
pub const OLDEST_FORMAT_VERSION: u32 = 1;
/// Default size of an integrity block inside chunk files (CRC32C per block).
pub const DEFAULT_CHUNK_BLOCK_SIZE: u32 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Superblock {
    /// Disk layout version; governs every other on-disk structure.
    pub format_version: u32,
    pub disk_id: DiskId,
    pub cluster_id: ClusterId,
    pub created_at: Timestamp,
    /// Software version that formatted the disk (informational).
    pub created_by: String,
    pub chunk_block_size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    #[error("file too short ({0} bytes)")]
    Truncated(usize),
    #[error("bad magic")]
    BadMagic,
    #[error("unsupported container version {0}")]
    UnsupportedContainer(u32),
    #[error("body length {0} exceeds limit")]
    BodyTooLarge(u32),
    #[error("length mismatch: header says {expected} bytes, file has {actual}")]
    LengthMismatch { expected: usize, actual: usize },
    #[error("checksum mismatch (stored {stored:#010x}, computed {computed:#010x})")]
    Checksum { stored: u32, computed: u32 },
    #[error("invalid body: {0}")]
    Body(String),
}

impl Superblock {
    #[must_use]
    pub fn new(disk_id: DiskId, cluster_id: ClusterId) -> Self {
        Self {
            format_version: DISK_FORMAT_VERSION,
            disk_id,
            cluster_id,
            created_at: Timestamp::now(),
            created_by: format!("noglobe {}", noglobe_core::VERSION),
            chunk_block_size: DEFAULT_CHUNK_BLOCK_SIZE,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, DecodeError> {
        let body = serde_json::to_vec(self).map_err(|e| DecodeError::Body(e.to_string()))?;
        let body_len = u32::try_from(body.len())
            .ok()
            .filter(|&l| l <= MAX_BODY_LEN)
            .ok_or(DecodeError::BodyTooLarge(u32::MAX))?;
        let mut out = Vec::with_capacity(HEADER_LEN + body.len() + TRAILER_LEN);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&CONTAINER_VERSION.to_le_bytes());
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&body);
        let crc = crc32c::crc32c(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self, DecodeError> {
        if buf.len() < HEADER_LEN + TRAILER_LEN {
            return Err(DecodeError::Truncated(buf.len()));
        }
        if &buf[0..8] != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        let u32_at = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        // Verify the checksum over everything we can before trusting any
        // header field other than the magic.
        let body_len = u32_at(12);
        if body_len > MAX_BODY_LEN {
            return Err(DecodeError::BodyTooLarge(body_len));
        }
        let expected = HEADER_LEN + body_len as usize + TRAILER_LEN;
        if buf.len() != expected {
            return Err(DecodeError::LengthMismatch {
                expected,
                actual: buf.len(),
            });
        }
        let payload_end = HEADER_LEN + body_len as usize;
        let stored = u32_at(payload_end);
        let computed = crc32c::crc32c(&buf[..payload_end]);
        if stored != computed {
            return Err(DecodeError::Checksum { stored, computed });
        }
        let container = u32_at(8);
        if container != CONTAINER_VERSION {
            return Err(DecodeError::UnsupportedContainer(container));
        }
        let sb: Self = serde_json::from_slice(&buf[HEADER_LEN..payload_end])
            .map_err(|e| DecodeError::Body(e.to_string()))?;
        if sb.disk_id.is_nil() || sb.cluster_id.is_nil() {
            return Err(DecodeError::Body("nil identity".into()));
        }
        if sb.chunk_block_size == 0 || !sb.chunk_block_size.is_power_of_two() {
            return Err(DecodeError::Body(
                "chunk_block_size must be a power of two".into(),
            ));
        }
        Ok(sb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample() -> Superblock {
        Superblock::new(DiskId::generate(), ClusterId::generate())
    }

    #[test]
    fn roundtrip() {
        let sb = sample();
        let bytes = sb.encode().unwrap();
        assert_eq!(Superblock::decode(&bytes).unwrap(), sb);
    }

    #[test]
    fn rejects_truncation_and_extension() {
        let bytes = sample().encode().unwrap();
        for n in [0, 5, 19, bytes.len() - 1] {
            assert!(Superblock::decode(&bytes[..n]).is_err(), "len {n}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(Superblock::decode(&longer).is_err());
    }

    #[test]
    fn rejects_unknown_fields_even_with_valid_crc() {
        let body = br#"{"format_version":1,"disk_id":"0b3e6a8e-6f7e-4a52-9d3c-6a3c1b1f1e01","cluster_id":"0b3e6a8e-6f7e-4a52-9d3c-6a3c1b1f1e02","created_at":0,"created_by":"x","chunk_block_size":65536,"future":1}"#;
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&CONTAINER_VERSION.to_le_bytes());
        out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        out.extend_from_slice(body);
        let crc = crc32c::crc32c(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        assert!(matches!(
            Superblock::decode(&out),
            Err(DecodeError::Body(_))
        ));
    }

    proptest! {
        /// Any single-bit flip anywhere must be detected.
        #[test]
        fn detects_every_bit_flip(bit in 0usize..10_000) {
            let mut bytes = sample().encode().unwrap();
            let bit = bit % (bytes.len() * 8);
            bytes[bit / 8] ^= 1 << (bit % 8);
            prop_assert!(Superblock::decode(&bytes).is_err());
        }

        /// Arbitrary input never panics.
        #[test]
        fn decode_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = Superblock::decode(&bytes);
        }
    }
}
