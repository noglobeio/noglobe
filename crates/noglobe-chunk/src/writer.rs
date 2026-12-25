//! Streaming, crash-safe chunk writer.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::ChunkId;

use crate::ChunkError;
use crate::format::{Footer, Header};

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
    pub path: PathBuf,
}

/// Writes one chunk. Payload is buffered one block at a time; nothing is
/// visible under `chunks/` until [`ChunkWriter::finish`] succeeds. Dropping
/// an unfinished writer removes its staging file.
#[derive(Debug)]
pub struct ChunkWriter {
    header: Header,
    staging_path: PathBuf,
    final_dir: PathBuf,
    final_path: PathBuf,
    /// Directories that may need creating (and fsyncing their parent) on commit.
    fanout: [PathBuf; 3],
    file: File,
    buf: Vec<u8>,
    max_len: u64,
    len: u64,
    blocks: u64,
    hasher: blake3::Hasher,
    finished: bool,
    crashed: bool,
    #[cfg(feature = "failpoints")]
    crash_at: Option<CrashPoint>,
}

impl ChunkWriter {
    pub(crate) fn create(
        header: Header,
        staging_path: PathBuf,
        fanout: [PathBuf; 3],
        final_path: PathBuf,
        max_len: u64,
    ) -> Result<Self, ChunkError> {
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging_path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(ChunkError::AlreadyExists(header.chunk_id));
            }
            Err(e) => return Err(ChunkError::io(&staging_path, e)),
        };
        file.write_all(&header.encode())
            .map_err(|e| ChunkError::io(&staging_path, e))?;
        let final_dir = fanout[2].clone();
        Ok(Self {
            buf: Vec::with_capacity(header.block_size as usize),
            header,
            staging_path,
            final_dir,
            final_path,
            fanout,
            file,
            max_len,
            len: 0,
            blocks: 0,
            hasher: blake3::Hasher::new(),
            finished: false,
            crashed: false,
            #[cfg(feature = "failpoints")]
            crash_at: None,
        })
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
        self.buf.capacity()
    }

    /// Append logical bytes. Fails without writing anything if the chunk
    /// would exceed its maximum length.
    pub fn write(&mut self, mut data: &[u8]) -> Result<(), ChunkError> {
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
        self.len = new_len;
        let block = self.header.block_size as usize;
        while !data.is_empty() {
            let take = (block - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == block {
                self.flush_block()?;
            }
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<(), ChunkError> {
        let crc = crc32c::crc32c(&self.buf);
        let p = &self.staging_path;
        self.file
            .write_all(&self.buf)
            .map_err(|e| ChunkError::io(p, e))?;
        self.file
            .write_all(&crc.to_le_bytes())
            .map_err(|e| ChunkError::io(p, e))?;
        self.buf.clear();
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
        if !self.buf.is_empty() {
            self.flush_block()?;
        }
        self.failpoint(CrashPoint::BeforeFooter)?;
        let digest = *self.hasher.finalize().as_bytes();
        let footer = Footer {
            block_count: self.blocks,
            logical_len: self.len,
            blake3: digest,
        };
        self.file
            .write_all(&footer.encode())
            .map_err(|e| ChunkError::io(&self.staging_path, e))?;
        self.failpoint(CrashPoint::BeforeSync)?;
        self.file
            .sync_all()
            .map_err(|e| ChunkError::io(&self.staging_path, e))?;
        self.failpoint(CrashPoint::BeforeLink)?;

        ensure_fanout(&self.fanout)?;
        // hard_link fails if the target exists: publication never replaces.
        match fs::hard_link(&self.staging_path, &self.final_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(ChunkError::AlreadyExists(self.header.chunk_id));
            }
            Err(e) => return Err(ChunkError::io(&self.final_path, e)),
        }
        self.failpoint(CrashPoint::AfterLinkBeforeDirSync)?;
        noglobe_disk::fsutil::sync_dir(&self.final_dir)?;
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
            path: self.final_path.clone(),
        })
    }
}

/// Create `chunks/xx` and `chunks/xx/yy` if missing, fsyncing each parent
/// whose entries changed.
fn ensure_fanout(dirs: &[PathBuf; 3]) -> Result<(), ChunkError> {
    for pair in dirs.windows(2) {
        let (parent, child) = (&pair[0], &pair[1]);
        match fs::create_dir(child) {
            Ok(()) => noglobe_disk::fsutil::sync_dir(parent)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ChunkError::io(child, e)),
        }
    }
    Ok(())
}

impl Drop for ChunkWriter {
    fn drop(&mut self) {
        if !self.finished && !self.crashed {
            let _ = fs::remove_file(&self.staging_path);
        }
    }
}
