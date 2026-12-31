//! Raft log storage on Noglobe segment files (storage-format.md §4).
//!
//! ```text
//! {dir}/
//!   {first_index:020}.seg   segment: 32-byte header, then framed records
//!   {first_index:020}.data  purged segment that may hold payloads (payloads.rs)
//!   vote                    postcard(Vote) ‖ crc32c, replaced atomically
//!   purged                  postcard(LogId) ‖ crc32c, replaced atomically
//!   start                   u64 index of the first entry appended into an
//!                           empty log ‖ crc32c (lets recovery detect a lost
//!                           leading segment when that index is not 0)
//!   flushed                 postcard(Flushed) ‖ crc32c: how far the last
//!                           segment had been flushed, noted when no writes
//!                           come for a while
//! ```
//!
//! Segment header: magic `NOGLOBLG` (8) ‖ version u16 ‖ reserved (6) ‖
//! first_index u64 ‖ mark u32 ‖ crc32c of bytes [0, 28) u32.
//!
//! Record: mark u32 ‖ len u32 ‖ synced u32 ‖ crc32c of the payload u32 ‖
//! crc32c of the 16 bytes before u32 ‖ postcard(Entry). `mark` is random for
//! each segment. `synced` says up to which offset of the segment everything
//! had been flushed when the record was written.
//!
//! Records are written into space that was filled with zeros in advance:
//! flushing an append to a file means a commit of the file system's journal,
//! which costs several times as much as flushing the record itself. The end of
//! the log is therefore not the end of the file but the first zero record.
//! While batches are large, records are simply appended ([`Ahead`]).
//!
//! Version 1 had records of u32 len ‖ u32 crc32c ‖ payload that end with the
//! file. Such segments are read, but not appended to.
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
//! * After a power failure any part of the last, unacknowledged write may be
//!   missing. Recovery ends the log at the first damaged record of the
//!   **last** segment, unless a later record proves (`synced`) that the damaged
//!   one had been flushed. That, and any other damage, is reported as
//!   corruption; nothing is guessed.
//! * A disk writes a sector completely or not at all, and where a record goes
//!   there were zeros. So a write that was cut short leaves zeros in at least
//!   one sector. A damaged record without any was written completely: that is
//!   corruption as well ([`written_completely`], ADR-030).
//! * No later record speaks for the last write. If no other follows within
//!   [`QUIET`], the IO thread notes in `flushed` how far the segment is flushed,
//!   and a log that ends before that place is corrupt as well. Truncation
//!   removes the note before it shortens the log. Only when a whole sector of
//!   a write in the last moment before a crash turns into zeros, it can still
//!   be mistaken for one that was cut short.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::ops::RangeBounds;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};

use noglobe_disk::direct::{self, Ahead, Buffer};
use openraft::storage::{IOFlushed, LogState, RaftLogReader, RaftLogStorage};
use openraft::{OptionalSend, RaftTypeConfig};

use crate::codec::{self, MAX_RECORD_LEN, RECORD_HEADER_LEN, invalid};
use crate::payloads::{self, PayloadRef, Payloads};
use crate::types::{Entry, LogId, TypeConfig, Vote};

const SEG_MAGIC: &[u8; 8] = b"NOGLOBLG";
const SEG_VERSION: u16 = 2;
/// Length of a record header since version 2.
const HEADER: usize = 20;
/// The least that a disk writes completely or not at all. Larger sectors
/// consist of several of these.
const SECTOR: u64 = 512;
/// Space prepared at a time: as much as is in use, within these limits.
const PREPARE: std::ops::RangeInclusive<u64> = 256 * 1024..=4 * 1024 * 1024;
/// Mean size of a batch from which on no space is prepared.
const LARGE_BATCH: usize = 48 * 1024;
const SEG_HEADER_LEN: u64 = 32;
const VOTE_FILE: &str = "vote";
const PURGED_FILE: &str = "purged";
const START_FILE: &str = "start";
const FLUSHED_FILE: &str = "flushed";
/// Without a write for this long, it is noted how far the log is flushed.
const QUIET: std::time::Duration = std::time::Duration::from_secs(1);
pub const DEFAULT_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
struct Segment {
    path: PathBuf,
    file: Arc<SegmentFile>,
    len: u64,
    last_index: Option<u64>,
    /// Of version 1 if absent.
    mark: Option<u32>,
}

