//! Streaming, crash-safe chunk writer.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::ChunkId;
use noglobe_disk::direct::{self, Buffer, PAGE};

use crate::ChunkError;
use crate::format::{Footer, Header};
use crate::pack::{PACK_MAX, Packs, Record};

/// Bytes written to the file at a time.
const WRITE_SIZE: usize = 1024 * 1024;

/// Points at which a simulated crash can be injected (only with the
/// `failpoints` feature). A crash leaves every file exactly as it is at that
/// point, as a real process death would; no cleanup runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashPoint {
    AfterHeader,
    AfterFirstBlock,
    BeforeFooter,
    BeforeSync,
    BeforeLink,
    AfterLinkBeforeDirSync,
    BeforeStagingUnlink,
}

impl CrashPoint {
    pub const ALL: [Self; 7] = [
        Self::AfterHeader,
        Self::AfterFirstBlock,
        Self::BeforeFooter,
        Self::BeforeSync,
        Self::BeforeLink,
        Self::AfterLinkBeforeDirSync,
        Self::BeforeStagingUnlink,
    ];
}

/// Result of a successfully committed chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkInfo {
    pub chunk_id: ChunkId,
    pub len: u64,
    /// BLAKE3 of the logical bytes.
    pub digest: Checksum,
    /// CRC32C of the logical bytes, for comparison with what was sent.
    pub crc32c: u32,
    pub path: PathBuf,
}

/// Writes one chunk. Nothing is visible until [`ChunkWriter::finish`]
/// succeeds. With packs, up to [`PACK_MAX`] bytes are held in memory; a longer
/// chunk goes to a staging file in pieces of 1 MiB. Dropping an unfinished writer removes its staging file.
#[derive(Debug)]
pub struct ChunkWriter {
    header: Header,
    staging_path: PathBuf,
    final_path: PathBuf,
    /// Directories that may need creating (and fsyncing their parent) on commit.
    dirs: [PathBuf; 2],
    /// None while the chunk may still fit into a pack.
    file: Option<File>,
    direct: Option<File>,
    /// Bytes for the file, and where they belong.
    out: Buffer,
    offset: u64,
    /// CRC and length of the block being filled.
    crc: u32,
    filled: usize,
    packs: Option<Arc<Packs>>,
    held: Vec<u8>,
    max_len: u64,
    len: u64,
    blocks: u64,
    hasher: blake3::Hasher,
    whole_crc: u32,
    finished: bool,
    crashed: bool,
    #[cfg(feature = "failpoints")]
    crash_at: Option<CrashPoint>,
}

impl ChunkWriter {
    pub(crate) fn create(
        header: Header,
        staging_path: PathBuf,
        dirs: [PathBuf; 2],
        final_path: PathBuf,
        max_len: u64,
        packs: Option<Arc<Packs>>,
    ) -> Result<Self, ChunkError> {
        let mut w = Self {
            out: Buffer::new(0),
            offset: 0,
            crc: 0,
            filled: 0,
            direct: None,
            held: Vec::new(),
            packs,
            header,
            staging_path,
            final_path,
            dirs,
            file: None,
            max_len,
            len: 0,
            blocks: 0,
            hasher: blake3::Hasher::new(),
            whole_crc: 0,
            finished: false,
            crashed: false,
            #[cfg(feature = "failpoints")]
            crash_at: None,
        };
        if w.packs.is_none() {
            w.start_file()?;
        }
        Ok(w)
    }

