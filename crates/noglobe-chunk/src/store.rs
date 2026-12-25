//! Per-disk chunk store.

use std::fs;
use std::path::PathBuf;

use noglobe_core::id::{ChunkId, IntentId, ObjectId};
use noglobe_core::time::Timestamp;
use noglobe_disk::Disk;
use noglobe_disk::fsutil::sync_dir;

use crate::format::{self, CHUNK_FORMAT_VERSION, EXTENSION, Header, NO_SHARD, STAGING_SUFFIX};
use crate::{ChunkError, ChunkReader, ChunkWriter};

/// Upper bound on a single chunk's logical length.
pub const MAX_CHUNK_LEN: u64 = 1 << 30;
/// Subdirectory of `quarantine/` for chunks that failed verification.
pub const QUARANTINE_CORRUPT: &str = "corrupt";

/// Outcome of staging recovery at startup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StagingReport {
    /// In-flight chunk files from a previous process that were removed.
    pub removed: usize,
    /// Entries Noglobe did not create; left untouched and reported.
    pub unknown: Vec<String>,
}

/// Chunk storage on one opened (and therefore exclusively locked) disk.
#[derive(Debug)]
pub struct ChunkStore {
    disk: Disk,
    block_size: u32,
}

impl ChunkStore {
    pub fn new(disk: Disk) -> Result<Self, ChunkError> {
        let block_size = disk.superblock().chunk_block_size;
        format::validate_block_size(block_size).map_err(ChunkError::InvalidArgument)?;
        Ok(Self { disk, block_size })
    }

    #[must_use]
    pub fn disk(&self) -> &Disk {
        &self.disk
    }

    #[must_use]
    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    /// `chunks/` and the directory new chunk files go to.
    fn dirs(&self, id: ChunkId) -> [PathBuf; 2] {
        let root = self.disk.layout().chunks();
        let dir = root.join(format!("{:02x}", id.as_bytes()[0]));
        [root, dir]
    }

    fn new_path(&self, id: ChunkId) -> PathBuf {
        let [_, dir] = self.dirs(id);
        dir.join(format!("{id}.{EXTENSION}"))
    }

    /// Where early builds put chunks: one directory level deeper. Such files
    /// stay readable; new ones use the flat layout, because creating (and
    /// fsyncing) up to 65,536 directories dominated the cost of a write.
    fn legacy_path(&self, id: ChunkId) -> PathBuf {
        let [_, dir] = self.dirs(id);
        dir.join(format!("{:02x}", id.as_bytes()[1]))
            .join(format!("{id}.{EXTENSION}"))
    }

    /// Path of a committed chunk file (of a missing chunk: where it would be).
    #[must_use]
    pub fn chunk_path(&self, id: ChunkId) -> PathBuf {
        let path = self.new_path(id);
        if path.exists() {
            return path;
        }
        let legacy = self.legacy_path(id);
        if legacy.exists() { legacy } else { path }
    }

    fn staging_path(&self, id: ChunkId) -> PathBuf {
        self.disk
            .layout()
            .staging()
            .join(format!("{id}{STAGING_SUFFIX}"))
    }

    /// Start writing a new chunk of at most `max_len` logical bytes.
    pub fn create(
        &self,
        chunk_id: ChunkId,
        object_id: ObjectId,
        intent_id: IntentId,
        max_len: u64,
    ) -> Result<ChunkWriter, ChunkError> {
        if max_len == 0 || max_len > MAX_CHUNK_LEN {
            return Err(ChunkError::InvalidArgument(format!(
                "max_len must be in 1..={MAX_CHUNK_LEN}"
            )));
        }
        let final_path = self.chunk_path(chunk_id);
        if final_path.exists() {
            return Err(ChunkError::AlreadyExists(chunk_id));
        }
        let header = Header {
            version: CHUNK_FORMAT_VERSION,
            flags: 0,
            block_size: self.block_size,
            chunk_id,
            object_id,
            intent_id,
            shard_index: NO_SHARD,
        };
        ChunkWriter::create(
            header,
            self.staging_path(chunk_id),
            self.dirs(chunk_id),
            final_path,
            max_len,
        )
    }

    /// Open a committed chunk for verified reads.
    pub fn open(&self, id: ChunkId) -> Result<ChunkReader, ChunkError> {
        ChunkReader::open(&self.chunk_path(id), id)
    }