/// What the IO thread knows about a segment. The other fields change only
/// while that thread has nothing to do ([`Inner::drain`]).
#[derive(Debug)]
struct SegmentFile {
    /// First index and mark. Segments of version 1 are not written to.
    id: (u64, Option<u32>),
    file: File,
    direct: Option<File>,
    /// Everything before this offset is flushed.
    synced: AtomicU64,
    /// Everything from the end of the log to this offset is zero.
    prepared: AtomicU64,
    /// Nothing is prepared beyond this offset.
    limit: u64,
}

#[derive(Debug, Clone, Copy)]
struct Loc {
    seg: u64,
    offset: u64,
    len: u32,
    log_id: LogId,
    /// Position, length and CRC of a payload that may stay here.
    payload: Option<(u32, u32, u32)>,
}

/// Contents of [`FLUSHED_FILE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Flushed {
    first: u64,
    mark: u32,
    /// Everything in that segment before this offset had been flushed.
    offset: u64,
}

/// One framed record queued for the IO thread.
struct PendingWrite {
    file: Arc<SegmentFile>,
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
    /// The same, and remove the note of what is flushed. There is no new one
    /// before the next write.
    Forget(mpsc::Sender<io::Result<()>>),
}

impl std::fmt::Debug for IoReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Write { writes, .. } => write!(f, "IoReq::Write({} records)", writes.len()),
            Self::Barrier(_) => f.write_str("IoReq::Barrier"),
            Self::Forget(_) => f.write_str("IoReq::Forget"),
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
    /// As found when the log was opened.
    flushed: Option<Flushed>,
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

pub(crate) fn seg_name(first: u64) -> String {
    format!("{first:020}.seg")
}

/// Name of a purged segment, kept for the payloads in it (payloads.rs).
pub(crate) fn data_name(first: u64) -> String {
    format!("{first:020}.data")
}

/// Call `f` with position, bytes and contents of every entry of a purged segment.
pub(crate) fn for_each_entry(
    path: &Path,
    mut f: impl FnMut(u64, &[u8], Entry) -> io::Result<()>,
) -> io::Result<()> {
    let data = fs::read(path)?;
    let bad = |at: usize| invalid(format!("{} is damaged at offset {at}", path.display()));
    let (_, mark) = decode_header(&data).map_err(|_| bad(0))?;
    let start = mark.map_or(RECORD_HEADER_LEN, |_| HEADER);
    let mut at = SEG_HEADER_LEN as usize;
    while let Some(h) = data.get(at..at + start) {
        let parsed = match mark {
            None => Some((u32_at(h, 0), u32_at(h, 4))),
            Some(_) if h.iter().all(|b| *b == 0) => return Ok(()),
            Some(m) => parse_record(h, m).map(|(_, len, crc)| (len, crc)),
        };
        let (len, crc) = parsed.ok_or_else(|| bad(at))?;
        let from = at + start;
        let encoded = data.get(from..from + len as usize).ok_or_else(|| bad(at))?;
        if crc32c::crc32c(encoded) != crc {
            return Err(bad(at));
        }
        f(from as u64, encoded, codec::decode(encoded)?)?;
        at = from + len as usize;
    }
    Ok(())
}

fn encode_header(first: u64, mark: u32) -> [u8; SEG_HEADER_LEN as usize] {
    let mut h = [0u8; SEG_HEADER_LEN as usize];
    h[0..8].copy_from_slice(SEG_MAGIC);
    h[8..10].copy_from_slice(&SEG_VERSION.to_le_bytes());
    h[16..24].copy_from_slice(&first.to_le_bytes());
    h[24..28].copy_from_slice(&mark.to_le_bytes());
    let crc = crc32c::crc32c(&h[..28]);
    h[28..32].copy_from_slice(&crc.to_le_bytes());
    h
}

