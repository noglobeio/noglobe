//! Packs: many small chunks in one append-only file (ADR-018).
//!
//! A file for each small chunk costs a create, a link, an unlink and several
//! journal commits. Here one thread for each disk appends whatever has arrived
//! and makes all of it durable with a single flush, so the cost of a flush is
//! shared by everyone who is waiting for it.
//!
//! ```text
//! <disk>/packs/
//!   0000000001.pack    header page, then records at multiples of 4096
//!   index.redb         chunk id → place; can be rebuilt from the packs
//!
//! Pack header (one page):  magic b"NOGLOBPK" ‖ version u16 ‖ zero (6) ‖ number u32 ‖
//!                          zero (4) ‖ salt (16) ‖ zero ‖ crc32c of [0, 60) at 60
//! Record header (160 B):   magic b"NOGLOBPR" ‖ version u16 ‖ flags u16 ‖ block size u32 ‖
//!                          chunk id (16) ‖ object id (16) ‖ intent id (16) ‖ length u64 ‖
//!                          blake3 (32) ‖ shard u16 ‖ zero (6) ‖ salt (16) ‖ zero ‖
//!                          crc32c of [0, 156) at 156
//! Record body:             like a chunk file: data ‖ crc32c(data) for each block
//! ```
//!
//! The salt is random for each pack and never leaves the server, so nobody can
//! upload bytes that recovery would mistake for a record.
//!
//! * An append is acknowledged after its record was flushed and indexed.
//! * The index is flushed only now and then. After a crash, everything behind
//!   its last checkpoint is read again from the packs.
//! * Removing punches a hole (the space is free at once) and deletes a pack
//!   when nothing in it is alive. Without support for holes the record is
//!   marked as dead, and its space returns with the whole pack.
//! * Space ahead of the records is filled with zeros, because flushing data
//!   into existing space is several times as fast as flushing a longer file.
//!   Batches of 1 MiB and more do without.
//! * Nothing damaged is ever deleted: a pack with an unreadable stretch is
//!   kept, and appending continues in a new one.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use noglobe_core::id::{ChunkId, IntentId, ObjectId};
use noglobe_disk::direct::{self, Ahead, Buffer};
use noglobe_disk::fsutil::sync_dir;
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};

use crate::ChunkError;
use crate::format::{self, BLOCK_CRC_LEN, CHUNK_FORMAT_VERSION, Footer, Header, NO_SHARD};

/// Largest logical length that goes into a pack.
pub const PACK_MAX: u64 = 1024 * 1024;
const PAGE: u64 = 4096;
const VERSION: u16 = 1;
const PACK_MAGIC: &[u8; 8] = b"NOGLOBPK";
const RECORD_MAGIC: &[u8; 8] = b"NOGLOBPR";
pub(crate) const RECORD_HEADER: usize = 160;
const DEAD: u16 = 1;
const INDEX: &str = "index.redb";
const EXTENSION: &str = "pack";
/// A pack is complete at this size.
const PACK_BYTES: u64 = 256 * 1024 * 1024;
/// The index is flushed after this many appended bytes.
const CHECKPOINT_BYTES: u64 = 64 * 1024 * 1024;
/// Memory for the index, whatever its size on disk.
const INDEX_CACHE: usize = 16 * 1024 * 1024;
/// Appended bytes that share one flush at most.
const BATCH_BYTES: usize = 32 * 1024 * 1024;
/// Pages filled with zeros at a time (4 MiB), and the mean size of a batch from
/// which on that is not worth it.
const PREPARE: u32 = 1024;
const LARGE_BATCH: usize = 176 * 1024;

/// chunk id → pack ‖ page ‖ length (three u32, little endian).
const PLACES: TableDefinition<&[u8; 16], &[u8; 12]> = TableDefinition::new("places");
/// (pack, page) → chunk id; tells what is alive in a pack.
const ALIVE: TableDefinition<(u32, u32), &[u8; 16]> = TableDefinition::new("alive");
/// `pack` and `page`: everything before this position is in the index.
const CHECKPOINT: TableDefinition<&str, u32> = TableDefinition::new("checkpoint");
/// Packs with an unreadable stretch; never deleted.
const DAMAGED: TableDefinition<u32, ()> = TableDefinition::new("damaged");

type Salt = [u8; 16];
/// Told once whether an append is durable.
pub type Done = Box<dyn FnOnce(Result<(), ChunkError>) + Send>;

/// Where a chunk lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pack: u32,
    page: u32,
    len: u32,
}

impl Place {
    fn encode(self) -> [u8; 12] {
        let mut b = [0; 12];
        b[..4].copy_from_slice(&self.pack.to_le_bytes());
        b[4..8].copy_from_slice(&self.page.to_le_bytes());
        b[8..].copy_from_slice(&self.len.to_le_bytes());
        b
    }

