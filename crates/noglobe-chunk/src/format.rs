//! Chunk file format v1: header, block records, footer.
//!
//! ```text
//! Header (HEADER_LEN = 4096 bytes):
//!   0    8   magic b"NOGLOBCK"
//!   8    2   chunk format version, u16 LE (= 1)
//!   10   2   flags, u16 LE (bit0 encrypted, bit1 erasure shard; v1 writes 0)
//!   12   4   block size B, u32 LE (power of two)
//!   16   16  chunk_id
//!   32   16  object_id   (back-reference for orphan analysis)
//!   48   16  intent_id   (back-reference to the WriteIntent)
//!   64   2   shard index, u16 LE (0xFFFF when not an erasure shard)
//!   66   …   reserved, zero
//!   4092 4   CRC32C of bytes [0, 4092), u32 LE
//! Body: for each block i: data_i (B bytes; the last block may be shorter) ‖ crc32c(data_i) u32 LE
//! Footer (FOOTER_LEN = 64 bytes):
//!   0    8   magic b"VCFOOTER"
//!   8    8   block count, u64 LE
//!   16   8   logical length L, u64 LE
//!   24   32  BLAKE3 of the logical bytes
//!   56   4   reserved, zero
//!   60   4   CRC32C of footer bytes [0, 60), u32 LE
//! ```
//!
//! The logical length lives only in the footer, so the header can be written
//! before the length is known (streaming writes).

use noglobe_core::id::{ChunkId, IntentId, ObjectId};

pub const MAGIC: &[u8; 8] = b"NOGLOBCK";
pub const FOOTER_MAGIC: &[u8; 8] = b"VCFOOTER";
pub const CHUNK_FORMAT_VERSION: u16 = 1;
pub const HEADER_LEN: usize = 4096;
pub const FOOTER_LEN: usize = 64;
pub const BLOCK_CRC_LEN: usize = 4;
pub const NO_SHARD: u16 = 0xFFFF;
/// File name extension of committed chunk files.
pub const EXTENSION: &str = "vc";
/// Suffix of in-flight files in `staging/`.
pub const STAGING_SUFFIX: &str = ".vc.tmp";

/// Smallest and largest block sizes accepted by readers.
pub const MIN_BLOCK_SIZE: u32 = 4 * 1024;
pub const MAX_BLOCK_SIZE: u32 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub version: u16,
    pub flags: u16,
    pub block_size: u32,
    pub chunk_id: ChunkId,
    pub object_id: ObjectId,
    pub intent_id: IntentId,
    pub shard_index: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footer {
    pub block_count: u64,
    pub logical_len: u64,
    pub blake3: [u8; 32],
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}
fn id_bytes_at(b: &[u8], o: usize) -> [u8; 16] {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[o..o + 16]);
    a
}

/// Validate a block size for both writers and readers.
pub fn validate_block_size(b: u32) -> Result<(), String> {
    if !(MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&b) || !b.is_power_of_two() {
        return Err(format!(
            "block size {b} must be a power of two in {MIN_BLOCK_SIZE}..={MAX_BLOCK_SIZE}"
        ));
    }
    Ok(())
}

impl Header {
    #[must_use]
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[0..8].copy_from_slice(MAGIC);
        h[8..10].copy_from_slice(&self.version.to_le_bytes());
        h[10..12].copy_from_slice(&self.flags.to_le_bytes());
        h[12..16].copy_from_slice(&self.block_size.to_le_bytes());
        h[16..32].copy_from_slice(self.chunk_id.as_bytes());
        h[32..48].copy_from_slice(self.object_id.as_bytes());
        h[48..64].copy_from_slice(self.intent_id.as_bytes());
        h[64..66].copy_from_slice(&self.shard_index.to_le_bytes());
        let crc = crc32c::crc32c(&h[..HEADER_LEN - 4]);
        h[HEADER_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
        h
    }

    pub fn decode(h: &[u8]) -> Result<Self, String> {
        if h.len() != HEADER_LEN {
            return Err(format!(
                "header is {} bytes, expected {HEADER_LEN}",
                h.len()
            ));
        }
        let stored = u32_at(h, HEADER_LEN - 4);
        let computed = crc32c::crc32c(&h[..HEADER_LEN - 4]);
        if stored != computed {
            return Err(format!(
                "header checksum mismatch ({stored:#010x} != {computed:#010x})"
            ));
        }
        if &h[0..8] != MAGIC {
            return Err("bad header magic".into());
        }
        let version = u16_at(h, 8);
        if version != CHUNK_FORMAT_VERSION {
            return Err(format!("unsupported chunk format version {version}"));
        }
        let flags = u16_at(h, 10);
        if flags != 0 {
            return Err(format!("unsupported flags {flags:#06x} for format v1"));
        }
        let block_size = u32_at(h, 12);
        validate_block_size(block_size)?;
        if h[66..HEADER_LEN - 4].iter().any(|&b| b != 0) {
            return Err("reserved header bytes are not zero".into());
        }
        Ok(Self {
            version,
            flags,
            block_size,
            chunk_id: ChunkId::from_bytes(id_bytes_at(h, 16)),
            object_id: ObjectId::from_bytes(id_bytes_at(h, 32)),
            intent_id: IntentId::from_bytes(id_bytes_at(h, 48)),
            shard_index: u16_at(h, 64),
        })
    }
}