    /// Continue in a file of its own.
    fn start_file(&mut self) -> Result<(), ChunkError> {
        let path = &self.staging_path;
        let file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                self.finished = true; // the file is not ours
                return Err(ChunkError::AlreadyExists(self.header.chunk_id));
            }
            Err(e) => return Err(ChunkError::io(path, e)),
        };
        self.file = Some(file);
        self.direct = direct::open(path);
        self.out = Buffer::new(WRITE_SIZE);
        self.emit(&self.header.encode())?;
        let held = std::mem::take(&mut self.held);
        self.write_blocks(&held)
    }

    fn file(&self) -> Result<&File, ChunkError> {
        let missing = || std::io::Error::other("no staging file");
        self.file
            .as_ref()
            .ok_or_else(|| ChunkError::io(&self.staging_path, missing()))
    }

    /// Append raw bytes to the file, by way of the buffer.
    fn emit(&mut self, mut data: &[u8]) -> Result<(), ChunkError> {
        while !data.is_empty() {
            if self.out.room() == 0 {
                self.flush()?;
            }
            data = &data[self.out.push(data)..];
        }
        Ok(())
    }

    /// Write what is in the buffer. Only the last piece may be shorter than
    /// the buffer, so all others begin at a page boundary.
    fn flush(&mut self) -> Result<(), ChunkError> {
        let (pages, rest) = self.out.split_at(self.out.len() / PAGE * PAGE);
        let file = self.file()?;
        direct::write(file, self.direct.as_ref(), &[pages], self.offset)
            .and_then(|()| file.write_all_at(rest, self.offset + pages.len() as u64))
            .map_err(|e| ChunkError::io(&self.staging_path, e))?;
        self.offset += self.out.len() as u64;
        self.out.clear();
        Ok(())
    }

    /// Inject a simulated crash at `point` (tests only).
    #[cfg(feature = "failpoints")]
    pub fn crash_at(&mut self, point: CrashPoint) {
        self.crash_at = Some(point);
    }

    #[cfg_attr(
        not(feature = "failpoints"),
        allow(clippy::unused_self, unused_variables)
    )]
    #[inline]
    fn failpoint(&mut self, here: CrashPoint) -> Result<(), ChunkError> {
        #[cfg(feature = "failpoints")]
        if self.crash_at == Some(here) {
            self.crashed = true;
            return Err(ChunkError::InjectedCrash(here));
        }
        Ok(())
    }

    #[must_use]
    pub fn chunk_id(&self) -> ChunkId {
        self.header.chunk_id
    }

    /// Logical bytes accepted so far.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Capacity of the in-memory block buffer: the writer's payload memory
    /// bound, independent of chunk size.
    #[must_use]
    pub fn buffer_capacity(&self) -> usize {
        self.out.len() + self.out.room()
    }

    /// Append logical bytes. Fails without writing anything if the chunk
    /// would exceed its maximum length.
    pub fn write(&mut self, data: &[u8]) -> Result<(), ChunkError> {
        let new_len = self
            .len
            .checked_add(data.len() as u64)
            .filter(|&l| l <= self.max_len)
            .ok_or(ChunkError::TooLarge { max: self.max_len })?;
        if self.len == 0 {
            // The header was written by `create`; nothing has touched the
            // file since, so this is equivalent to crashing right after it.
            self.failpoint(CrashPoint::AfterHeader)?;
        }
        self.hasher.update(data);
        self.whole_crc = crc32c::crc32c_append(self.whole_crc, data);
        self.len = new_len;
        if self.file.is_none() {
            if new_len <= PACK_MAX {
                self.held.extend_from_slice(data);
                return Ok(());
            }
            self.start_file()?;
        }
        self.write_blocks(data)
    }

    fn write_blocks(&mut self, mut data: &[u8]) -> Result<(), ChunkError> {
        let block = self.header.block_size as usize;
        while !data.is_empty() {
            let (now, rest) = data.split_at((block - self.filled).min(data.len()));
            self.crc = crc32c::crc32c_append(self.crc, now);
            self.emit(now)?;
            self.filled += now.len();
            data = rest;
            if self.filled == block {
                self.end_block()?;
            }
        }
        Ok(())
    }

    fn end_block(&mut self) -> Result<(), ChunkError> {
        self.emit(&self.crc.to_le_bytes())?;
        (self.crc, self.filled) = (0, 0);
        self.blocks += 1;
        if self.blocks == 1 {
            self.failpoint(CrashPoint::AfterFirstBlock)?;
        }
        Ok(())
    }

    /// Complete the chunk: write the footer, fsync, publish into `chunks/`
    /// without replacing any existing file, and fsync the directory. When
    /// this returns `Ok`, the chunk is durable.
    pub fn finish(mut self) -> Result<ChunkInfo, ChunkError> {
        if self.len == 0 {
            return Err(ChunkError::Empty);
        }
        if self.file.is_none()
            && let Some(packs) = self.packs.take()
        {
            return self.append_to(&packs);
        }
        if self.filled > 0 {
            self.end_block()?;
        }
        self.failpoint(CrashPoint::BeforeFooter)?;
        let digest = *self.hasher.finalize().as_bytes();
        let footer = Footer {
            block_count: self.blocks,
            logical_len: self.len,
            blake3: digest,
        };
        self.emit(&footer.encode())?;
        self.flush()?;
        self.failpoint(CrashPoint::BeforeSync)?;
        let r = self.file()?.sync_all();
        r.map_err(|e| ChunkError::io(&self.staging_path, e))?;
        self.failpoint(CrashPoint::BeforeLink)?;

        ensure_dir(&self.dirs)?;
        // hard_link fails if the target exists: publication never replaces.
        match fs::hard_link(&self.staging_path, &self.final_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(ChunkError::AlreadyExists(self.header.chunk_id));
            }
            Err(e) => return Err(ChunkError::io(&self.final_path, e)),
        }
        self.failpoint(CrashPoint::AfterLinkBeforeDirSync)?;
        noglobe_disk::fsutil::sync_dir(&self.dirs[1])?;
        self.failpoint(CrashPoint::BeforeStagingUnlink)?;
        // The staging name is redundant now; a leftover after a crash is
        // removed by `ChunkStore::recover_staging`.
        let _ = fs::remove_file(&self.staging_path);
        self.finished = true;

        Ok(ChunkInfo {
            chunk_id: self.header.chunk_id,
            len: self.len,
            digest: Checksum::new(ChecksumAlgorithm::Blake3, digest.to_vec())
                .map_err(|e| ChunkError::InvalidArgument(e.to_string()))?,
            crc32c: self.whole_crc,
            path: self.final_path.clone(),
        })
    }
}