/// First index and mark.
fn decode_header(h: &[u8]) -> Result<(u64, Option<u32>), String> {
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
    let mark = match version {
        1 => None,
        SEG_VERSION => Some(u32_at(h, 24)),
        _ => return Err(format!("unsupported segment version {version}")),
    };
    let mut b = [0u8; 8];
    b.copy_from_slice(&h[16..24]);
    Ok((u64::from_le_bytes(b), mark))
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// Frame `payload`; [`stamp`] completes the header when it is written.
fn frame(payload: &[u8], mark: u32) -> io::Result<Vec<u8>> {
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|&l| l <= MAX_RECORD_LEN)
        .ok_or_else(|| invalid("record too large"))?;
    let mut out = Vec::with_capacity(HEADER + payload.len());
    for v in [mark, len, 0, crc32c::crc32c(payload), 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(payload);
    Ok(out)
}

fn stamp(record: &mut [u8], synced: u64) {
    let synced = u32::try_from(synced).unwrap_or(u32::MAX);
    record[8..12].copy_from_slice(&synced.to_le_bytes());
    let crc = crc32c::crc32c(&record[..16]);
    record[16..20].copy_from_slice(&crc.to_le_bytes());
}

/// `synced`, length and CRC of the payload, if `h` begins with a sound header.
fn parse_record(h: &[u8], mark: u32) -> Option<(u32, u32, u32)> {
    let h = h.get(..HEADER)?;
    let sound = u32_at(h, 0) == mark && u32_at(h, 16) == crc32c::crc32c(&h[..16]);
    (sound && u32_at(h, 4) <= MAX_RECORD_LEN).then(|| (u32_at(h, 8), u32_at(h, 4), u32_at(h, 12)))
}

/// Does a record in `rest`, which begins at `offset`, prove that something at
/// `offset` had been flushed?
fn proves_flushed(rest: &[u8], mark: u32, offset: u64) -> bool {
    let first = mark.to_le_bytes();
    (0..rest.len().saturating_sub(HEADER - 1))
        .filter(|&i| rest[i] == first[0] && rest[i..i + 4] == first)
        .filter_map(|i| parse_record(&rest[i..], mark))
        .any(|(synced, ..)| u64::from(synced) > offset)
}

/// Was the damaged record at the start of `rest`, which begins at `offset`,
/// written completely? The space was zero before, so every sector that a crash
/// kept from being written still is. A sector of a sound record may also hold
/// nothing but zeros, therefore `false` proves nothing.
fn written_completely(rest: &[u8], mark: u32, offset: u64) -> bool {
    let Some(header) = rest.get(..HEADER) else {
        return false;
    };
    let len = match parse_record(header, mark) {
        Some((_, len, _)) => HEADER + len as usize,
        // No field of a header is zero, but for a rare checksum. A changed bit
        // in space that was never used is no record.
        None if (0..HEADER).step_by(4).all(|i| u32_at(header, i) != 0) => HEADER,
        None => return false,
    };
    let Some(mut record) = rest.get(..len) else {
        return false;
    };
    let mut at = offset;
    while !record.is_empty() {
        let n = usize::try_from(SECTOR - at % SECTOR).unwrap_or(1);
        let (sector, more) = record.split_at(n.min(record.len()));
        if sector.iter().all(|b| *b == 0) {
            return false;
        }
        at += sector.len() as u64;
        record = more;
    }
    true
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
        // Only an additional proof: without it the log is as good as before.
        let flushed = read_small(&dir, FLUSHED_FILE)
            .and_then(|b| b.map(|b| codec::decode::<Flushed>(&b)).transpose())
            .unwrap_or_else(|e| {
                tracing::warn!(dir = %dir.display(), error = %e, "ignoring the unreadable note of what is flushed");
                None
            });
        let mut inner = Inner {
            dir: dir.clone(),
            segment_bytes,
            segments: BTreeMap::new(),
            index: BTreeMap::new(),
            last_purged,
            start,
            vote,
            flushed,
            io_tx,
            pending,
        };
        let count = names.len();
        for (i, (first, path)) in names.into_iter().enumerate() {
            inner.load_segment(first, path, i + 1 == count)?;
        }
        let note = Note {
            dir,
            noted: flushed,
            last: inner.segments.last_key_value().map(|(_, s)| s.file.clone()),
        };
        std::thread::Builder::new()
            .name("noglobe-raft-log-io".into())
            .spawn(move || io_loop(io_rx, io_pending, note))?;
        Ok(Self {
            inner: Arc::new(Mutex::new(inner)),
        })
    }
}

