//! Verified chunk reads.

use std::fs::File;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::ChunkId;

use crate::ChunkError;
use crate::format::{self, BLOCK_CRC_LEN, FOOTER_LEN, Footer, HEADER_LEN, Header};
use crate::pack::{Pack, Place, RECORD_HEADER};

/// An open, structurally validated chunk. Construction checks header CRC,
/// identity, footer CRC and exact file length; every read additionally
/// verifies the CRC of each block it touches.
#[derive(Debug)]
pub struct ChunkReader {
    chunk: Arc<Opened>,
    buf: Vec<u8>,
}

/// The part of an open chunk that several readers can share.
#[derive(Debug)]
pub(crate) struct Opened {
    file: Source,
    path: PathBuf,
    /// Where block 0 begins.
    body: u64,
    header: Header,
    footer: Footer,
}

#[derive(Debug)]
enum Source {
    Own(File),
    Pack(Arc<Pack>),
}

impl Source {
    fn file(&self) -> &File {
        match self {
            Self::Own(f) => f,
            Self::Pack(p) => &p.file,
        }
    }
}

impl Opened {
    /// A chunk inside a pack; `None` if its space was freed.
    pub(crate) fn in_pack(
        pack: Arc<Pack>,
        place: Place,
        expected: ChunkId,
    ) -> Result<Option<Self>, ChunkError> {
        let path = pack.path.clone();
        let corrupt = |reason| ChunkError::Corrupt {
            chunk_id: expected,
            path: path.clone(),
            reason,
        };
        let found = pack
            .header(place.offset())
            .map_err(|e| ChunkError::io(&path, e))?
            .map_err(corrupt)?;
        let Some((header, footer)) = found else {
            return Ok(None);
        };
        if header.chunk_id != expected {
            return Err(corrupt(format!("record holds chunk {}", header.chunk_id)));
        }
        Ok(Some(Self {
            file: Source::Pack(pack),
            path,
            body: place.offset() + RECORD_HEADER as u64,
            header,
            footer,
        }))
    }