    #[must_use]
    pub fn contains(&self, id: ChunkId) -> bool {
        self.chunk_path(id).is_file()
    }

    /// Enumerate committed chunk ids. Entries that are not well-formed chunk
    /// file names are skipped and logged, never touched.
    pub fn list(&self) -> Result<Vec<ChunkId>, ChunkError> {
        let mut out = Vec::new();
        let root = self.disk.layout().chunks();
        for l1 in read_dir_sorted(&root)? {
            if !l1.is_dir() {
                tracing::warn!(path = %l1.display(), "unexpected entry in chunks/");
                continue;
            }
            let mut files = Vec::new();
            for e in read_dir_sorted(&l1)? {
                if e.is_dir() {
                    files.extend(read_dir_sorted(&e)?); // legacy layout
                } else {
                    files.push(e);
                }
            }
            for f in files {
                let parsed = f
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(&format!(".{EXTENSION}")))
                    .and_then(|s| s.parse::<ChunkId>().ok())
                    .filter(|id| self.new_path(*id) == f || self.legacy_path(*id) == f);
                match parsed {
                    Some(id) => out.push(id),
                    None => tracing::warn!(path = %f.display(), "unexpected entry in chunks/"),
                }
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Remove in-flight chunk files left by a previous process. Safe because
    /// the disk lock guarantees no other writer, and staging files are never
    /// referenced by committed metadata. Anything not named like a staging
    /// chunk file is left in place and reported.
    pub fn recover_staging(&self) -> Result<StagingReport, ChunkError> {
        let staging = self.disk.layout().staging();
        let mut report = StagingReport::default();
        for path in read_dir_sorted(&staging)? {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let is_ours = path.is_file()
                && name
                    .strip_suffix(STAGING_SUFFIX)
                    .is_some_and(|id| id.parse::<ChunkId>().is_ok());
            if is_ours {
                fs::remove_file(&path).map_err(|e| ChunkError::io(&path, e))?;
                report.removed += 1;
            } else {
                tracing::warn!(path = %path.display(), "unknown entry in staging/ left untouched");
                report.unknown.push(name);
            }
        }
        if report.removed > 0 {
            sync_dir(&staging)?;
            tracing::info!(removed = report.removed, disk = %self.disk.layout().root().display(), "recovered staging");
        }
        Ok(report)
    }

    /// Permanently delete a chunk file. Only the garbage collector and failed
    /// uploads call this, after making sure no metadata refers to the chunk.
    /// Returns whether the file existed.
    pub fn remove(&self, id: ChunkId) -> Result<bool, ChunkError> {
        let path = self.chunk_path(id);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(ChunkError::io(&path, e)),
        }
        if let Some(parent) = path.parent() {
            sync_dir(parent)?;
        }
        Ok(true)
    }

    /// Move a chunk aside into `quarantine/corrupt/` (never deletes). Returns
    /// the new path.
    pub fn quarantine(&self, id: ChunkId, reason: &str) -> Result<PathBuf, ChunkError> {
        let src = self.chunk_path(id);
        if !src.is_file() {
            return Err(ChunkError::NotFound(id));
        }
        let qroot = self.disk.layout().quarantine();
        let qdir = qroot.join(QUARANTINE_CORRUPT);
        match fs::create_dir(&qdir) {
            Ok(()) => sync_dir(&qroot)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ChunkError::io(&qdir, e)),
        }
        let dst = qdir.join(format!("{id}.{EXTENSION}.{}", Timestamp::now().0));
        fs::rename(&src, &dst).map_err(|e| ChunkError::io(&dst, e))?;
        sync_dir(&qdir)?;
        if let Some(parent) = src.parent() {
            sync_dir(parent)?;
        }
        tracing::warn!(
            target: "audit",
            event = "chunk.quarantine",
            chunk_id = %id,
            disk_id = %self.disk.superblock().disk_id,
            reason,
            to = %dst.display(),
            "chunk quarantined"
        );
        Ok(dst)
    }
}

fn read_dir_sorted(dir: &std::path::Path) -> Result<Vec<PathBuf>, ChunkError> {
    let mut v = fs::read_dir(dir)
        .map_err(|e| ChunkError::io(dir, e))?
        .map(|e| e.map(|e| e.path()).map_err(|e| ChunkError::io(dir, e)))
        .collect::<Result<Vec<_>, _>>()?;
    v.sort();
    Ok(v)
}