impl LogStore {
    /// Where the payloads of these entries are, as far as they may stay there.
    pub fn places(&self, entries: &[Entry]) -> io::Result<Vec<Option<PayloadRef>>> {
        let inner = lock(&self.inner)?;
        Ok(entries.iter().map(|e| inner.place(e.log_id)).collect())
    }

    /// Reads those payloads.
    pub fn payloads(&self) -> io::Result<Payloads> {
        Ok(Payloads::new(lock(&self.inner)?.dir.clone()))
    }

    /// Bytes of all retained segments.
    pub fn bytes(&self) -> io::Result<u64> {
        Ok(lock(&self.inner)?.segments.values().map(|s| s.len).sum())
    }
}

/// Position, length and CRC of the payload in an encoded entry.
fn stays(entry: &Entry, encoded: &[u8]) -> Option<(u32, u32, u32)> {
    let (at, len) = payloads::position(entry, encoded)?;
    let bytes = encoded.get(at as usize..at as usize + len as usize)?;
    Some((at, len, crc32c::crc32c(bytes)))
}

impl Inner {
    /// Only a payload that is flushed: a quorum of others may have committed an
    /// entry that this node has not stored yet.
    fn place(&self, id: LogId) -> Option<PayloadRef> {
        let loc = self.index.get(&id.index).filter(|l| l.log_id == id)?;
        let (at, len, crc32c) = loc.payload?;
        let seg = self.segments.get(&loc.seg)?;
        let start = loc.offset + seg.mark.map_or(RECORD_HEADER_LEN, |_| HEADER) as u64;
        if seg.file.synced.load(Relaxed) < start + u64::from(loc.len) {
            return None;
        }
        Some(PayloadRef {
            segment: loc.seg,
            offset: start + u64::from(at),
            len,
            crc32c,
        })
    }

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
            && decode_header(&header).is_ok_and(|(f, _)| f == first);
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

