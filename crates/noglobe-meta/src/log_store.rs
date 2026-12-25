//! Raft log storage on Noglobe segment files (storage-format.md §4).
//!
//! ```text
//! {dir}/
//!   {first_index:020}.seg   segment: 32-byte header, then framed records
//!                           (u32 len ‖ u32 crc32c ‖ postcard(Entry))
//!   vote                    postcard(Vote) ‖ crc32c, replaced atomically
//!   purged                  postcard(LogId) ‖ crc32c, replaced atomically
//!   start                   u64 index of the first entry appended into an
//!                           empty log ‖ crc32c (lets recovery detect a lost
//!                           leading segment when that index is not 0)
//! ```
//!
//! Segment header: magic `NOGLOBLG` (8) ‖ version u16 ‖ reserved (6) ‖
//! first_index u64 ‖ reserved (4) ‖ crc32c of bytes [0, 28) u32.
//!
//! Correctness (OpenRaft `RaftLogStorage` contract):
//! * Every mutation runs under one mutex, in call order. `append` does no
//!   file IO: it reserves file offsets, keeps the encoded records in an
//!   in-memory *pending* map (so they are readable at once, as OpenRaft
//!   requires) and queues them for the IO thread. The IO thread drains its
//!   queue, writes every record in order, fsyncs once, and only then fires
//!   the flush callbacks (group commit). Keeping IO off the Raft core task
//!   matters: on some platforms (macOS `F_FULLFSYNC`) a write to a file
//!   blocks while that file is being flushed.
//! * `save_vote`, `truncate_after`, `purge` and segment rotation first wait
//!   on an IO *barrier* (all queued records written and fsynced), so no later
//!   write becomes durable before an earlier one.
//! * Recovery truncates only a torn tail of the **last** segment (a final
//!   record that is incomplete or fails its CRC with nothing after it). Any
//!   other damage is reported as corruption; nothing is guessed.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::ops::RangeBounds;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};

use openraft::storage::{IOFlushed, LogState, RaftLogReader, RaftLogStorage};
use openraft::{OptionalSend, RaftTypeConfig};

use crate::codec::{self, MAX_RECORD_LEN, RECORD_HEADER_LEN, invalid};
use crate::types::{Entry, LogId, TypeConfig, Vote};

const SEG_MAGIC: &[u8; 8] = b"NOGLOBLG";
const SEG_VERSION: u16 = 1;
const SEG_HEADER_LEN: u64 = 32;
const VOTE_FILE: &str = "vote";
const PURGED_FILE: &str = "purged";
const START_FILE: &str = "start";
pub const DEFAULT_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
struct Segment {
    path: PathBuf,
    file: Arc<File>,
    len: u64,
    last_index: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct Loc {
    seg: u64,
    offset: u64,
    len: u32,
    log_id: LogId,
}

/// One framed record queued for the IO thread.
struct PendingWrite {
    file: Arc<File>,
    offset: u64,
    index: u64,
    record: Arc<Vec<u8>>,
}

enum IoReq {
    /// Write the records; fire `callback` once they are written and fsynced.
    Write {
        writes: Vec<PendingWrite>,
        callback: Option<IOFlushed<TypeConfig>>,
    },
    /// Reply once everything queued before it is written and fsynced.
    Barrier(mpsc::Sender<io::Result<()>>),
}

impl std::fmt::Debug for IoReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Write { writes, .. } => write!(f, "IoReq::Write({} records)", writes.len()),
            Self::Barrier(_) => f.write_str("IoReq::Barrier"),
        }
    }
}

/// Encoded records not yet written to their segment, by log index.
type Pending = Arc<Mutex<BTreeMap<u64, Arc<Vec<u8>>>>>;

#[derive(Debug)]
struct Inner {
    dir: PathBuf,
    segment_bytes: u64,
    /// Keyed by the segment's first index.
    segments: BTreeMap<u64, Segment>,
    index: BTreeMap<u64, Loc>,
    last_purged: Option<LogId>,
    /// Index of the first entry appended into an empty log (persisted).
    start: Option<u64>,
    vote: Option<Vote>,
    io_tx: mpsc::Sender<IoReq>,
    pending: Pending,
}

/// Raft log store. Cloning yields another handle to the same log (used as
/// the log reader).
#[derive(Debug, Clone)]
pub struct LogStore {
    inner: Arc<Mutex<Inner>>,
}

fn lock(m: &Mutex<Inner>) -> io::Result<MutexGuard<'_, Inner>> {
    m.lock()
        .map_err(|_| io::Error::other("log store mutex poisoned"))
}

