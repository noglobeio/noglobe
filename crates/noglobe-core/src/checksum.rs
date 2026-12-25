//! Checksum vocabulary.
//!
//! Two distinct uses (see ADR-001 and `storage-format.md`):
//! * **Internal integrity**: CRC32C per on-disk block and per record, plus a
//!   strong digest per chunk for scrub/repair comparisons.
//! * **Client-visible checksums**: S3 `x-amz-checksum-*` and `Content-MD5`.
//!
//! This module defines values only; computation lives with the I/O code.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChecksumAlgorithm {
    Crc32c,
    Crc32,
    Crc64Nvme,
    Sha1,
    Sha256,
    Md5,
    Blake3,
}

impl ChecksumAlgorithm {
    /// Digest length in bytes.
    #[must_use]
    pub const fn digest_len(self) -> usize {
        match self {
            Self::Crc32c | Self::Crc32 => 4,
            Self::Crc64Nvme => 8,
            Self::Md5 => 16,
            Self::Sha1 => 20,
            Self::Sha256 | Self::Blake3 => 32,
        }
    }
}

/// A checksum value tagged with its algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Checksum {
    pub algorithm: ChecksumAlgorithm,
    #[serde(with = "hex_bytes")]
    pub digest: Vec<u8>,
}

impl Checksum {
    /// Construct, rejecting digests of the wrong length.
    pub fn new(
        algorithm: ChecksumAlgorithm,
        digest: Vec<u8>,
    ) -> Result<Self, crate::ValidationError> {
        if digest.len() != algorithm.digest_len() {
            return Err(crate::ValidationError::Manifest(format!(
                "{algorithm:?} digest must be {} bytes, got {}",
                algorithm.digest_len(),
                digest.len()
            )));
        }
        Ok(Self { algorithm, digest })
    }
}

mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
            out.push(char::from_digit(u32::from(b & 0xf), 16).unwrap_or('0'));
        }
        s.serialize_str(&out)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        if s.len() % 2 != 0 {
            return Err(D::Error::custom("odd-length hex string"));
        }
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(D::Error::custom))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_length_rejected() {
        assert!(Checksum::new(ChecksumAlgorithm::Sha256, vec![0; 31]).is_err());
        assert!(Checksum::new(ChecksumAlgorithm::Crc32c, vec![1, 2, 3, 4]).is_ok());
    }

    #[test]
    fn hex_roundtrip() {
        let c = Checksum::new(ChecksumAlgorithm::Md5, (0u8..16).collect()).unwrap();
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains("000102030405060708090a0b0c0d0e0f"));
        let back: Checksum = serde_json::from_str(&json).unwrap();
        assert_eq!(c, back);
    }
}