        let (_, mark) = decode_header(&header).map_err(corrupt)?;
        let frame_len = mark.map_or(RECORD_HEADER_LEN, |_| HEADER) as u64;
        let mut offset = SEG_HEADER_LEN;
        let mut last_index = None;
        let mut torn_at = None;
        while offset < file_len {
            let remaining = file_len - offset;
            if remaining < frame_len {
                torn_at = Some(offset);
                break;
            }
            let mut rh = [0u8; HEADER];
            let rh = &mut rh[..usize::try_from(frame_len).unwrap_or(HEADER)];
            file.read_exact_at(rh, offset)?;
            let parsed = match mark {
                None => Some((u32_at(rh, 0), u32_at(rh, 4))),
                Some(m) => parse_record(rh, m).map(|(_, len, crc)| (len, crc)),
            };
            let Some((len, crc)) = parsed else {
                torn_at = Some(offset);
                break;
            };
            let end = offset + frame_len + u64::from(len);
            if len > MAX_RECORD_LEN || end > file_len {
                torn_at = Some(offset);
                break;
            }
            let mut payload = vec![0u8; len as usize];
            file.read_exact_at(&mut payload, offset + frame_len)?;
            if crc32c::crc32c(&payload) != crc {
                if end == file_len || mark.is_some() {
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
                        payload: stays(&entry, &payload),
                    },
                );
            }
            last_index = Some(idx);
            offset = end;
        }
        let len = torn_at.unwrap_or(file_len);
        if is_last
            && let Some(f) = self.flushed
            && (f.first, Some(f.mark)) == (first, mark)
            && len < f.offset
        {
            return Err(corrupt(format!(
                "the log ends at offset {len}, although it had been flushed up to {}",
                f.offset
            )));
        }
        let mut rest = vec![0; usize::try_from(file_len - len).map_err(io::Error::other)?];
        file.read_exact_at(&mut rest, len)?;
        let mut prepared = file_len;
        // The unused rest of the segment is not damage.
        let unused = mark.is_some() && rest.iter().all(|b| *b == 0);
        if let Some(at) = torn_at.filter(|_| !unused) {
            if !is_last {
                return Err(corrupt(format!(
                    "damaged record at offset {at} in a non-final segment"
                )));
            }
            if mark.is_some_and(|m| proves_flushed(&rest, m, at)) {
                return Err(corrupt(format!(
                    "record at offset {at} is damaged, although it had been flushed"
                )));
            }
            if mark.is_some_and(|m| written_completely(&rest, m, at)) {
                return Err(corrupt(format!(
                    "record at offset {at} is damaged, and not by a write that was cut short"
                )));
            }
            tracing::warn!(path = %path.display(), offset = at, "truncating torn tail of raft log");
            file.set_len(at)?;
            prepared = at;
        }
        if is_last {
            // What was just read may never have been flushed.
            file.sync_all()?;
        }
        self.segments.insert(
            first,
            Segment {
                file: Arc::new(SegmentFile {
                    id: (first, mark),
                    direct: direct::open(&path),
                    file,
                    synced: AtomicU64::new(len),
                    prepared: AtomicU64::new(prepared),
                    limit: self.segment_bytes,
                }),
                path,
                len,
                last_index,
                mark,
            },
        );
        Ok(())
    }

    /// Wait until every queued record is written and fsynced.
    fn drain(&self) -> io::Result<()> {
        self.ask(IoReq::Barrier)
    }

    fn ask(&self, req: fn(mpsc::Sender<io::Result<()>>) -> IoReq) -> io::Result<()> {
        let (tx, rx) = mpsc::channel();
        self.io_tx
            .send(req(tx))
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
        if let Some((_, s)) = self.segments.last_key_value()
            && s.mark.is_some()
        {
            // Give back what was prepared and not needed.
            s.file.file.set_len(s.len)?;
            s.file.prepared.store(s.len, Relaxed);
        }
        let mut mark = [0; 4];
        getrandom::fill(&mut mark).map_err(|e| io::Error::other(e.to_string()))?;
        // Never zero, which is what unused space looks like.
        let mark = u32::from_le_bytes(mark) | 1;
        let path = self.dir.join(seg_name(first));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all_at(&encode_header(first, mark), 0)?;
        file.sync_all()?;
        sync_dir(&self.dir)?;
        self.segments.insert(
            first,
            Segment {
                file: Arc::new(SegmentFile {
                    id: (first, Some(mark)),
                    direct: direct::open(&path),
                    file,
                    synced: AtomicU64::new(SEG_HEADER_LEN),
                    prepared: AtomicU64::new(SEG_HEADER_LEN),
                    limit: self.segment_bytes,
                }),
                path,
                len: SEG_HEADER_LEN,
                last_index: None,
                mark: Some(mark),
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
        let payload = codec::encode(entry)?;
        let size = (HEADER + payload.len()) as u64;
        let needs_new = match self.segments.last_key_value() {
            None => true,
            Some((_, s)) => {
                s.mark.is_none()
                    || s.len + size > self.segment_bytes && s.last_index.is_some()
                    || s.last_index.is_some_and(|l| l + 1 != idx)
                    || s.last_index.is_none() && s.len > SEG_HEADER_LEN
            }
        };
        let empty_seg_mismatch = self
            .segments
            .last_key_value()
            .is_some_and(|(f, s)| s.last_index.is_none() && (*f != idx || s.mark.is_none()));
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
        let len = u32::try_from(payload.len()).map_err(|_| invalid("record too large"))?;
        let record = Arc::new(frame(&payload, seg.mark.unwrap_or_default())?);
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
                payload: stays(entry, &payload),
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
            return codec::decode(&record[HEADER..]);
        }
        let seg = self
            .segments
            .get(&loc.seg)
            .ok_or_else(|| io::Error::other("segment vanished"))?;
        let start = seg.mark.map_or(RECORD_HEADER_LEN, |_| HEADER);
        let mut buf = vec![0u8; start + loc.len as usize];
        seg.file.file.read_exact_at(&mut buf, loc.offset)?;
        let (h, payload) = buf.split_at(start);
        let header = match seg.mark {
            None => Some((u32_at(h, 0), u32_at(h, 4))),
            Some(m) => parse_record(h, m).map(|(_, len, crc)| (len, crc)),
        };
        if header != Some((loc.len, crc32c::crc32c(payload))) {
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
        // Before the log gets shorter than the note says.
        self.ask(IoReq::Forget)?;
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
            seg.file.file.set_len(cut.offset)?;
            seg.file.file.sync_all()?;
            seg.file.prepared.store(cut.offset, Relaxed);
            seg.file.synced.store(cut.offset, Relaxed);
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
        // Set aside segments (other than the last) whose entries are all purged.
        // They may hold payloads.
        let firsts: Vec<u64> = self.segments.keys().copied().collect();
        for w in firsts.windows(2) {
            if w[1] <= log_id.index + 1
                && let Some(s) = self.segments.remove(&w[0])
            {
                fs::rename(&s.path, self.dir.join(data_name(w[0])))?;
            }
        }
        sync_dir(&self.dir)
    }
}

/// Writes runs of records that follow each other in a segment.
#[derive(Default)]
struct RunWriter {
    joined: Vec<u8>,
    zeros: Option<Buffer>,
    /// Is space prepared at present?
    ahead: bool,
}

impl RunWriter {
    /// Longest run that is still extended.
    const JOIN: usize = 1024 * 1024;

    /// Write a run from the start of `writes`; returns the rest of them.
    fn write<'a>(&mut self, writes: &'a [&PendingWrite]) -> io::Result<&'a [&'a PendingWrite]> {
        let Some(first) = writes.first() else {
            return Ok(writes);
        };
        let s = &first.file;
        let synced = s.synced.load(Relaxed);
        self.joined.clear();
        let mut n = 0;
        while let Some(w) = writes.get(n)
            && Arc::ptr_eq(&w.file, s)
            && w.offset == first.offset + self.joined.len() as u64
            && self.joined.len() < Self::JOIN
        {
            let at = self.joined.len();
            self.joined.extend_from_slice(&w.record);
            stamp(&mut self.joined[at..], synced);
            n += 1;
        }
        s.file.write_all_at(&self.joined, first.offset)?;
        self.prepare(s, first.offset + self.joined.len() as u64)?;
        Ok(&writes[n..])
    }

    /// If the space filled with zeros is used up at `end`, prepare more. The
    /// flush that follows makes both durable.
    fn prepare(&mut self, s: &SegmentFile, end: u64) -> io::Result<()> {
        if end <= s.prepared.load(Relaxed) {
            return Ok(());
        }
        if !self.ahead {
            s.prepared.store(end, Relaxed);
            return Ok(());
        }
        let more = end.clamp(*PREPARE.start(), *PREPARE.end());
        let to = (end + more).next_multiple_of(direct::PAGE as u64);
        let to = to.min(s.limit).max(end);
        let zeros = self.zeros.get_or_insert_with(|| {
            let mut b = Buffer::new(256 * 1024);
            while b.room() > 0 {
                b.push(&[0; 4096]);
            }
            b
        });
        let mut at = end;
        while at < to {
            // To the next page boundary first, then whole buffers.
            let page = at.next_multiple_of(direct::PAGE as u64);
            let n = if page > at { page - at } else { to - at };
            let n = n.min(to - at).min(zeros.len() as u64);
            let part = &zeros[..usize::try_from(n).unwrap_or(0)];
            direct::write(&s.file, s.direct.as_ref(), &[part], at)?;
            at += n;
        }
        s.prepared.store(to, Relaxed);
        Ok(())
    }
}