    pub(crate) fn open(path: &Path, expected: ChunkId) -> Result<Self, ChunkError> {
        let file = match File::open(path) {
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
        file.read_exact_at(&mut hbuf, 0)
            .map_err(|e| ChunkError::io(path, e))?;
        let header = Header::decode(&hbuf).map_err(corrupt)?;
        if header.chunk_id != expected {
            return Err(corrupt(format!("header names chunk {}", header.chunk_id)));
        }
        let mut fbuf = [0u8; FOOTER_LEN];
        file.read_exact_at(&mut fbuf, size - FOOTER_LEN as u64)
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
            file: Source::Own(file),
            path: path.to_path_buf(),
            body: HEADER_LEN as u64,
            header,
            footer,
        })
    }

    fn corrupt(&self, reason: String) -> ChunkError {
        ChunkError::Corrupt {
            chunk_id: self.header.chunk_id,
            path: self.path.clone(),
            reason,
        }
    }

    /// Append the data of block `i` to `out` after checking its CRC. On an
    /// error `out` may contain unchecked bytes.
    fn append_block(&self, i: u64, out: &mut Vec<u8>) -> Result<(), ChunkError> {
        self.append_block_with(i, out, File::read_exact_at)
    }

    fn append_block_with(
        &self,
        i: u64,
        out: &mut Vec<u8>,
        read: impl FnOnce(&File, &mut [u8], u64) -> std::io::Result<()>,
    ) -> Result<(), ChunkError> {
        let b = u64::from(self.header.block_size);
        let data_len = (self.footer.logical_len - i * b).min(b) as usize;
        let start = out.len();
        out.resize(start + data_len + BLOCK_CRC_LEN, 0);
        let at = self.body + i * (b + BLOCK_CRC_LEN as u64);
        read(self.file.file(), &mut out[start..], at).map_err(|e| ChunkError::io(&self.path, e))?;
        let (data, crc) = out[start..].split_at(data_len);
        if crc != crc32c::crc32c(data).to_le_bytes() {
            return Err(self.corrupt(format!("block {i} checksum mismatch")));
        }
        out.truncate(start + data_len);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn read_without_waiting(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<()> {
    use rustix::io::{ReadWriteFlags, preadv2};
    let wanted = buf.len();
    let mut parts = [std::io::IoSliceMut::new(buf)];
    // Fails, or returns less, when something would have to come from the disk.
    let n = preadv2(file, &mut parts, at, ReadWriteFlags::NOWAIT)?;
    if n == wanted {
        Ok(())
    } else {
        Err(ErrorKind::WouldBlock.into())
    }
}

#[cfg(not(target_os = "linux"))]
fn read_without_waiting(_: &File, _: &mut [u8], _: u64) -> std::io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

impl ChunkReader {
    pub(crate) fn new(chunk: Arc<Opened>) -> Self {
        Self {
            chunk,
            buf: Vec::new(),
        }
    }

    #[must_use]
    pub fn header(&self) -> &Header {
        &self.chunk.header
    }

    #[must_use]
    pub fn len(&self) -> u64 {
        self.chunk.footer.logical_len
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
            digest: self.chunk.footer.blake3.to_vec(),
        }
    }

    /// Read block `i` into `self.buf` (data only) and verify its CRC.
    fn load_block(&mut self, i: u64) -> Result<(), ChunkError> {
        self.buf.clear();
        self.chunk.append_block(i, &mut self.buf)
    }

    /// `[offset, offset + len)`, if inside the chunk, as first and last block.
    fn blocks(&self, offset: u64, len: u64) -> Result<std::ops::Range<u64>, ChunkError> {
        let chunk_len = self.len();
        let end = offset.checked_add(len).filter(|&e| e <= chunk_len).ok_or(
            ChunkError::RangeOutOfBounds {
                offset,
                len,
                chunk_len,
            },
        )?;
        let b = u64::from(self.chunk.header.block_size);
        Ok(offset / b..if len == 0 {
            offset / b
        } else {
            end.div_ceil(b)
        })
    }

    /// Verified bytes `[offset, offset + len)`.
    pub fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>, ChunkError> {
        self.read_with(offset, len, File::read_exact_at)
    }

    /// Like [`Self::read`], but only if the operating system has the data in
    /// memory, so that this never waits for the disk. `None` means "read it
    /// the normal way", whatever the reason.
    #[must_use]
    pub fn read_from_memory(&self, offset: u64, len: u64) -> Option<Vec<u8>> {
        self.read_with(offset, len, read_without_waiting).ok()
    }

    fn read_with(
        &self,
        offset: u64,
        len: u64,
        read: impl Fn(&File, &mut [u8], u64) -> std::io::Result<()>,
    ) -> Result<Vec<u8>, ChunkError> {
        let blocks = self.blocks(offset, len)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        let b = u64::from(self.chunk.header.block_size);
        let skip = (offset % b) as usize;
        // Whole blocks go straight into the result; the ends are cut off.
        let span = (blocks.end - blocks.start) * b;
        let mut out = Vec::with_capacity(span as usize + BLOCK_CRC_LEN);
        for i in blocks {
            self.chunk.append_block_with(i, &mut out, &read)?;
        }
        out.truncate(skip + len as usize);
        if skip > 0 {
            out.drain(..skip);
        }
        Ok(out)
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
        let blocks = self.blocks(offset, len)?;
        let b = u64::from(self.chunk.header.block_size);
        let end = offset + len;
        for i in blocks {
            self.load_block(i)?;
            let block_start = i * b;
            let from = (offset.max(block_start) - block_start) as usize;
            let to = (end.min(block_start + b) - block_start) as usize;
            out.write_all(&self.buf[from..to])
                .map_err(|e| ChunkError::io(&self.chunk.path, e))?;
        }
        Ok(())
    }

    /// Full verification (scrub): every block CRC and the BLAKE3 digest.
    pub fn verify(&mut self) -> Result<(), ChunkError> {
        let mut hasher = blake3::Hasher::new();
        for i in 0..self.chunk.footer.block_count {
            self.load_block(i)?;
            hasher.update(&self.buf);
        }
        if hasher.finalize().as_bytes() != &self.chunk.footer.blake3 {
            return Err(self.chunk.corrupt("BLAKE3 digest mismatch".into()));
        }
        Ok(())
    }
}
