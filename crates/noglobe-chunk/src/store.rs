//! Per-disk chunk store.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use noglobe_core::id::{ChunkId, IntentId, ObjectId};
use noglobe_core::time::Timestamp;
use noglobe_disk::Disk;
use noglobe_disk::fsutil::sync_dir;

use crate::format::{self, CHUNK_FORMAT_VERSION, EXTENSION, Header, NO_SHARD, STAGING_SUFFIX};
use crate::pack::{self, Done, Packs, Record};
use crate::reader::Opened;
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

/// Recently read chunks, kept open. A chunk never changes once committed, so
/// only removing or quarantining it ends an entry early. Every read still
/// verifies the blocks it returns.
#[derive(Debug, Default)]
struct OpenFiles {
    /// With the time of the last use, in lookups.
    files: HashMap<ChunkId, (Arc<Opened>, u64)>,
    clock: u64,
}

/// Chunk storage on one opened (and therefore exclusively locked) disk.
#[derive(Debug)]
pub struct ChunkStore {
    disk: Disk,
    block_size: u32,
    open: Mutex<OpenFiles>,
    max_open: usize,
    /// Present if this disk has packs.
    packs: Option<Arc<Packs>>,
    /// Put new small chunks into packs.
    pack_new: bool,
}

impl ChunkStore {
    pub fn new(disk: Disk) -> Result<Self, ChunkError> {
        let block_size = disk.superblock().chunk_block_size;
        format::validate_block_size(block_size).map_err(ChunkError::InvalidArgument)?;
        let packs = disk.layout().packs();
        let packs = if packs.is_dir() {
            Some(Arc::new(Packs::open(packs)?))
        } else {
            None
        };
        Ok(Self {
            disk,
            block_size,
            open: Mutex::default(),
            max_open: 0,
            packs,
            pack_new: false,
        })
    }

    /// Append new chunks of up to [`crate::PACK_MAX`] bytes to packs.
    pub fn with_packs(mut self) -> Result<Self, ChunkError> {
        self.disk.upgrade()?;
        if self.packs.is_none() {
            self.packs = Some(Arc::new(Packs::open(self.disk.layout().packs())?));
        }
        self.pack_new = true;
        Ok(self)
    }

    fn packs(&self) -> Option<&Arc<Packs>> {
        self.packs.as_ref()
    }

    /// Store a small chunk without blocking; `done` is called from another
    /// thread once it is durable. `digest` is the BLAKE3 of `data`, which must
    /// have 1 to [`crate::PACK_MAX`] bytes. Needs [`Self::with_packs`].
    pub fn append(
        &self,
        (chunk, object, intent): (ChunkId, ObjectId, IntentId),
        digest: [u8; 32],
        data: &[&[u8]],
        done: Done,
    ) {
        let len: u64 = data.iter().map(|d| d.len() as u64).sum();
        match self.contains(chunk) {
            Ok(false) => {}
            Ok(true) => return done(Err(ChunkError::AlreadyExists(chunk))),
            Err(e) => return done(Err(e)),
        }
        match self.packs() {
            Some(p) if (1..=pack::PACK_MAX).contains(&len) => {
                let header = pack::header(chunk, object, intent, self.block_size);
                p.append(Record::new(header, digest, data), done);
            }
            _ => done(Err(ChunkError::InvalidArgument(
                "not a chunk for a pack".into(),
            ))),
        }
    }

    /// File that holds a chunk, and where its first block begins.
    pub fn locate(&self, id: ChunkId) -> Result<(PathBuf, u64), ChunkError> {
        if let Some((p, place)) = self.in_pack(id)? {
            return Ok((p.path.clone(), place.offset() + pack::RECORD_HEADER as u64));
        }
        let path = self.chunk_path(id);
        if path.is_file() {
            Ok((path, format::HEADER_LEN as u64))
        } else {
            Err(ChunkError::NotFound(id))
        }
    }

    fn in_pack(&self, id: ChunkId) -> Result<Option<(Arc<pack::Pack>, pack::Place)>, ChunkError> {
        self.packs().map_or(Ok(None), |p| p.find(id))
    }

    /// Keep up to `n` recently read chunks open for [`Self::open_shared`].
    #[must_use]
    pub fn keep_open(mut self, n: usize) -> Self {
        self.max_open = n;
        self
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

    /// Path of a chunk that has a file of its own (of a missing chunk: where
    /// it would be). See [`Self::locate`] for any chunk.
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
        if self.contains(chunk_id)? {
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
            self.packs().filter(|_| self.pack_new).cloned(),
        )
    }

    /// Open a committed chunk for verified reads.
    pub fn open(&self, id: ChunkId) -> Result<ChunkReader, ChunkError> {
        Ok(ChunkReader::new(Arc::new(self.open_file(id)?)))
    }