fn disk_err(e: noglobe_disk::DiskError) -> io::Error {
    io::Error::other(e.to_string())
}

fn seg_name(first: u64) -> String {
    format!("{first:020}.seg")
}

fn encode_header(first: u64) -> [u8; SEG_HEADER_LEN as usize] {
    let mut h = [0u8; SEG_HEADER_LEN as usize];
    h[0..8].copy_from_slice(SEG_MAGIC);
    h[8..10].copy_from_slice(&SEG_VERSION.to_le_bytes());
    h[16..24].copy_from_slice(&first.to_le_bytes());
    let crc = crc32c::crc32c(&h[..28]);
    h[28..32].copy_from_slice(&crc.to_le_bytes());
    h
}

fn decode_header(h: &[u8]) -> Result<u64, String> {
    if h.len() < SEG_HEADER_LEN as usize {
        return Err("short header".into());
    }
    let crc = u32::from_le_bytes([h[28], h[29], h[30], h[31]]);
    if crc != crc32c::crc32c(&h[..28]) {
        return Err("header checksum mismatch".into());
    }
    if &h[0..8] != SEG_MAGIC {
        return Err("bad magic".into());
    }
    let version = u16::from_le_bytes([h[8], h[9]]);
    if version != SEG_VERSION {
        return Err(format!("unsupported segment version {version}"));
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&h[16..24]);
    Ok(u64::from_le_bytes(b))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    noglobe_disk::fsutil::sync_dir(dir).map_err(disk_err)
}

fn read_small(dir: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    match fs::read(dir.join(name)) {
        Ok(b) => Ok(Some(codec::check_crc(&b)?.to_vec())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl LogStore {
    /// Open (or create) the log in `dir`, recovering from a torn tail.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open_with(dir, DEFAULT_SEGMENT_BYTES)
    }

    pub fn open_with(dir: impl Into<PathBuf>, segment_bytes: u64) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let vote = read_small(&dir, VOTE_FILE)?
            .map(|b| codec::decode::<Vote>(&b))
            .transpose()?;
        let last_purged = read_small(&dir, PURGED_FILE)?
            .map(|b| codec::decode::<LogId>(&b))
            .transpose()?;
        let start = read_small(&dir, START_FILE)?
            .map(|b| codec::decode::<u64>(&b))
            .transpose()?;

        let mut names: Vec<(u64, PathBuf)> = Vec::new();
        for e in fs::read_dir(&dir)? {
            let p = e?.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(stem) = name.strip_suffix(".seg") {
                let first = stem
                    .parse::<u64>()
                    .map_err(|_| invalid(format!("bad segment name {name}")))?;
                names.push((first, p));
            }
        }
        names.sort();

        let (io_tx, io_rx) = mpsc::channel();
        let pending: Pending = Arc::default();
        let io_pending = pending.clone();
        std::thread::Builder::new()
            .name("noglobe-raft-log-io".into())
            .spawn(move || io_loop(io_rx, io_pending))?;
        let mut inner = Inner {
            dir: dir.clone(),
            segment_bytes,
            segments: BTreeMap::new(),
            index: BTreeMap::new(),
            last_purged,
            start,
            vote,
            io_tx,
            pending,
        };
        let count = names.len();
        for (i, (first, path)) in names.into_iter().enumerate() {
            inner.load_segment(first, path, i + 1 == count)?;
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(inner)),
        })
    }
}

impl LogStore {
    /// Bytes of all retained segments.
    pub fn bytes(&self) -> io::Result<u64> {
        Ok(lock(&self.inner)?.segments.values().map(|s| s.len).sum())
    }
}

impl Inner {
    fn expected_next(&self) -> u64 {
        match (self.index.last_key_value(), self.last_purged) {
            (Some((i, _)), _) => i + 1,
            (None, Some(p)) => p.index + 1,
            (None, None) => 0,
        }
    }

    /// Where the first retained entry must start when the index is empty:
    /// the persisted start marker if it lies beyond the purge point.
    fn expected_first(&self) -> u64 {
        let after_purge = self.last_purged.map_or(0, |p| p.index + 1);
        self.start
            .filter(|&s| s >= after_purge)
            .unwrap_or(after_purge)
    }