impl ChunkWriter {
    fn append_to(mut self, packs: &Packs) -> Result<ChunkInfo, ChunkError> {
        self.finished = true; // there is no staging file to clean up
        let id = self.header.chunk_id;
        let digest = *self.hasher.finalize().as_bytes();
        let record = Record::new(self.header, digest, &[&self.held]);
        self.held = Vec::new();
        let (tx, rx) = mpsc::sync_channel(1);
        packs.append(
            record,
            Box::new(move |r| {
                let _ = tx.send(r);
            }),
        );
        rx.recv()
            .map_err(|e| ChunkError::io(&self.final_path, std::io::Error::other(e)))??;
        Ok(ChunkInfo {
            chunk_id: id,
            len: self.len,
            digest: Checksum::new(ChecksumAlgorithm::Blake3, digest.to_vec())
                .map_err(|e| ChunkError::InvalidArgument(e.to_string()))?,
            crc32c: self.whole_crc,
            path: packs
                .find(id)?
                .map_or_else(PathBuf::new, |(p, _)| p.path.clone()),
        })
    }
}

/// Create `chunks/xx` if missing and make its name durable. The common case
/// (it exists) costs one failed system call.
fn ensure_dir([parent, child]: &[PathBuf; 2]) -> Result<(), ChunkError> {
    match fs::create_dir(child) {
        Ok(()) => noglobe_disk::fsutil::sync_dir(parent)?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(ChunkError::io(child, e)),
    }
    Ok(())
}

impl Drop for ChunkWriter {
    fn drop(&mut self) {
        if !self.finished && !self.crashed && self.file.is_some() {
            let _ = fs::remove_file(&self.staging_path);
        }
    }
}