impl Footer {
    #[must_use]
    pub fn encode(&self) -> [u8; FOOTER_LEN] {
        let mut f = [0u8; FOOTER_LEN];
        f[0..8].copy_from_slice(FOOTER_MAGIC);
        f[8..16].copy_from_slice(&self.block_count.to_le_bytes());
        f[16..24].copy_from_slice(&self.logical_len.to_le_bytes());
        f[24..56].copy_from_slice(&self.blake3);
        let crc = crc32c::crc32c(&f[..FOOTER_LEN - 4]);
        f[FOOTER_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
        f
    }

    pub fn decode(f: &[u8]) -> Result<Self, String> {
        if f.len() != FOOTER_LEN {
            return Err(format!(
                "footer is {} bytes, expected {FOOTER_LEN}",
                f.len()
            ));
        }
        let stored = u32_at(f, FOOTER_LEN - 4);
        let computed = crc32c::crc32c(&f[..FOOTER_LEN - 4]);
        if stored != computed {
            return Err(format!(
                "footer checksum mismatch ({stored:#010x} != {computed:#010x})"
            ));
        }
        if &f[0..8] != FOOTER_MAGIC {
            return Err("bad footer magic".into());
        }
        if f[56..60].iter().any(|&b| b != 0) {
            return Err("reserved footer bytes are not zero".into());
        }
        let mut blake3 = [0u8; 32];
        blake3.copy_from_slice(&f[24..56]);
        Ok(Self {
            block_count: u64_at(f, 8),
            logical_len: u64_at(f, 16),
            blake3,
        })
    }
}

/// Number of blocks for `len` logical bytes.
#[must_use]
pub fn block_count(len: u64, block_size: u32) -> u64 {
    len.div_ceil(u64::from(block_size))
}

/// Exact file size of a chunk of `len` logical bytes, or `None` on overflow.
#[must_use]
pub fn file_len(len: u64, block_size: u32) -> Option<u64> {
    let crc_bytes = block_count(len, block_size).checked_mul(BLOCK_CRC_LEN as u64)?;
    (HEADER_LEN as u64 + FOOTER_LEN as u64)
        .checked_add(len)?
        .checked_add(crc_bytes)
}

/// File offset of block `i`.
#[must_use]
pub fn block_offset(i: u64, block_size: u32) -> u64 {
    HEADER_LEN as u64 + i * (u64::from(block_size) + BLOCK_CRC_LEN as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn header() -> Header {
        Header {
            version: CHUNK_FORMAT_VERSION,
            flags: 0,
            block_size: 65536,
            chunk_id: ChunkId::generate(),
            object_id: ObjectId::generate(),
            intent_id: IntentId::generate(),
            shard_index: NO_SHARD,
        }
    }

    #[test]
    fn header_roundtrip() {
        let h = header();
        assert_eq!(Header::decode(&h.encode()).unwrap(), h);
    }

    #[test]
    fn footer_roundtrip() {
        let f = Footer {
            block_count: 3,
            logical_len: 150_000,
            blake3: [7; 32],
        };
        assert_eq!(Footer::decode(&f.encode()).unwrap(), f);
    }

    #[test]
    fn sizes() {
        assert_eq!(file_len(1, 4096), Some(4096 + 64 + 1 + 4));
        assert_eq!(file_len(8192, 4096), Some(4096 + 64 + 8192 + 8));
        assert_eq!(file_len(8193, 4096), Some(4096 + 64 + 8193 + 12));
        assert_eq!(file_len(u64::MAX, 4096), None);
        assert!(validate_block_size(65536).is_ok());
        assert!(validate_block_size(1000).is_err());
        assert!(validate_block_size(1024).is_err());
    }

    proptest! {
        #[test]
        fn header_detects_bit_flips(bit in 0usize..HEADER_LEN * 8) {
            let mut b = header().encode();
            b[bit / 8] ^= 1 << (bit % 8);
            prop_assert!(Header::decode(&b).is_err());
        }

        #[test]
        fn footer_detects_bit_flips(bit in 0usize..FOOTER_LEN * 8) {
            let mut b = Footer { block_count: 1, logical_len: 1, blake3: [1; 32] }.encode();
            b[bit / 8] ^= 1 << (bit % 8);
            prop_assert!(Footer::decode(&b).is_err());
        }
    }
}