/// Keeps [`FLUSHED_FILE`].
struct Note {
    dir: PathBuf,
    noted: Option<Flushed>,
    /// The segment written to last, until it is noted how far it is flushed.
    last: Option<Arc<SegmentFile>>,
}

impl Note {
    /// The next request. When none comes for a while, make the note first.
    fn next(&mut self, rx: &mpsc::Receiver<IoReq>) -> Option<IoReq> {
        if self.last.is_some() {
            match rx.recv_timeout(QUIET) {
                Ok(req) => return Some(req),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => self.make(),
            }
        }
        rx.recv().ok()
    }

    fn make(&mut self) {
        let Some(s) = self.last.take() else { return };
        let (first, Some(mark)) = s.id else { return };
        let offset = s.synced.load(Relaxed);
        let now = Flushed {
            first,
            mark,
            offset,
        };
        if self.noted == Some(now) {
            return;
        }
        let written = codec::encode(&now).and_then(|b| {
            noglobe_disk::fsutil::write_atomic(&self.dir, FLUSHED_FILE, &codec::with_crc(&b))
                .map_err(disk_err)
        });
        match written {
            Ok(()) => self.noted = Some(now),
            // The records themselves are safe. The next pause tries again.
            Err(e) => {
                tracing::warn!(dir = %self.dir.display(), error = %e, "cannot note how far the raft log is flushed");
            }
        }
    }