    fn decode(b: &[u8; 12]) -> Self {
        let at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Self {
            pack: at(0),
            page: at(4),
            len: at(8),
        }
    }

    pub(crate) fn offset(self) -> u64 {
        u64::from(self.page) * PAGE
    }

    /// Bytes from the start of the record to the start of the next one.
    fn space(self, block_size: u32) -> u64 {
        space(u64::from(self.len), block_size)
    }
}

fn space(len: u64, block_size: u32) -> u64 {
    let crcs = format::block_count(len, block_size) * BLOCK_CRC_LEN as u64;
    (RECORD_HEADER as u64 + len + crcs).next_multiple_of(PAGE)
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn array<const N: usize>(b: &[u8], o: usize) -> [u8; N] {
    let mut a = [0; N];
    a.copy_from_slice(&b[o..o + N]);
    a
}

/// A chunk ready to be appended: header space, checked blocks, padding.
#[derive(Debug)]
pub struct Record {
    pub(crate) header: Header,
    pub(crate) footer: Footer,
    bytes: Buffer,
}

impl Record {
    /// `digest` is the BLAKE3 of `data`.
    pub(crate) fn new(header: Header, digest: [u8; 32], data: &[&[u8]]) -> Self {
        let len: usize = data.iter().map(|d| d.len()).sum();
        let block = header.block_size as usize;
        let mut bytes =
            Buffer::new(usize::try_from(space(len as u64, header.block_size)).unwrap_or_default());
        bytes.push(&[0; RECORD_HEADER]);
        let (mut crc, mut filled) = (0, 0);
        for mut part in data.iter().copied() {
            while !part.is_empty() {
                let now = part.len().min(block - filled);
                crc = crc32c::crc32c_append(crc, &part[..now]);
                bytes.push(&part[..now]);
                part = &part[now..];
                filled += now;
                if filled == block {
                    bytes.push(&crc.to_le_bytes());
                    (crc, filled) = (0, 0);
                }
            }
        }
        if filled > 0 {
            bytes.push(&crc.to_le_bytes());
        }
        bytes.pad();
        let footer = Footer {
            block_count: format::block_count(len as u64, header.block_size),
            logical_len: len as u64,
            blake3: digest,
        };
        encode_header(&header, &footer, &mut bytes[..RECORD_HEADER]);
        Self {
            header,
            footer,
            bytes,
        }
    }

    fn seal(&mut self, salt: &Salt) {
        self.bytes[120..136].copy_from_slice(salt);
        seal(&mut self.bytes[..RECORD_HEADER]);
    }
}

fn encode_header(h: &Header, f: &Footer, b: &mut [u8]) {
    b[0..8].copy_from_slice(RECORD_MAGIC);
    b[8..10].copy_from_slice(&VERSION.to_le_bytes());
    b[12..16].copy_from_slice(&h.block_size.to_le_bytes());
    b[16..32].copy_from_slice(h.chunk_id.as_bytes());
    b[32..48].copy_from_slice(h.object_id.as_bytes());
    b[48..64].copy_from_slice(h.intent_id.as_bytes());
    b[64..72].copy_from_slice(&f.logical_len.to_le_bytes());
    b[72..104].copy_from_slice(&f.blake3);
    b[104..106].copy_from_slice(&h.shard_index.to_le_bytes());
}

/// Write the checksum of a record header into its last bytes.
fn seal(b: &mut [u8]) {
    let crc = crc32c::crc32c(&b[..RECORD_HEADER - 4]);
    b[RECORD_HEADER - 4..].copy_from_slice(&crc.to_le_bytes());
}

/// `Ok(None)`: these bytes were freed (all zero).
fn decode_header(b: &[u8], salt: &Salt) -> Result<Option<(Header, Footer, bool)>, String> {
    if b.iter().all(|&x| x == 0) {
        return Ok(None);
    }
    if u32_at(b, RECORD_HEADER - 4) != crc32c::crc32c(&b[..RECORD_HEADER - 4]) {
        return Err("record header checksum mismatch".into());
    }
    if &b[..8] != RECORD_MAGIC || b[120..136] != salt[..] {
        return Err("not a record of this pack".into());
    }
    let (version, flags, block_size) = (u16_at(b, 8), u16_at(b, 10), u32_at(b, 12));
    if version != VERSION || flags & !DEAD != 0 {
        return Err(format!("unsupported record version {version}.{flags}"));
    }
    format::validate_block_size(block_size)?;
    let len = u64::from_le_bytes(array(b, 64));
    if len == 0 || len > PACK_MAX {
        return Err(format!("impossible record length {len}"));
    }
    let header = Header {
        version: CHUNK_FORMAT_VERSION,
        flags: 0,
        block_size,
        chunk_id: ChunkId::from_bytes(array(b, 16)),
        object_id: ObjectId::from_bytes(array(b, 32)),
        intent_id: IntentId::from_bytes(array(b, 48)),
        shard_index: u16_at(b, 104),
    };
    let footer = Footer {
        block_count: format::block_count(len, block_size),
        logical_len: len,
        blake3: array(b, 72),
    };
    Ok(Some((header, footer, flags & DEAD != 0)))
}

/// An open pack file.
#[derive(Debug)]
pub(crate) struct Pack {
    number: u32,
    pub(crate) file: File,
    pub(crate) path: PathBuf,
    salt: Salt,
}

impl Pack {
    fn create(dir: &Path, number: u32) -> Result<Self, ChunkError> {
        let path = pack_path(dir, number);
        let io = |e| ChunkError::io(&path, e);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io)?;
        // Two random ids: unpredictable for anyone outside.
        let salt = random_salt();
        let mut page = vec![0; PAGE as usize];
        page[..8].copy_from_slice(PACK_MAGIC);
        page[8..10].copy_from_slice(&VERSION.to_le_bytes());
        page[16..20].copy_from_slice(&number.to_le_bytes());
        page[24..40].copy_from_slice(&salt);
        let crc = crc32c::crc32c(&page[..60]);
        page[60..64].copy_from_slice(&crc.to_le_bytes());
        file.write_all_at(&page, 0).map_err(io)?;
        file.sync_all().map_err(io)?;
        sync_dir(dir)?;
        Ok(Self {
            number,
            file,
            path,
            salt,
        })
    }

    fn open(dir: &Path, number: u32) -> Result<Self, ChunkError> {
        let path = pack_path(dir, number);
        let io = |e| ChunkError::io(&path, e);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(io)?;
        let mut h = [0; 64];
        file.read_exact_at(&mut h, 0).map_err(io)?;
        let sound = u32_at(&h, 60) == crc32c::crc32c(&h[..60])
            && &h[..8] == PACK_MAGIC
            && u16_at(&h, 8) == VERSION
            && u32_at(&h, 16) == number;
        if !sound {
            let e = io::Error::new(ErrorKind::InvalidData, "damaged pack header");
            return Err(io(e));
        }
        Ok(Self {
            number,
            file,
            path,
            salt: array(&h, 24),
        })
    }

    /// The record at `offset`; `None` if it was freed or marked as dead.
    pub(crate) fn header(
        &self,
        offset: u64,
    ) -> io::Result<Result<Option<(Header, Footer)>, String>> {
        let mut b = [0; RECORD_HEADER];
        self.file.read_exact_at(&mut b, offset)?;
        Ok(decode_header(&b, &self.salt)
            .map(|r| r.and_then(|(h, f, dead)| (!dead).then_some((h, f)))))
    }

    /// Copy a record as it is, damaged or not, into a new file.
    pub(crate) fn copy_out(
        &self,
        place: Place,
        block_size: u32,
        to: &Path,
    ) -> Result<(), ChunkError> {
        let mut b = vec![0; usize::try_from(place.space(block_size)).unwrap_or(0)];
        self.file
            .read_exact_at(&mut b, place.offset())
            .map_err(|e| ChunkError::io(&self.path, e))?;
        let write = || {
            use std::io::Write;
            let mut f = OpenOptions::new().write(true).create_new(true).open(to)?;
            f.write_all(&b)?;
            f.sync_all()
        };
        write().map_err(|e| ChunkError::io(to, e))
    }

    /// Free the space of a record, or mark it as dead where that is impossible.
    fn punch(&self, place: Place, block_size: u32) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{FallocateFlags, fallocate};
            let hole = FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE;
            match fallocate(&self.file, hole, place.offset(), place.space(block_size)) {
                Ok(()) => return Ok(()),
                Err(rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS) => {}
                Err(e) => return Err(e.into()),
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = block_size;
        let mut b = [0; RECORD_HEADER];
        self.file.read_exact_at(&mut b, place.offset())?;
        b[10..12].copy_from_slice(&DEAD.to_le_bytes());
        seal(&mut b);
        self.file.write_all_at(&b, place.offset())
    }
}

