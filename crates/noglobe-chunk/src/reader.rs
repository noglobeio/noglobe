//! Verified chunk reads.

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::ChunkId;

use crate::ChunkError;
use crate::format::{self, BLOCK_CRC_LEN, FOOTER_LEN, Footer, HEADER_LEN, Header};

/// An open, structurally validated chunk. Construction checks header CRC,
/// identity, footer CRC and exact file length; every read additionally
/// verifies the CRC of each block it touches.
#[derive(Debug)]
pub struct ChunkReader {
    file: File,
    path: PathBuf,
    header: Header,
    footer: Footer,
    buf: Vec<u8>,
}

impl ChunkReader {
    pub(crate) fn open(path: &Path, expected: ChunkId) -> Result<Self, ChunkError> {
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(ChunkError::NotFound(expected));
            }
            Err(e) => return Err(ChunkError::io(path, e)),
        };
        let corrupt = |reason: String| ChunkError::Corrupt {
            chunk_id: expected,
            path: path.to_path_buf(),
            reason,
        };
        let size = file.metadata().map_err(|e| ChunkError::io(path, e))?.len();
        if size < (HEADER_LEN + FOOTER_LEN) as u64 {
            return Err(corrupt(format!("file too short ({size} bytes)")));
        }
        let mut hbuf = vec![0u8; HEADER_LEN];
        file.read_exact(&mut hbuf)
            .map_err(|e| ChunkError::io(path, e))?;
        let header = Header::decode(&hbuf).map_err(corrupt)?;
        if header.chunk_id != expected {
            return Err(corrupt(format!("header names chunk {}", header.chunk_id)));
        }
        let mut fbuf = [0u8; FOOTER_LEN];
        file.seek(SeekFrom::Start(size - FOOTER_LEN as u64))
            .and_then(|_| file.read_exact(&mut fbuf))
            .map_err(|e| ChunkError::io(path, e))?;
        let footer = Footer::decode(&fbuf).map_err(corrupt)?;
        if footer.logical_len == 0 {
            return Err(corrupt("zero logical length".into()));
        }
        if footer.block_count != format::block_count(footer.logical_len, header.block_size) {
            return Err(corrupt("block count does not match logical length".into()));
        }
        let expected_size = format::file_len(footer.logical_len, header.block_size)
            .ok_or_else(|| corrupt("length overflow".into()))?;
        if size != expected_size {
            return Err(corrupt(format!(
                "file is {size} bytes, expected {expected_size}"
            )));
        }
        Ok(Self {
            buf: Vec::with_capacity(header.block_size as usize + BLOCK_CRC_LEN),
            file,
            path: path.to_path_buf(),
            header,
            footer,
        })
    }

    #[must_use]
    pub fn header(&self) -> &Header {
        &self.header
    }

    #[must_use]
    pub fn len(&self) -> u64 {
        self.footer.logical_len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }

    /// BLAKE3 digest recorded in the footer.
    #[must_use]
    pub fn digest(&self) -> Checksum {
        Checksum {
            algorithm: ChecksumAlgorithm::Blake3,
            digest: self.footer.blake3.to_vec(),
        }
    }

    fn corrupt(&self, reason: String) -> ChunkError {
        ChunkError::Corrupt {
            chunk_id: self.header.chunk_id,
            path: self.path.clone(),
            reason,
        }
    }

    /// Read block `i` into `self.buf` (data only) and verify its CRC.
    fn load_block(&mut self, i: u64) -> Result<(), ChunkError> {
        let b = u64::from(self.header.block_size);
        let data_len = (self.footer.logical_len - i * b).min(b) as usize;
        self.buf.resize(data_len + BLOCK_CRC_LEN, 0);
        self.file
            .seek(SeekFrom::Start(format::block_offset(
                i,
                self.header.block_size,
            )))
            .and_then(|_| self.file.read_exact(&mut self.buf))
            .map_err(|e| ChunkError::io(&self.path, e))?;
        let stored = u32::from_le_bytes([
            self.buf[data_len],
            self.buf[data_len + 1],
            self.buf[data_len + 2],
            self.buf[data_len + 3],
        ]);
        self.buf.truncate(data_len);
        let computed = crc32c::crc32c(&self.buf);
        if stored != computed {
            return Err(self.corrupt(format!("block {i} checksum mismatch")));
        }
        Ok(())
    }

    /// Stream `len` logical bytes starting at `offset` into `out`, verifying
    /// every block touched. On corruption, bytes of earlier (verified) blocks
    /// may already have been written to `out`; callers must treat the whole
    /// read as failed.
    pub fn read_range(
        &mut self,
        offset: u64,
        len: u64,
        out: &mut impl Write,
    ) -> Result<(), ChunkError> {
        let chunk_len = self.footer.logical_len;
        let end = offset.checked_add(len).filter(|&e| e <= chunk_len).ok_or(
            ChunkError::RangeOutOfBounds {
                offset,
                len,
                chunk_len,
            },
        )?;
        if len == 0 {
            return Ok(());
        }
        let b = u64::from(self.header.block_size);
        for i in offset / b..end.div_ceil(b) {
            self.load_block(i)?;
            let block_start = i * b;
            let from = (offset.max(block_start) - block_start) as usize;
            let to = (end.min(block_start + b) - block_start) as usize;
            out.write_all(&self.buf[from..to])
                .map_err(|e| ChunkError::io(&self.path, e))?;
        }
        Ok(())
    }

    /// Full verification (scrub): every block CRC and the BLAKE3 digest.
    pub fn verify(&mut self) -> Result<(), ChunkError> {
        let mut hasher = blake3::Hasher::new();
        for i in 0..self.footer.block_count {
            self.load_block(i)?;
            hasher.update(&self.buf);
        }
        if hasher.finalize().as_bytes() != &self.footer.blake3 {
            return Err(self.corrupt("BLAKE3 digest mismatch".into()));
        }
        Ok(())
    }
}