    fn forget(&mut self) -> io::Result<()> {
        self.last = None;
        self.noted = None;
        match fs::remove_file(self.dir.join(FLUSHED_FILE)) {
            Ok(()) => sync_dir(&self.dir),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// The log IO thread: write queued records in order, one flush per batch.
fn io_loop(rx: mpsc::Receiver<IoReq>, pending: Pending, mut note: Note) {
    let mut runs = RunWriter::default();
    let mut ahead = Ahead::new(LARGE_BATCH);
    while let Some(first) = note.next(&rx) {
        let mut batch = vec![first];
        while let Ok(more) = rx.try_recv() {
            batch.push(more);
        }
        let writes: Vec<&PendingWrite> = batch
            .iter()
            .flat_map(|req| match req {
                IoReq::Write { writes, .. } => &writes[..],
                IoReq::Barrier(_) | IoReq::Forget(_) => &[],
            })
            .collect();
        runs.ahead = ahead.worthwhile(writes.iter().map(|w| w.record.len()).sum());
        let mut write = || {
            let mut rest = &writes[..];
            while !rest.is_empty() {
                rest = runs.write(rest)?;
            }
            // For each file, the last write tells how far it is flushed now.
            for (i, w) in writes.iter().enumerate() {
                let next = writes.get(i + 1);
                if next.is_none_or(|n| !Arc::ptr_eq(&n.file, &w.file)) {
                    w.file.file.sync_data()?;
                    let end = w.offset + w.record.len() as u64;
                    w.file.synced.store(end, Relaxed);
                }
            }
            Ok(())
        };
        let failure: Option<(io::ErrorKind, String)> =
            write().err().map(|e: io::Error| (e.kind(), e.to_string()));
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
        if let Some(w) = writes.last() {
            note.last = Some(w.file.clone());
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
                // Whoever asks holds the lock of the log and waits: no write
                // of this batch comes after it.
                IoReq::Forget(tx) => {
                    let _ = tx.send(result().and_then(|()| note.forget()));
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
