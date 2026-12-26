//! redb-backed Raft state machine.
//!
//! Every `apply` batch is one redb write transaction recording the business
//! effects, the last applied log id and the membership **atomically**;
//! responses are sent after it commits.
//!
//! Durability: the fsynced Raft log is the source of truth, so most apply
//! transactions commit with `Durability::None`, and every
//! [`DURABLE_EVERY_ENTRIES`] entries or [`DURABLE_EVERY`] one commits with
//! `Durability::Immediate`. After a crash redb returns to a consistent
//! earlier commit (redb design, "Non-durable commits"), whose `applied` log
//! id says exactly where OpenRaft resumes re-applying committed entries from
//! the log. A durable commit is forced before a snapshot is built, so log
//! entries are purged only once the state they produced is durable.
//!
//! ```text
//! {dir}/store.redb                state machine
//! {dir}/snapshots/{name}.snap     snapshot files (snapshot.rs)
//! {dir}/snapshots/CURRENT         name of the selected snapshot ‖ crc32c
//! ```

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use openraft::storage::{EntryResponder, RaftSnapshotBuilder, RaftStateMachine};
use openraft::type_config::alias::SnapshotOf;
use openraft::{EntryPayload, OptionalSend};
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};

use crate::apply::{KV, apply_command};
use crate::codec::{self, invalid};
use crate::command::{CommandResult, Outcome};
use crate::snapshot::{SnapshotReader, SnapshotWriter};
use crate::types::{Entry, LogId, SnapshotMeta, StoredMembership, TypeConfig};

/// Memory for pages of the database. What they take is about four times this
/// number, and a larger cache gains little: other pages come from the cache of
/// the operating system.
const CACHE: usize = 16 * 1024 * 1024;

pub const SYS: TableDefinition<&str, &[u8]> = TableDefinition::new("sys");
const APPLIED: &str = "applied";
const MEMBERSHIP: &str = "membership";
const CURRENT: &str = "CURRENT";

/// Make applied state durable at least every this many entries…
pub const DURABLE_EVERY_ENTRIES: u64 = 4096;
/// …or this often while entries are being applied.
pub const DURABLE_EVERY: Duration = Duration::from_millis(500);

#[derive(Debug)]
struct DurableMark {
    entries_since: u64,
    last: Instant,
}

pub type Snapshot = SnapshotOf<TypeConfig, File>;

fn store_err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("redb: {e}"))
}

fn disk_err(e: noglobe_disk::DiskError) -> io::Error {
    io::Error::other(e.to_string())
}

#[derive(Debug, Clone)]
struct Shared {
    db: Arc<Database>,
    snap_dir: PathBuf,
    /// Serializes selection of the current snapshot.
    select: Arc<Mutex<()>>,
    durable: Arc<Mutex<DurableMark>>,
}

/// Tells how large the selected snapshot is (0 without one).
#[derive(Debug, Clone)]
pub struct SnapshotSize(Shared);

impl SnapshotSize {
    #[must_use]
    pub fn get(&self) -> u64 {
        let name = self.0.current_name().ok().flatten();
        name.and_then(|n| fs::metadata(self.0.snap_dir.join(format!("{n}.snap"))).ok())
            .map_or(0, |m| m.len())
    }
}

#[derive(Debug)]
pub struct StateMachine {
    shared: Shared,
}

impl StateMachine {
    pub fn open(dir: impl AsRef<Path>) -> io::Result<Self> {
        let dir = dir.as_ref();
        let snap_dir = dir.join("snapshots");
        fs::create_dir_all(&snap_dir)?;
        // The default is 1 GiB. What is not in this cache is in that of the
        // operating system, which gives memory back when it is needed.
        let db = Database::builder()
            .set_cache_size(CACHE)
            .create(dir.join("store.redb"))
            .map_err(store_err)?;
        let shared = Shared {
            db: Arc::new(db),
            snap_dir,
            select: Arc::new(Mutex::new(())),
            durable: Arc::new(Mutex::new(DurableMark {
                entries_since: 0,
                last: Instant::now(),
            })),
        };
        shared.remove_unselected()?;
        Ok(Self { shared })
    }