    fn load_segment(&mut self, first: u64, path: PathBuf, is_last: bool) -> io::Result<()> {
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        let file_len = file.metadata()?.len();
        let corrupt = |why: String| {
            invalid(format!(
                "raft log segment {} corrupt: {why}",
                path.display()
            ))
        };
        let mut header = [0u8; SEG_HEADER_LEN as usize];
        let header_ok = file_len >= SEG_HEADER_LEN
            && file.read_exact_at(&mut header, 0).is_ok()
            && decode_header(&header).map(|f| f == first).unwrap_or(false);
        if !header_ok {
            if is_last && file_len <= SEG_HEADER_LEN {
                // Crash while creating the segment: it holds no records.
                tracing::warn!(path = %path.display(), "removing incomplete raft log segment");
                drop(file);
                fs::remove_file(&path)?;
                return sync_dir(&self.dir);
            }
            return Err(corrupt("invalid header".into()));
        }

        let mut offset = SEG_HEADER_LEN;
        let mut last_index = None;
        let mut torn_at = None;
        while offset < file_len {
            let remaining = file_len - offset;
            if remaining < RECORD_HEADER_LEN as u64 {
                torn_at = Some(offset);
                break;
            }
            let mut rh = [0u8; RECORD_HEADER_LEN];
            file.read_exact_at(&mut rh, offset)?;
            let (len, crc) = codec::parse_header(&rh);
            let end = offset + RECORD_HEADER_LEN as u64 + u64::from(len);
            if len > MAX_RECORD_LEN || end > file_len {
                torn_at = Some(offset);
                break;
            }
            let mut payload = vec![0u8; len as usize];
            file.read_exact_at(&mut payload, offset + RECORD_HEADER_LEN as u64)?;
            if crc32c::crc32c(&payload) != crc {
                if end == file_len {
                    torn_at = Some(offset);
                    break;
                }
                return Err(corrupt(format!(
                    "record at offset {offset} fails its checksum"
                )));
            }
            let entry: Entry = codec::decode(&payload).map_err(|e| corrupt(e.to_string()))?;
            let idx = entry.log_id.index;
            let expected = last_index.map_or(first, |l: u64| l + 1);
            if idx != expected {
                return Err(corrupt(format!("entry index {idx}, expected {expected}")));
            }
            if self.last_purged.is_none_or(|p| idx > p.index) {
                let next = if self.index.is_empty() {
                    self.expected_first()
                } else {
                    self.expected_next()
                };
                if idx != next {
                    return Err(corrupt(format!("gap in log: entry {idx}, expected {next}")));
                }
                self.index.insert(
                    idx,
                    Loc {
                        seg: first,
                        offset,
                        len,
                        log_id: entry.log_id,
                    },
                );
            }
            last_index = Some(idx);
            offset = end;
        }
        if let Some(at) = torn_at {
            if !is_last {
                return Err(corrupt(format!(
                    "damaged record at offset {at} in a non-final segment"
                )));
            }
            tracing::warn!(path = %path.display(), offset = at, "truncating torn tail of raft log");
            file.set_len(at)?;
            file.sync_all()?;
        }
        let len = torn_at.unwrap_or(file_len);
        self.segments.insert(
            first,
            Segment {
                path,
                file: Arc::new(file),
                len,
                last_index,
            },
        );
        Ok(())
    }

    /// Wait until every queued record is written and fsynced.
    fn drain(&self) -> io::Result<()> {
        let (tx, rx) = mpsc::channel();
        self.io_tx
            .send(IoReq::Barrier(tx))
            .map_err(|_| io::Error::other("log IO thread stopped"))?;
        rx.recv()
            .map_err(|_| io::Error::other("log IO thread stopped"))?
    }

    fn send(
        &self,
        writes: Vec<PendingWrite>,
        callback: Option<IOFlushed<TypeConfig>>,
    ) -> io::Result<()> {
        self.io_tx
            .send(IoReq::Write { writes, callback })
            .map_err(|_| io::Error::other("log IO thread stopped"))
    }

    fn rotate(&mut self, first: u64) -> io::Result<()> {
        self.drain()?;
        let path = self.dir.join(seg_name(first));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all_at(&encode_header(first), 0)?;
        file.sync_all()?;
        sync_dir(&self.dir)?;
        self.segments.insert(
            first,
            Segment {
                path,
                file: Arc::new(file),
                len: SEG_HEADER_LEN,
                last_index: None,
            },
        );
        Ok(())
    }