fn random_salt() -> Salt {
    // Hashed, because the ids themselves are visible in places.
    let seed = [
        *ChunkId::generate().as_bytes(),
        *ObjectId::generate().as_bytes(),
        *IntentId::generate().as_bytes(),
    ]
    .concat();
    array(blake3::hash(&seed).as_bytes(), 0)
}

fn pack_path(dir: &Path, number: u32) -> PathBuf {
    dir.join(format!("{number:010}.{EXTENSION}"))
}

enum Job {
    Append(Record, Done),
    Remove(Vec<ChunkId>, Done),
}

#[derive(Debug)]
struct Shared {
    dir: PathBuf,
    index: Database,
    /// Packs that were used lately.
    open: Mutex<HashMap<u32, Arc<Pack>>>,
}

/// All packs of a disk.
#[derive(Debug)]
pub(crate) struct Packs {
    shared: Arc<Shared>,
    jobs: Option<Sender<Job>>,
    writer: Option<std::thread::JoinHandle<()>>,
}

fn index_err(dir: &Path) -> impl Fn(redb::Error) -> ChunkError {
    let path = dir.join(INDEX);
    move |e| ChunkError::io(&path, io::Error::other(e.to_string()))
}

/// Shortens `?` on the many error types of redb.
macro_rules! db {
    ($dir:expr, $e:expr) => {
        $e.map_err(|e| index_err($dir)(redb::Error::from(e)))?
    };
}

