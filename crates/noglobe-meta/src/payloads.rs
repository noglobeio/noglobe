//! Payloads of small objects that stay in the Raft log.
//!
//! The log holds the payload of every small object already, so the database only
//! stores where: a [`PayloadRef`] in place of the bytes. Without that each would
//! be written a second time, into pages of which it fills about half.
//!
//! References are local to a node. Other members and snapshots only ever see the
//! bytes themselves, and both forms are valid values of the same key.
//!
//! When Raft purges a segment of the log, it is renamed from `.seg` to `.data`.
//! How many bytes of it are still referenced is counted in the database
//! ([`keys::live`]), in the same transactions that change the references.
//! [`Payloads::collect`] deletes a segment without any, and moves the remaining
//! payloads of one that is mostly garbage into the database.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use noglobe_core::manifest::ChunkLayout;
use openraft::EntryPayload;
use redb::{Database, Durability, ReadableDatabase, ReadableTable};
use serde::{Deserialize, Serialize};

use crate::apply::{KV, Kv, del, get, put, store_err};
use crate::codec::{self, invalid};
use crate::command::Command;
use crate::types::Entry;
use crate::{keys, log_store};

/// Schema version of a value that is a [`PayloadRef`] and not the bytes.
const REFERENCE: u16 = 2;
/// Smaller payloads are not worth a second lookup.
const MIN_LEN: usize = 1024;
/// Payloads moved in one transaction; others wait for it.
const MOVE_AT_ONCE: usize = 128;
/// Segments kept open.
const OPEN: usize = 512;

/// Where the bytes of a payload are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayloadRef {
    /// First index of the log segment.
    pub segment: u64,
    pub offset: u64,
    pub len: u32,
    pub crc32c: u32,
}

/// Position of the payload within an encoded entry, if it may stay there.
pub(crate) fn position(entry: &Entry, encoded: &[u8]) -> Option<(u32, u32)> {
    let EntryPayload::Normal(Command::PutInline { data, .. }) = &entry.payload else {
        return None;
    };
    let mut chunks = data.manifest.parts.iter().flat_map(|p| &p.chunks);
    let (Some(c), None) = (chunks.next(), chunks.next()) else {
        return None;
    };
    let ChunkLayout::Inline { payload } = &c.layout else {
        return None;
    };
    if payload.len() < MIN_LEN {
        return None;
    }
    let last = encoded.len().checked_sub(payload.len())?;
    let at = (0..=last)
        .find(|&i| encoded[i] == payload[0] && encoded[i..i + payload.len()] == payload[..])?;
    Some((u32::try_from(at).ok()?, u32::try_from(payload.len()).ok()?))
}

/// The reference in a stored value, or `None` if it holds the bytes.
fn reference(value: &[u8]) -> io::Result<Option<PayloadRef>> {
    match value.split_first_chunk() {
        Some((v, rest)) if u16::from_le_bytes(*v) == REFERENCE => codec::decode(rest).map(Some),
        _ => Ok(None),
    }
}

fn value_of(r: &PayloadRef) -> io::Result<Vec<u8>> {
    Ok([&REFERENCE.to_le_bytes()[..], &codec::encode(r)?].concat())
}

fn count(kv: &mut Kv<'_>, segment: u64, change: impl FnOnce(u64) -> u64) -> io::Result<()> {
    let key = keys::live(segment);
    match change(get(kv, &key)?.unwrap_or(0)) {
        0 => del(kv, &key).map(|_| ()),
        n => put(kv, &key, &n),
    }
}

pub(crate) fn insert(
    kv: &mut Kv<'_>,
    key: &[u8],
    payload: &Bytes,
    place: Option<&PayloadRef>,
) -> io::Result<()> {
    let Some(r) = place.filter(|r| r.len as usize == payload.len()) else {
        return put(kv, key, payload);
    };
    kv.insert(key, value_of(r)?.as_slice()).map_err(store_err)?;
    count(kv, r.segment, |n| n + u64::from(r.len))
}

pub(crate) fn remove(kv: &mut Kv<'_>, key: &[u8]) -> io::Result<()> {
    let old = match kv.remove(key).map_err(store_err)? {
        Some(v) => reference(v.value())?,
        None => None,
    };
    match old {
        Some(r) => count(kv, r.segment, |n| n.saturating_sub(u64::from(r.len))),
        None => Ok(()),
    }
}

/// Reads payloads that are in the log of this node.
#[derive(Debug, Clone)]
pub struct Payloads(Arc<Files>);

#[derive(Debug)]
struct Files {
    dir: PathBuf,
    open: RwLock<HashMap<u64, Arc<File>>>,
    /// Segments without references, and since when.
    dead: Mutex<HashMap<u64, Instant>>,
    /// Held by snapshots that are being written, which may take long.
    exports: Arc<()>,
}