    /// Make all applied state durable now (also done before snapshots).
    pub fn flush(&self) -> io::Result<()> {
        self.shared.flush_durable()
    }

    /// Handle for linearizable reads (see `MetaGroup::read`).
    #[must_use]
    pub fn db(&self) -> Arc<Database> {
        self.shared.db.clone()
    }

    /// Handle that reports the size of the selected snapshot.
    #[must_use]
    pub fn snapshot_size(&self) -> SnapshotSize {
        SnapshotSize(self.shared.clone())
    }
}

impl Shared {
    fn applied_state(&self) -> io::Result<(Option<LogId>, StoredMembership)> {
        let txn = self.db.begin_read().map_err(store_err)?;
        let table = match txn.open_table(SYS) {
            Ok(t) => t,
            Err(redb::TableError::TableDoesNotExist(_)) => {
                return Ok((None, StoredMembership::default()));
            }
            Err(e) => return Err(store_err(e)),
        };
        let applied = match table.get(APPLIED).map_err(store_err)? {
            Some(v) => codec::decode(v.value())?,
            None => None,
        };
        let membership = match table.get(MEMBERSHIP).map_err(store_err)? {
            Some(v) => codec::decode(v.value())?,
            None => StoredMembership::default(),
        };
        Ok((applied, membership))
    }

    /// Apply a batch in one durable transaction; returns one result per entry.
    fn apply_batch(&self, entries: &[Entry]) -> io::Result<Vec<CommandResult>> {
        let durability = self.next_durability(entries.len() as u64)?;
        let mut txn = self.db.begin_write().map_err(store_err)?;
        txn.set_durability(durability).map_err(store_err)?;
        let mut results = Vec::with_capacity(entries.len());
        let mut last = None;
        let mut membership = None;
        for entry in entries {
            last = Some(entry.log_id);
            match &entry.payload {
                EntryPayload::Blank => results.push(Ok(Outcome::Done)),
                EntryPayload::Normal(cmd) => {
                    results.push(apply_command(&txn, cmd, entry.log_id.index)?)
                }
                EntryPayload::Membership(m) => {
                    membership = Some(StoredMembership::new(Some(entry.log_id), m.clone()));
                    results.push(Ok(Outcome::Done));
                }
            }
        }
        {
            let mut sys = txn.open_table(SYS).map_err(store_err)?;
            if let Some(last) = last {
                sys.insert(APPLIED, codec::encode(&Some(last))?.as_slice())
                    .map_err(store_err)?;
            }
            if let Some(m) = membership {
                sys.insert(MEMBERSHIP, codec::encode(&m)?.as_slice())
                    .map_err(store_err)?;
            }
        }
        txn.commit().map_err(store_err)?;
        Ok(results)
    }

    /// Decide the durability of the next apply transaction.
    fn next_durability(&self, entries: u64) -> io::Result<Durability> {
        let mut mark = self
            .durable
            .lock()
            .map_err(|_| io::Error::other("durability lock poisoned"))?;
        mark.entries_since += entries;
        if mark.entries_since >= DURABLE_EVERY_ENTRIES || mark.last.elapsed() >= DURABLE_EVERY {
            mark.entries_since = 0;
            mark.last = Instant::now();
            Ok(Durability::Immediate)
        } else {
            Ok(Durability::None)
        }
    }

    /// Make every committed apply transaction durable (fsync).
    fn flush_durable(&self) -> io::Result<()> {
        let mut txn = self.db.begin_write().map_err(store_err)?;
        txn.set_durability(Durability::Immediate)
            .map_err(store_err)?;
        txn.commit().map_err(store_err)?;
        let mut mark = self
            .durable
            .lock()
            .map_err(|_| io::Error::other("durability lock poisoned"))?;
        mark.entries_since = 0;
        mark.last = Instant::now();
        Ok(())
    }