    /// Reserve space for `entry` and queue its record in `out`. Records
    /// queued for a previous segment are sent before rotating, so a segment
    /// is complete on disk before its successor exists.
    fn append_one(&mut self, entry: &Entry, out: &mut Vec<PendingWrite>) -> io::Result<()> {
        let idx = entry.log_id.index;
        if self.index.is_empty() {
            // The first entry of an empty log may start at any index past the
            // purge point (e.g. after snapshot installation); persist it.
            if self.last_purged.is_some_and(|p| idx <= p.index) {
                return Err(invalid(format!(
                    "append of entry {idx} at or below the purge point"
                )));
            }
            if self.start != Some(idx) {
                let bytes = codec::with_crc(&codec::encode(&idx)?);
                noglobe_disk::fsutil::write_atomic(&self.dir, START_FILE, &bytes)
                    .map_err(disk_err)?;
                self.start = Some(idx);
            }
        } else {
            let next = self.expected_next();
            if idx != next {
                return Err(invalid(format!(
                    "append would leave a hole: entry {idx}, expected {next}"
                )));
            }
        }
        let record = codec::frame(&codec::encode(entry)?)?;
        let needs_new = match self.segments.last_key_value() {
            None => true,
            Some((_, s)) => {
                s.len + record.len() as u64 > self.segment_bytes && s.last_index.is_some()
                    || s.last_index.is_some_and(|l| l + 1 != idx)
                    || s.last_index.is_none() && s.len > SEG_HEADER_LEN
            }
        };
        let empty_seg_mismatch = self
            .segments
            .last_key_value()
            .is_some_and(|(f, s)| s.last_index.is_none() && *f != idx);
        if needs_new || empty_seg_mismatch {
            if empty_seg_mismatch {
                // An empty segment named for a different first index: replace it.
                if let Some((f, s)) = self.segments.pop_last() {
                    drop(s.file);
                    fs::remove_file(&s.path)?;
                    tracing::debug!(first = f, "replaced empty raft log segment");
                }
            }
            if !out.is_empty() {
                self.send(std::mem::take(out), None)?;
            }
            self.rotate(idx)?;
        }
        let Some((&seg_first, seg)) = self.segments.iter_mut().next_back() else {
            return Err(io::Error::other("no active segment"));
        };
        let len = u32::try_from(record.len() - RECORD_HEADER_LEN)
            .map_err(|_| invalid("record too large"))?;
        let record = Arc::new(record);
        out.push(PendingWrite {
            file: seg.file.clone(),
            offset: seg.len,
            index: idx,
            record: record.clone(),
        });
        self.pending
            .lock()
            .map_err(|_| io::Error::other("pending map poisoned"))?
            .insert(idx, record.clone());
        self.index.insert(
            idx,
            Loc {
                seg: seg_first,
                offset: seg.len,
                len,
                log_id: entry.log_id,
            },
        );
        seg.len += record.len() as u64;
        seg.last_index = Some(idx);
        Ok(())
    }

    fn read_entry(&self, loc: &Loc) -> io::Result<Entry> {
        let queued = self
            .pending
            .lock()
            .map_err(|_| io::Error::other("pending map poisoned"))?
            .get(&loc.log_id.index)
            .cloned();
        if let Some(record) = queued {
            return codec::decode(&record[RECORD_HEADER_LEN..]);
        }
        let seg = self
            .segments
            .get(&loc.seg)
            .ok_or_else(|| io::Error::other("segment vanished"))?;
        let mut buf = vec![0u8; RECORD_HEADER_LEN + loc.len as usize];
        seg.file.read_exact_at(&mut buf, loc.offset)?;
        let mut h = [0u8; RECORD_HEADER_LEN];
        h.copy_from_slice(&buf[..RECORD_HEADER_LEN]);
        let (len, crc) = codec::parse_header(&h);
        let payload = &buf[RECORD_HEADER_LEN..];
        if len != loc.len || crc32c::crc32c(payload) != crc {
            return Err(invalid(format!(
                "raft log record {} failed verification on read",
                loc.log_id.index
            )));
        }
        codec::decode(payload)
    }

    fn truncate_from(&mut self, from: u64) -> io::Result<()> {
        let Some((_, cut)) = self.index.range(from..).next().map(|(i, l)| (*i, *l)) else {
            return Ok(());
        };
        self.drain()?;
        // Remove later segments from the end backward (never leaves a hole).
        let later: Vec<u64> = self
            .segments
            .range(cut.seg + 1..)
            .map(|(k, _)| *k)
            .rev()
            .collect();
        for k in later {
            if let Some(s) = self.segments.remove(&k) {
                drop(s.file);
                fs::remove_file(&s.path)?;
            }
        }
        if let Some(seg) = self.segments.get_mut(&cut.seg) {
            seg.file.set_len(cut.offset)?;
            seg.file.sync_all()?;
            seg.len = cut.offset;
            seg.last_index = from.checked_sub(1).filter(|&l| l >= cut.seg);
        }
        sync_dir(&self.dir)?;
        self.index.split_off(&from);
        Ok(())
    }