/// While this exists, no segment is deleted.
#[derive(Debug)]
pub struct Export(#[allow(dead_code)] Arc<()>);

impl Payloads {
    /// For the log in `dir`.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self(Arc::new(Files {
            dir,
            open: RwLock::default(),
            dead: Mutex::default(),
            exports: Arc::default(),
        }))
    }

    pub(crate) fn export(&self) -> Export {
        Export(self.0.exports.clone())
    }

    fn file(&self, segment: u64) -> io::Result<Arc<File>> {
        let poisoned = || io::Error::other("the list of open segments is poisoned");
        if let Some(f) = self.0.open.read().map_err(|_| poisoned())?.get(&segment) {
            return Ok(f.clone());
        }
        // It may be renamed right between two attempts, once.
        let names = [log_store::seg_name(segment), log_store::data_name(segment)];
        let mut found = Err(io::ErrorKind::NotFound.into());
        for n in &names {
            found = File::open(self.0.dir.join(n));
            if !matches!(&found, Err(e) if e.kind() == io::ErrorKind::NotFound) {
                break;
            }
        }
        let f = Arc::new(found?);
        let mut open = self.0.open.write().map_err(|_| poisoned())?;
        if open.len() >= OPEN {
            open.clear();
        }
        open.insert(segment, f.clone());
        Ok(f)
    }

    /// The payload in a stored value. Its digest is not checked here.
    pub(crate) fn resolve(&self, value: &[u8]) -> io::Result<Bytes> {
        match reference(value)? {
            Some(r) => self.read(&r),
            None => codec::decode_value(value),
        }
    }

    fn read(&self, r: &PayloadRef) -> io::Result<Bytes> {
        let mut b = vec![0; r.len as usize];
        self.file(r.segment)?.read_exact_at(&mut b, r.offset)?;
        Ok(b.into())
    }

    fn read_checked(&self, r: &PayloadRef) -> io::Result<Bytes> {
        let b = self.read(r)?;
        if crc32c::crc32c(&b) != r.crc32c {
            return Err(invalid(format!(
                "a payload at offset {} of log segment {} is damaged",
                r.offset, r.segment
            )));
        }
        Ok(b)
    }

    /// `value` as other nodes know it.
    pub(crate) fn portable(&self, value: &[u8]) -> io::Result<Option<Vec<u8>>> {
        let Some(r) = reference(value)? else {
            return Ok(None);
        };
        codec::encode_value(&self.read_checked(&r)?).map(Some)
    }

    /// Reclaim the space of purged segments; those without references are deleted
    /// after `grace`. `flush` makes the state durable. Blocks.
    pub fn collect(
        &self,
        db: &Database,
        grace: Duration,
        flush: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut segments = Vec::new();
        for e in fs::read_dir(&self.0.dir)? {
            let e = e?;
            let name = e.file_name();
            let first = name.to_str().and_then(|n| n.strip_suffix(".data"));
            if let Some(first) = first.and_then(|n| n.parse::<u64>().ok()) {
                segments.push((first, e.metadata()?.len()));
            }
        }
        if segments.is_empty() {
            return Ok(());
        }
        let mut live = HashMap::new();
        {
            let txn = db.begin_read().map_err(store_err)?;
            let kv = txn.open_table(KV).map_err(store_err)?;
            for (s, _) in &segments {
                if let Some(v) = kv.get(keys::live(*s).as_slice()).map_err(store_err)? {
                    live.insert(*s, codec::decode_value::<u64>(v.value())?);
                }
            }
        }
        // After a crash, the state must not refer to what is deleted now.
        flush()?;
        for (segment, size) in segments {
            match live.get(&segment) {
                None => self.bury(segment, grace)?,
                Some(n) if n.saturating_mul(2) < size => self.empty(db, segment)?,
                Some(_) => {}
            }
        }
        Ok(())
    }

    /// Delete a segment without references, unless somebody may still read it.
    fn bury(&self, segment: u64, grace: Duration) -> io::Result<()> {
        let mut dead = self
            .0
            .dead
            .lock()
            .map_err(|_| io::Error::other("the list of dead segments is poisoned"))?;
        let since = *dead.entry(segment).or_insert_with(Instant::now);
        if since.elapsed() < grace || Arc::strong_count(&self.0.exports) > 1 {
            return Ok(());
        }
        if let Ok(mut open) = self.0.open.write() {
            open.remove(&segment);
        }
        fs::remove_file(self.0.dir.join(log_store::data_name(segment)))?;
        dead.remove(&segment);
        Ok(())
    }

    /// Move the payloads that are still referenced into the database.
    fn empty(&self, db: &Database, segment: u64) -> io::Result<()> {
        let path = self.0.dir.join(log_store::data_name(segment));
        let mut found = Vec::new();
        log_store::for_each_entry(&path, |offset, encoded, entry| {
            let EntryPayload::Normal(Command::PutInline {
                bucket, key, data, ..
            }) = &entry.payload
            else {
                return Ok(());
            };
            let Some((at, len)) = position(&entry, encoded) else {
                return Ok(());
            };
            let chunk = data.manifest.parts.iter().flat_map(|p| &p.chunks).next();
            if let Some(c) = chunk {
                let at_offset = offset + u64::from(at);
                found.push((keys::inline_data(bucket, key, c.chunk_id), at_offset, len));
            }
            Ok(())
        })?;
        for some in found.chunks(MOVE_AT_ONCE) {
            let mut txn = db.begin_write().map_err(store_err)?;
            txn.set_durability(Durability::None).map_err(store_err)?;
            {
                let mut kv = txn.open_table(KV).map_err(store_err)?;
                for (key, offset, len) in some {
                    let r = match kv.get(key.as_slice()).map_err(store_err)? {
                        Some(v) => reference(v.value())?,
                        None => None,
                    };
                    let here =
                        |r: &PayloadRef| (r.segment, r.offset, r.len) == (segment, *offset, *len);
                    if let Some(r) = r.filter(here) {
                        let payload = self.read_checked(&r)?;
                        remove(&mut kv, key)?;
                        put(&mut kv, key, &payload)?;
                    }
                }
            }
            txn.commit().map_err(store_err)?;
        }
        Ok(())
    }
}