    fn build_snapshot(&self) -> io::Result<Snapshot> {
        // Everything the snapshot covers must be durable before OpenRaft may
        // purge the log entries behind it.
        self.flush_durable()?;
        let txn = self.db.begin_read().map_err(store_err)?;
        let (last_log_id, last_membership) = {
            // Read applied state inside the same read transaction as the data.
            match txn.open_table(SYS) {
                Ok(t) => (
                    match t.get(APPLIED).map_err(store_err)? {
                        Some(v) => codec::decode::<Option<LogId>>(v.value())?,
                        None => None,
                    },
                    match t.get(MEMBERSHIP).map_err(store_err)? {
                        Some(v) => codec::decode(v.value())?,
                        None => StoredMembership::default(),
                    },
                ),
                Err(redb::TableError::TableDoesNotExist(_)) => (None, StoredMembership::default()),
                Err(e) => return Err(store_err(e)),
            }
        };
        let meta = SnapshotMeta {
            last_log_id,
            last_membership,
        };
        let name = snapshot_name(&meta);
        let tmp = self.snap_dir.join(format!("{name}.tmp"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        let mut w = SnapshotWriter::new(file, &meta)?;
        match txn.open_table(KV) {
            Ok(kv) => {
                for item in kv.iter().map_err(store_err)? {
                    let (k, v) = item.map_err(store_err)?;
                    w.pair(k.value(), v.value())?;
                }
            }
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(e) => return Err(store_err(e)),
        }
        drop(w.finish()?);
        let path = self.snap_dir.join(format!("{name}.snap"));
        fs::rename(&tmp, &path)?;
        noglobe_disk::fsutil::sync_dir(&self.snap_dir).map_err(disk_err)?;
        self.select(&name, &meta)?;
        Ok(Snapshot {
            meta,
            snapshot: File::open(&path)?,
        })
    }

    /// Make `name` the current snapshot unless a newer one is already selected.
    fn select(&self, name: &str, meta: &SnapshotMeta) -> io::Result<()> {
        let _guard = self
            .select
            .lock()
            .map_err(|_| io::Error::other("snapshot lock poisoned"))?;
        if let Some((_, cur)) = self.current_meta()?
            && cur.last_log_id > meta.last_log_id
        {
            return Ok(());
        }
        noglobe_disk::fsutil::write_atomic(
            &self.snap_dir,
            CURRENT,
            &codec::with_crc(name.as_bytes()),
        )
        .map_err(disk_err)?;
        self.remove_unselected()
    }

    fn current_name(&self) -> io::Result<Option<String>> {
        match fs::read(self.snap_dir.join(CURRENT)) {
            Ok(b) => {
                let name = codec::check_crc(&b)?;
                Ok(Some(
                    String::from_utf8(name.to_vec())
                        .map_err(|_| invalid("CURRENT is not UTF-8"))?,
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn current_meta(&self) -> io::Result<Option<(PathBuf, SnapshotMeta)>> {
        let Some(name) = self.current_name()? else {
            return Ok(None);
        };
        let path = self.snap_dir.join(format!("{name}.snap"));
        let reader = SnapshotReader::open(File::open(&path)?)?;
        Ok(Some((path, reader.meta)))
    }

    /// Delete snapshot files other than the selected one (and stale temp
    /// files). Open handles held by readers or transfers stay valid (unix).
    fn remove_unselected(&self) -> io::Result<()> {
        let keep = self.current_name()?.map(|n| format!("{n}.snap"));
        for e in fs::read_dir(&self.snap_dir)? {
            let p = e?.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == CURRENT || Some(name) == keep.as_deref() {
                continue;
            }
            if name.ends_with(".snap") || name.ends_with(".tmp") {
                fs::remove_file(&p)?;
            }
        }
        Ok(())
    }

    fn install(&self, meta: &SnapshotMeta, mut incoming: File) -> io::Result<()> {
        use std::io::{Seek, SeekFrom};
        // 1. Copy into our own directory and verify completely before touching state.
        let name = snapshot_name(meta);
        let tmp = self.snap_dir.join(format!("{name}.tmp"));
        {
            incoming.seek(SeekFrom::Start(0))?;
            let mut out = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)?;
            io::copy(&mut incoming, &mut out)?;
            out.sync_all()?;
        }
        let verified = SnapshotReader::open(File::open(&tmp)?)?.verify_to_end()?;
        if &verified != meta {
            return Err(invalid(
                "snapshot metadata does not match the install request",
            ));
        }
        // 2. Replace the state machine contents in one durable transaction.
        let mut reader = SnapshotReader::open(File::open(&tmp)?)?;
        let mut txn = self.db.begin_write().map_err(store_err)?;
        txn.set_durability(Durability::Immediate)
            .map_err(store_err)?;
        match txn.delete_table(KV) {
            Ok(_) => {}
            Err(e) => return Err(store_err(e)),
        }
        {
            let mut kv = txn.open_table(KV).map_err(store_err)?;
            while let Some((k, v)) = reader.next_pair()? {
                kv.insert(k.as_slice(), v.as_slice()).map_err(store_err)?;
            }
            let mut sys = txn.open_table(SYS).map_err(store_err)?;
            sys.insert(APPLIED, codec::encode(&meta.last_log_id)?.as_slice())
                .map_err(store_err)?;
            sys.insert(MEMBERSHIP, codec::encode(&meta.last_membership)?.as_slice())
                .map_err(store_err)?;
        }
        txn.commit().map_err(store_err)?;
        // 3. Publish the file as the current snapshot.
        fs::rename(&tmp, self.snap_dir.join(format!("{name}.snap")))?;
        noglobe_disk::fsutil::sync_dir(&self.snap_dir).map_err(disk_err)?;
        self.select(&name, meta)
    }
}

fn snapshot_name(meta: &SnapshotMeta) -> String {
    let idx = meta
        .last_log_id
        .map_or_else(|| "none".to_string(), |l| format!("{:020}", l.index));
    format!("{idx}-{}", noglobe_core::time::Timestamp::now().0)
}

/// Builds snapshots from a consistent redb read transaction.
#[derive(Debug)]
pub struct SnapshotBuilder {
    shared: Shared,
}

impl RaftSnapshotBuilder<TypeConfig> for SnapshotBuilder {
    type SnapshotData = File;

    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || shared.build_snapshot())
            .await
            .map_err(|e| io::Error::other(format!("snapshot task: {e}")))?
    }
}

impl RaftStateMachine<TypeConfig> for StateMachine {
    type SnapshotData = File;
    type SnapshotBuilder = SnapshotBuilder;

    async fn applied_state(&mut self) -> Result<(Option<LogId>, StoredMembership), io::Error> {
        self.shared.applied_state()
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where
        Strm: futures_util::Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>>
            + Unpin
            + OptionalSend,
    {
        let mut batch = Vec::new();
        let mut responders = Vec::new();
        while let Some(item) = entries.next().await {
            let (entry, responder) = item?;
            batch.push(entry);
            responders.push(responder);
        }
        if batch.is_empty() {
            return Ok(());
        }
        let shared = self.shared.clone();
        let results = tokio::task::spawn_blocking(move || shared.apply_batch(&batch))
            .await
            .map_err(|e| io::Error::other(format!("apply task: {e}")))??;
        // Responses only after the transaction is durable.
        for (responder, result) in responders.into_iter().zip(results) {
            if let Some(r) = responder {
                r.send(result);
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        SnapshotBuilder {
            shared: self.shared.clone(),
        }
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta,
        snapshot: File,
    ) -> Result<(), io::Error> {
        let shared = self.shared.clone();
        let meta = meta.clone();
        tokio::task::spawn_blocking(move || shared.install(&meta, snapshot))
            .await
            .map_err(|e| io::Error::other(format!("install task: {e}")))?
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, io::Error> {
        match self.shared.current_meta()? {
            Some((path, meta)) => Ok(Some(Snapshot {
                meta,
                snapshot: File::open(path)?,
            })),
            None => Ok(None),
        }
    }
}