impl Shared {
    fn place(&self, id: ChunkId) -> Result<Option<Place>, ChunkError> {
        let t = db!(&self.dir, self.index.begin_read());
        let t = db!(&self.dir, t.open_table(PLACES));
        let p = db!(&self.dir, t.get(id.as_bytes()));
        Ok(p.map(|v| Place::decode(v.value())))
    }

    fn pack(&self, number: u32) -> Result<Arc<Pack>, ChunkError> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(p) = open.get(&number) {
            return Ok(p.clone());
        }
        let p = Arc::new(Pack::open(&self.dir, number)?);
        if open.len() >= 256 {
            open.clear();
        }
        open.insert(number, p.clone());
        Ok(p)
    }
}

/// What reading a pack from some position on found.
#[derive(Default)]
struct Scan {
    found: Vec<(ChunkId, Place)>,
    damaged: bool,
    /// Nothing but zeros from this page on.
    end: u32,
    /// Length of the file.
    pages: u32,
}

fn scan(p: &Pack, from: u32) -> Result<Scan, ChunkError> {
    let io = |e| ChunkError::io(&p.path, e);
    let pages =
        u32::try_from(p.file.metadata().map_err(io)?.len().div_ceil(PAGE)).unwrap_or(u32::MAX);
    let mut s = Scan {
        end: from.max(1),
        pages,
        ..Scan::default()
    };
    let mut page = from.max(1);
    while page < pages {
        let mut b = [0; RECORD_HEADER];
        let place = |len| Place {
            pack: p.number,
            page,
            len,
        };
        let mut empty = false;
        let step = match p.file.read_exact_at(&mut b, u64::from(page) * PAGE) {
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
                s.damaged = true; // a record that was not completed
                1
            }
            Err(e) => return Err(io(e)),
            Ok(()) => match decode_header(&b, &p.salt) {
                Ok(None) => {
                    empty = true;
                    1
                }
                Ok(Some((h, f, dead))) => {
                    let place = place(u32::try_from(f.logical_len).unwrap_or(0));
                    let step = place.space(h.block_size) / PAGE;
                    if u64::from(page) + step > u64::from(pages) {
                        s.damaged = true;
                    } else if !dead {
                        s.found.push((h.chunk_id, place));
                    }
                    step
                }
                Err(_) => {
                    s.damaged = true;
                    1
                }
            },
        };
        page = page.saturating_add(u32::try_from(step).unwrap_or(u32::MAX));
        if !empty {
            s.end = page.min(pages);
        }
    }
    Ok(s)
}

/// Is a complete, undamaged record stored at `place`? Only records that were
/// never acknowledged can fail this, or damaged ones.
fn intact(p: &Pack, place: Place) -> bool {
    let Ok(Ok(Some((h, f)))) = p.header(place.offset()) else {
        return false;
    };
    let mut body = vec![0; usize::try_from(place.space(h.block_size)).unwrap_or(0)];
    if p.file.read_exact_at(&mut body, place.offset()).is_err() {
        return false;
    }
    let (mut at, mut left) = (RECORD_HEADER, usize::try_from(f.logical_len).unwrap_or(0));
    while left > 0 {
        let n = left.min(h.block_size as usize);
        if crc32c::crc32c(&body[at..at + n]) != u32_at(&body, at + n) {
            return false;
        }
        at += n + BLOCK_CRC_LEN;
        left -= n;
    }
    true
}