    fn purge_upto(&mut self, log_id: LogId) -> io::Result<()> {
        self.drain()?;
        let bytes = codec::with_crc(&codec::encode(&log_id)?);
        noglobe_disk::fsutil::write_atomic(&self.dir, PURGED_FILE, &bytes).map_err(disk_err)?;
        self.last_purged = Some(log_id);
        self.index = self.index.split_off(&(log_id.index + 1));
        // Delete segments (other than the last) whose entries are all purged.
        let firsts: Vec<u64> = self.segments.keys().copied().collect();
        for w in firsts.windows(2) {
            if w[1] <= log_id.index + 1
                && let Some(s) = self.segments.remove(&w[0])
            {
                drop(s.file);
                fs::remove_file(&s.path)?;
            }
        }
        sync_dir(&self.dir)
    }
}

/// The log IO thread: write queued records in order, one fsync per batch.
fn io_loop(rx: mpsc::Receiver<IoReq>, pending: Pending) {
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        while let Ok(more) = rx.try_recv() {
            batch.push(more);
        }
        let mut failure: Option<(io::ErrorKind, String)> = None;
        let mut files: Vec<Arc<File>> = Vec::new();
        for req in &batch {
            let IoReq::Write { writes, .. } = req else {
                continue;
            };
            for w in writes {
                if failure.is_some() {
                    break;
                }
                if let Err(e) = w.file.write_all_at(&w.record, w.offset) {
                    failure = Some((e.kind(), e.to_string()));
                }
                if !files.iter().any(|f| Arc::ptr_eq(f, &w.file)) {
                    files.push(w.file.clone());
                }
            }
        }
        if failure.is_none() {
            for f in &files {
                if let Err(e) = f.sync_data() {
                    failure = Some((e.kind(), e.to_string()));
                    break;
                }
            }
        }
        if failure.is_none()
            && let Ok(mut map) = pending.lock()
        {
            // Written records are now readable from their segment. Compare
            // pointers: a truncated index may have been re-appended since.
            for req in &batch {
                let IoReq::Write { writes, .. } = req else {
                    continue;
                };
                for w in writes {
                    if map.get(&w.index).is_some_and(|r| Arc::ptr_eq(r, &w.record)) {
                        map.remove(&w.index);
                    }
                }
            }
        }
        let result = || match &failure {
            None => Ok(()),
            Some((kind, msg)) => Err(io::Error::new(*kind, msg.clone())),
        };
        for req in batch {
            match req {
                IoReq::Write {
                    callback: Some(cb), ..
                } => cb.io_completed(result()),
                IoReq::Write { callback: None, .. } => {}
                IoReq::Barrier(tx) => {
                    let _ = tx.send(result());
                }
            }
        }
    }
}

impl RaftLogReader<TypeConfig> for LogStore {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + std::fmt::Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry>, io::Error> {
        let inner = lock(&self.inner)?;
        inner
            .index
            .range(range)
            .map(|(_, loc)| inner.read_entry(loc))
            .collect()
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        Ok(lock(&self.inner)?.vote)
    }
}

impl RaftLogStorage<TypeConfig> for LogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let inner = lock(&self.inner)?;
        let last = inner
            .index
            .last_key_value()
            .map(|(_, l)| l.log_id)
            .or(inner.last_purged);
        Ok(LogState {
            last_purged_log_id: inner.last_purged,
            last_log_id: last,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote) -> Result<(), io::Error> {
        let mut inner = lock(&self.inner)?;
        inner.drain()?;
        let bytes = codec::with_crc(&codec::encode(vote)?);
        noglobe_disk::fsutil::write_atomic(&inner.dir, VOTE_FILE, &bytes).map_err(disk_err)?;
        inner.vote = Some(*vote);
        Ok(())
    }

    async fn append<I>(
        &mut self,
        entries: I,
        callback: IOFlushed<TypeConfig>,
    ) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = <TypeConfig as RaftTypeConfig>::Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let mut inner = lock(&self.inner)?;
        let mut out = Vec::new();
        for entry in entries {
            inner.append_one(&entry, &mut out)?;
        }
        if out.is_empty() {
            // Nothing new; still ordered behind earlier IO.
            inner.drain()?;
            callback.io_completed(Ok(()));
            return Ok(());
        }
        inner.send(out, Some(callback))
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogId>) -> Result<(), io::Error> {
        let from = last_log_id.map_or(0, |l| l.index + 1);
        lock(&self.inner)?.truncate_from(from)
    }

    async fn purge(&mut self, log_id: LogId) -> Result<(), io::Error> {
        lock(&self.inner)?.purge_upto(log_id)
    }
}