    fn open_file(&self, id: ChunkId) -> Result<Opened, ChunkError> {
        if let Some((p, place)) = self.in_pack(id)? {
            return Opened::in_pack(p, place, id)?.ok_or(ChunkError::NotFound(id));
        }
        match Opened::open(&self.new_path(id), id) {
            Err(ChunkError::NotFound(_)) => Opened::open(&self.legacy_path(id), id),
            r => r,
        }
    }

    /// Like [`Self::open`], but may reuse a file that is still open. For
    /// serving reads; checking what is on disk needs [`Self::open`].
    pub fn open_shared(&self, id: ChunkId) -> Result<ChunkReader, ChunkError> {
        if self.max_open == 0 {
            return self.open(id);
        }
        if let Some(r) = self.already_open(id) {
            return Ok(r);
        }
        let chunk = Arc::new(self.open_file(id)?);
        let mut o = self.open_files();
        if o.files.len() >= self.max_open {
            // Drop the older half at once, so this is rare.
            let mut ages: Vec<u64> = o.files.values().map(|(_, used)| *used).collect();
            let mid = ages.len() / 2;
            let limit = *ages.select_nth_unstable(mid).1;
            o.files.retain(|_, (_, used)| *used > limit);
        }
        let now = o.clock;
        o.files.insert(id, (chunk.clone(), now));
        Ok(ChunkReader::new(chunk))
    }

    /// A reader for `id` if its file is open; never touches the disk.
    #[must_use]
    pub fn already_open(&self, id: ChunkId) -> Option<ChunkReader> {
        let mut o = self.open_files();
        o.clock += 1;
        let now = o.clock;
        let (chunk, used) = o.files.get_mut(&id)?;
        *used = now;
        Some(ChunkReader::new(chunk.clone()))
    }

    fn open_files(&self) -> std::sync::MutexGuard<'_, OpenFiles> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stop serving `id` from an open file.
    pub fn forget(&self, id: ChunkId) {
        self.open_files().files.remove(&id);
    }

    pub fn contains(&self, id: ChunkId) -> Result<bool, ChunkError> {
        match self.packs() {
            Some(p) if p.contains(id)? => Ok(true),
            _ => Ok(self.chunk_path(id).is_file()),
        }
    }

    /// Enumerate committed chunk ids. Entries that are not well-formed chunk
    /// file names are skipped and logged, never touched.
    pub fn list(&self) -> Result<Vec<ChunkId>, ChunkError> {
        let mut out = Vec::new();
        if let Some(p) = self.packs() {
            p.list(&mut out)?;
        }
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

    /// Permanently delete several chunks. Cheaper than one at a time, because
    /// those in packs share their flushes.
    pub fn remove_all(&self, ids: &[ChunkId]) -> Result<(), ChunkError> {
        if let Some(p) = self.packs() {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            p.remove(
                ids.to_vec(),
                Box::new(move |r| {
                    let _ = tx.send(r);
                }),
            );
            let root = self.disk.layout().root();
            rx.recv()
                .map_err(|e| ChunkError::io(root, std::io::Error::other(e)))??;
        }
        for id in ids {
            self.forget(*id);
            self.remove_file(*id)?;
        }
        Ok(())
    }

    /// Permanently delete a chunk. Only the garbage collector and failed
    /// uploads call this, after making sure no metadata refers to the chunk.
    /// Returns whether it existed.
    pub fn remove(&self, id: ChunkId) -> Result<bool, ChunkError> {
        let packed = self.in_pack(id)?.is_some();
        if packed {
            self.remove_all(&[id])?;
        }
        Ok(packed || self.remove_file(id)?)
    }

    fn remove_file(&self, id: ChunkId) -> Result<bool, ChunkError> {
        let path = self.chunk_path(id);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(ChunkError::io(&path, e)),
        }
        self.forget(id);
        if let Some(parent) = path.parent() {
            sync_dir(parent)?;
        }
        Ok(true)
    }

    /// Move a chunk aside into `quarantine/corrupt/` (never deletes). Returns
    /// the new path.
    pub fn quarantine(&self, id: ChunkId, reason: &str) -> Result<PathBuf, ChunkError> {
        let packed = self.in_pack(id)?;
        let src = self.chunk_path(id);
        if packed.is_none() && !src.is_file() {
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
        if let Some((pack, place)) = packed {
            // Keep a copy of the damaged record, then take it out of the pack.
            pack.copy_out(place, self.block_size, &dst)?;
            sync_dir(&qdir)?;
            self.remove_all(&[id])?;
        } else {
            fs::rename(&src, &dst).map_err(|e| ChunkError::io(&dst, e))?;
            self.forget(id);
            sync_dir(&qdir)?;
            if let Some(parent) = src.parent() {
                sync_dir(parent)?;
            }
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