impl Packs {
    /// Open the packs in `dir`, creating it if necessary, and bring the index
    /// up to date.
    pub(crate) fn open(dir: PathBuf) -> Result<Self, ChunkError> {
        match fs::create_dir(&dir) {
            Ok(()) => sync_dir(dir.parent().unwrap_or(&dir))?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ChunkError::io(&dir, e)),
        }
        let index = open_index(&dir)?;
        let shared = Arc::new(Shared {
            dir,
            index,
            open: Mutex::default(),
        });
        let active = recover(&shared)?;
        let (tx, rx) = mpsc::channel();
        let s = shared.clone();
        let writer = std::thread::Builder::new()
            .name("noglobe-pack".into())
            .spawn(move || Appender::new(s, active).run(&rx))
            .map_err(|e| ChunkError::io(&shared.dir, e))?;
        Ok(Self {
            shared,
            jobs: Some(tx),
            writer: Some(writer),
        })
    }

    fn send(&self, job: Job) {
        let left = match &self.jobs {
            Some(tx) => tx.send(job).map_err(|e| e.0).err(),
            None => Some(job),
        };
        if let Some(Job::Append(_, done) | Job::Remove(_, done)) = left {
            let e = io::Error::other("the pack writer has stopped");
            done(Err(ChunkError::io(&self.shared.dir, e)));
        }
    }

    pub(crate) fn append(&self, record: Record, done: Done) {
        self.send(Job::Append(record, done));
    }

    /// Free the space of `ids`. Those not in a pack are skipped.
    pub(crate) fn remove(&self, ids: Vec<ChunkId>, done: Done) {
        self.send(Job::Remove(ids, done));
    }

    pub(crate) fn contains(&self, id: ChunkId) -> Result<bool, ChunkError> {
        Ok(self.shared.place(id)?.is_some())
    }

    /// The pack that holds `id`, and where.
    pub(crate) fn find(&self, id: ChunkId) -> Result<Option<(Arc<Pack>, Place)>, ChunkError> {
        // The pack may be deleted between the two steps, but then the chunk
        // is gone from the index as well.
        for _ in 0..3 {
            let Some(place) = self.shared.place(id)? else {
                return Ok(None);
            };
            match self.shared.pack(place.pack) {
                Ok(p) => return Ok(Some((p, place))),
                Err(ChunkError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    pub(crate) fn list(&self, out: &mut Vec<ChunkId>) -> Result<(), ChunkError> {
        let dir = &self.shared.dir;
        let t = db!(dir, self.shared.index.begin_read());
        let t = db!(dir, t.open_table(PLACES));
        for e in db!(dir, t.iter()) {
            out.push(ChunkId::from_bytes(*db!(dir, e).0.value()));
        }
        Ok(())
    }
}

impl Drop for Packs {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
    }
}

fn unreadable(e: &redb::DatabaseError) -> bool {
    match e {
        redb::DatabaseError::Storage(redb::StorageError::Corrupted(_)) => true,
        redb::DatabaseError::Storage(redb::StorageError::Io(e)) => {
            matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof)
        }
        _ => false,
    }
}

fn open_index(dir: &Path) -> Result<Database, ChunkError> {
    let path = dir.join(INDEX);
    let open = || {
        let mut b = Database::builder();
        b.set_cache_size(INDEX_CACHE);
        b.create(&path)
    };
    let db = match open() {
        Ok(db) => db,
        Err(e) if unreadable(&e) => {
            // Everything in it can be found in the packs.
            let aside = dir.join(format!(
                "{INDEX}.damaged-{}",
                noglobe_core::time::Timestamp::now().0
            ));
            tracing::warn!(path = %path.display(), error = %e, kept_as = %aside.display(), "rebuilding the pack index");
            fs::rename(&path, &aside).map_err(|e| ChunkError::io(&path, e))?;
            db!(dir, open())
        }
        Err(e) => return Err(index_err(dir)(e.into())),
    };
    let t = db!(dir, db.begin_write());
    {
        db!(dir, t.open_table(PLACES));
        db!(dir, t.open_table(ALIVE));
        db!(dir, t.open_table(CHECKPOINT));
        db!(dir, t.open_table(DAMAGED));
    }
    db!(dir, t.commit());
    Ok(db)
}

/// Position for the next record.
#[derive(Debug)]
struct Active {
    pack: Arc<Pack>,
    /// The same file, for writing past the page cache.
    direct: Option<File>,
    page: u32,
    /// Pages before this one exist; those from `page` on are zero.
    prepared: u32,
}

impl Active {
    /// Once the prepared pages are used up, add more. The flush that follows
    /// makes them durable together with the records.
    fn prepare(&mut self) -> io::Result<()> {
        if self.page <= self.prepared {
            return Ok(());
        }
        let limit = u32::try_from(PACK_BYTES / PAGE).unwrap_or(u32::MAX);
        let to = (self.page + PREPARE).min(limit).max(self.page);
        let mut zeros = Buffer::new((to - self.page) as usize * direct::PAGE);
        while zeros.room() > 0 {
            zeros.push(&[0; direct::PAGE]);
        }
        let at = u64::from(self.page) * PAGE;
        direct::write(&self.pack.file, self.direct.as_ref(), &[&zeros], at)?;
        self.prepared = to;
        Ok(())
    }
}

/// Index what was appended after the last checkpoint. Returns the pack to go
/// on with, if its end is clean.
fn recover(s: &Shared) -> Result<Option<Active>, ChunkError> {
    let dir = &s.dir;
    let mut numbers = Vec::new();
    for e in fs::read_dir(dir).map_err(|e| ChunkError::io(dir, e))? {
        let path = e.map_err(|e| ChunkError::io(dir, e))?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if let Some(n) = name
            .strip_suffix(&format!(".{EXTENSION}"))
            .and_then(|n| n.parse::<u32>().ok())
        {
            numbers.push(n);
        } else if !name.starts_with(INDEX) {
            tracing::warn!(path = %path.display(), "unexpected entry in packs/");
        }
    }
    numbers.sort_unstable();
    let (from_pack, from_page) = {
        let t = db!(dir, s.index.begin_read());
        let t = db!(dir, t.open_table(CHECKPOINT));
        let get = |k| t.get(k).map(|v| v.map_or(0, |v| v.value()));
        (db!(dir, get("pack")), db!(dir, get("page")))
    };
    let mut active = None;
    let (mut found, mut damaged) = (Vec::new(), Vec::new());
    for &n in numbers.iter().filter(|n| **n >= from_pack) {
        let from = if n == from_pack { from_page } else { 1 };
        let p = match s.pack(n) {
            Ok(p) => p,
            // A crash while it was being created; nothing was in it yet.
            Err(ChunkError::Io { source, path })
                if Some(&n) == numbers.last()
                    && matches!(
                        source.kind(),
                        ErrorKind::UnexpectedEof | ErrorKind::InvalidData
                    ) =>
            {
                tracing::warn!(path = %path.display(), "incomplete pack left as it is");
                damaged.push(n);
                active = None;
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut r = scan(&p, from)?;
        // Not every record behind the checkpoint was acknowledged. Those cut
        // off by the crash are left out.
        r.found.retain(|(_, place)| {
            let whole = intact(&p, *place);
            r.damaged |= !whole;
            whole
        });
        found.extend(r.found);
        if r.damaged {
            damaged.push(n);
        }
        active = (!r.damaged && u64::from(r.end) * PAGE < PACK_BYTES).then(|| Active {
            direct: direct::open(&p.path),
            pack: p,
            page: r.end,
            prepared: r.pages,
        });
    }
    if !found.is_empty() || !damaged.is_empty() {
        tracing::info!(chunks = found.len(), damaged = damaged.len(), directory = %dir.display(), "read packs after the last checkpoint");
    }
    let next = numbers.last().map_or(1, |n| n + 1);
    let t = db!(dir, s.index.begin_write());
    {
        let mut places = db!(dir, t.open_table(PLACES));
        let mut alive = db!(dir, t.open_table(ALIVE));
        for (id, place) in found {
            db!(dir, places.insert(id.as_bytes(), &place.encode()));
            db!(dir, alive.insert((place.pack, place.page), id.as_bytes()));
        }
        let mut bad = db!(dir, t.open_table(DAMAGED));
        for n in damaged {
            db!(dir, bad.insert(n, ()));
        }
        let mut c = db!(dir, t.open_table(CHECKPOINT));
        let (pack, page) = active
            .as_ref()
            .map_or((next, 1), |a| (a.pack.number, a.page));
        db!(dir, c.insert("pack", pack));
        db!(dir, c.insert("page", page));
    }
    db!(dir, t.commit());
    Ok(active)
}

/// The thread that changes packs and index.
struct Appender {
    shared: Arc<Shared>,
    active: Option<Active>,
    /// Appended since the index was flushed.
    since_checkpoint: u64,
    ahead: Ahead,
    changed: bool,
}

impl Appender {
    fn new(shared: Arc<Shared>, active: Option<Active>) -> Self {
        Self {
            shared,
            active,
            since_checkpoint: 0,
            ahead: Ahead::new(LARGE_BATCH),
            changed: false,
        }
    }

    fn run(mut self, rx: &Receiver<Job>) {
        while let Ok(first) = rx.recv() {
            let (mut records, mut removals) = (Vec::new(), Vec::new());
            let mut bytes = 0;
            let mut next = Some(first);
            while let Some(job) = next {
                match job {
                    Job::Append(r, done) => {
                        bytes += r.bytes.len();
                        records.push((r, done));
                    }
                    Job::Remove(ids, done) => removals.push((ids, done)),
                }
                next = if bytes < BATCH_BYTES {
                    rx.try_recv().ok()
                } else {
                    None
                };
            }
            if !records.is_empty() {
                self.append(records);
            }
            if !removals.is_empty() {
                let ids: HashSet<ChunkId> =
                    removals.iter().flat_map(|(ids, _)| ids).copied().collect();
                let r = self.remove(&ids);
                for (_, done) in removals {
                    done(share(&r, &self.shared.dir));
                }
            }
        }
        if self.changed
            && let Err(e) = self.index(&[], Durability::Immediate)
        {
            tracing::warn!(error = %e, "pack index not flushed; it is brought up to date at the next start");
        }
    }

    fn append(&mut self, mut records: Vec<(Record, Done)>) {
        let r = self.write(&mut records);
        if r.is_err() {
            // The state of the file is unknown after a failed write or flush.
            self.active = None;
        }
        for (_, done) in records {
            done(share(&r, &self.shared.dir));
        }
    }

    fn write(&mut self, mut records: &mut [(Record, Done)]) -> Result<(), ChunkError> {
        let mut placed = Vec::with_capacity(records.len());
        while !records.is_empty() {
            let fitting = self.active.as_ref().map_or(0, |a| {
                let mut end = u64::from(a.page) * PAGE;
                let fits = |(r, _): &&(Record, Done)| {
                    end += r.bytes.len() as u64;
                    end <= PACK_BYTES
                };
                records.iter().take_while(fits).count()
            });
            let Some(a) = self.active.as_mut().filter(|_| fitting > 0) else {
                self.next_pack()?; // any record fits into an empty one
                continue;
            };
            let (now, later) = records.split_at_mut(fitting);
            let from = u64::from(a.page) * PAGE;
            for (r, _) in now.iter_mut() {
                r.seal(&a.pack.salt);
                let place = Place {
                    pack: a.pack.number,
                    page: a.page,
                    len: u32::try_from(r.footer.logical_len).unwrap_or(0),
                };
                a.page += u32::try_from(r.bytes.len() as u64 / PAGE).unwrap_or(0);
                self.since_checkpoint += r.bytes.len() as u64;
                placed.push((r.header.chunk_id, place));
            }
            let parts: Vec<&[u8]> = now.iter().map(|(r, _)| &r.bytes[..]).collect();
            direct::write(&a.pack.file, a.direct.as_ref(), &parts, from)
                .and_then(|()| {
                    let bytes: usize = parts.iter().map(|p| p.len()).sum();
                    if self.ahead.worthwhile(bytes) {
                        a.prepare()
                    } else {
                        Ok(())
                    }
                })
                .map_err(|e| ChunkError::io(&a.pack.path, e))?;
            records = later;
        }
        self.flush()?;
        let durability = if self.since_checkpoint >= CHECKPOINT_BYTES {
            self.since_checkpoint = 0;
            Durability::Immediate
        } else {
            Durability::None
        };
        self.index(&placed, durability)
    }

    fn flush(&self) -> Result<(), ChunkError> {
        match &self.active {
            Some(a) => a
                .pack
                .file
                .sync_data()
                .map_err(|e| ChunkError::io(&a.pack.path, e)),
            None => Ok(()),
        }
    }

    fn next_pack(&mut self) -> Result<(), ChunkError> {
        self.flush()?;
        if let Some(a) = self.active.as_ref().filter(|a| a.prepared > a.page) {
            // Give back what was prepared and not needed.
            let r = a.pack.file.set_len(u64::from(a.page) * PAGE);
            r.map_err(|e| ChunkError::io(&a.pack.path, e))?;
        }
        let dir = &self.shared.dir;
        let mut last = self.active.take().map_or(0, |a| a.pack.number);
        for e in fs::read_dir(dir).map_err(|e| ChunkError::io(dir, e))? {
            let name = e.map_err(|e| ChunkError::io(dir, e))?.file_name();
            let n = name
                .to_str()
                .and_then(|n| n.strip_suffix(&format!(".{EXTENSION}")))
                .and_then(|n| n.parse().ok());
            last = last.max(n.unwrap_or(0));
        }
        let pack = Arc::new(Pack::create(dir, last + 1)?);
        let mut open = self
            .shared
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        open.insert(pack.number, pack.clone());
        self.active = Some(Active {
            direct: direct::open(&pack.path),
            pack,
            page: 1,
            prepared: 1,
        });
        Ok(())
    }

    /// Add `placed` to the index. A flushed index also is a checkpoint.
    fn index(&mut self, placed: &[(ChunkId, Place)], d: Durability) -> Result<(), ChunkError> {
        let dir = &self.shared.dir;
        let mut t = db!(dir, self.shared.index.begin_write());
        let flushed = matches!(d, Durability::Immediate);
        db!(dir, t.set_durability(d));
        {
            let mut places = db!(dir, t.open_table(PLACES));
            let mut alive = db!(dir, t.open_table(ALIVE));
            for (id, place) in placed {
                db!(dir, places.insert(id.as_bytes(), &place.encode()));
                db!(dir, alive.insert((place.pack, place.page), id.as_bytes()));
            }
            if let (true, Some(a)) = (flushed, &self.active) {
                let mut c = db!(dir, t.open_table(CHECKPOINT));
                db!(dir, c.insert("pack", a.pack.number));
                db!(dir, c.insert("page", a.page));
            }
        }
        db!(dir, t.commit());
        self.changed = !flushed;
        Ok(())
    }

    /// Holes first, index second: after a crash in between, removing the same
    /// chunk again finds it and finishes the work.
    fn remove(&mut self, ids: &HashSet<ChunkId>) -> Result<(), ChunkError> {
        let mut places = Vec::new();
        for id in ids {
            if let Some(p) = self.shared.place(*id)? {
                places.push((*id, p));
            }
        }
        if places.is_empty() {
            return Ok(());
        }
        let mut touched: HashMap<u32, Arc<Pack>> = HashMap::new();
        for (id, place) in &places {
            let pack = self.shared.pack(place.pack)?;
            let io = |e| ChunkError::io(&pack.path, e);
            // Only ever free the record that is meant.
            if let Ok(Some((h, _))) = pack.header(place.offset()).map_err(io)?
                && h.chunk_id == *id
            {
                pack.punch(*place, h.block_size).map_err(io)?;
            }
            touched.insert(place.pack, pack);
        }
        for p in touched.values() {
            p.file.sync_data().map_err(|e| ChunkError::io(&p.path, e))?;
        }
        let dir = self.shared.dir.clone();
        let mut empty = Vec::new();
        let mut t = db!(&dir, self.shared.index.begin_write());
        db!(&dir, t.set_durability(Durability::Immediate));
        {
            let mut by_id = db!(&dir, t.open_table(PLACES));
            let mut alive = db!(&dir, t.open_table(ALIVE));
            for (id, p) in &places {
                db!(&dir, by_id.remove(id.as_bytes()));
                let at = (p.pack, p.page);
                let same = db!(&dir, alive.get(at)).is_some_and(|v| v.value() == id.as_bytes());
                if same {
                    db!(&dir, alive.remove(at));
                }
            }
            let damaged = db!(&dir, t.open_table(DAMAGED));
            for &n in touched.keys() {
                let active = self.active.as_ref().is_some_and(|a| a.pack.number == n);
                let used = db!(&dir, alive.range((n, 0)..=(n, u32::MAX)))
                    .next()
                    .is_some();
                if !active && !used && db!(&dir, damaged.get(n)).is_none() {
                    empty.push(n);
                }
            }
            // This transaction is flushed, so it is a checkpoint, too.
            if let Some(a) = &self.active {
                let mut c = db!(&dir, t.open_table(CHECKPOINT));
                db!(&dir, c.insert("pack", a.pack.number));
                db!(&dir, c.insert("page", a.page));
            }
        }
        db!(&dir, t.commit());
        self.changed = false;
        self.since_checkpoint = 0;
        for n in empty {
            let mut open = self
                .shared
                .open
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            open.remove(&n);
            drop(open);
            let path = pack_path(&dir, n);
            fs::remove_file(&path).map_err(|e| ChunkError::io(&path, e))?;
            tracing::debug!(path = %path.display(), "removed empty pack");
        }
        Ok(())
    }
}

/// The same outcome for everyone who shared a flush.
fn share(r: &Result<(), ChunkError>, dir: &Path) -> Result<(), ChunkError> {
    match r {
        Ok(()) => Ok(()),
        Err(e) => Err(ChunkError::io(dir, io::Error::other(e.to_string()))),
    }
}

/// Header of a new chunk that is not part of an erasure code.
pub(crate) fn header(
    chunk_id: ChunkId,
    object_id: ObjectId,
    intent_id: IntentId,
    block_size: u32,
) -> Header {
    Header {
        version: CHUNK_FORMAT_VERSION,
        flags: 0,
        block_size,
        chunk_id,
        object_id,
        intent_id,
        shard_index: NO_SHARD,
    }
}
