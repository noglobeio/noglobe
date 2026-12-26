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
//! the log. A durable commit is forced before Raft hears of a snapshot, so log
//! entries are purged only once the state they produced is durable.
//!
//! Snapshots are not files. The database itself is what replaces the purged
//! part of the log, and its contents are only written out in the format of
//! snapshot.rs when another member needs them ([`SnapshotData`]). Otherwise
//! every small object would be written once more for nothing.
//!
//! ```text
//! {dir}/store.redb                state machine
//! {dir}/snapshots/                files of versions before 0.4
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use noglobe_core::time::Timestamp;
use openraft::storage::{EntryResponder, RaftSnapshotBuilder, RaftStateMachine};
use openraft::type_config::alias::SnapshotOf;
use openraft::{EntryPayload, OptionalSend};
use redb::{
    Database, Durability, ReadTransaction, ReadableDatabase, ReadableTable, TableDefinition,
};

use crate::apply::{KV, apply_command};
use crate::codec::{self, invalid};
use crate::command::{CommandResult, Outcome};
use crate::keys;
use crate::log_store::LogStore;
use crate::payloads::{Export, Payloads};
use crate::snapshot::{SnapshotReader, SnapshotWriter};
use crate::types::{Entry, LogId, SnapshotMeta, StoredMembership, TypeConfig};

/// Memory for pages of the database. What they take is about four times this
/// number, and a larger cache gains little: other pages come from the cache of
/// the operating system.
const CACHE: usize = 16 * 1024 * 1024;

pub const SYS: TableDefinition<&str, &[u8]> = TableDefinition::new("sys");
const APPLIED: &str = "applied";
const MEMBERSHIP: &str = "membership";

/// Make applied state durable at least every this many entries…
pub const DURABLE_EVERY_ENTRIES: u64 = 4096;
/// …or this often while entries are being applied.
pub const DURABLE_EVERY: Duration = Duration::from_millis(500);

#[derive(Debug)]
struct DurableMark {
    entries_since: u64,
    last: Instant,
}

/// A view of the state that can be written out.
#[allow(missing_debug_implementations)]
pub struct StateView {
    txn: ReadTransaction,
    dir: PathBuf,
    payloads: Option<(Payloads, Export)>,
}

/// Contents of a snapshot.
pub enum SnapshotData {
    /// The state as of a read transaction, written out on demand.
    State(Box<StateView>),
    /// Received from another member.
    File(File),
}

impl std::fmt::Debug for SnapshotData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::State(..) => "SnapshotData::State",
            Self::File(_) => "SnapshotData::File",
        })
    }
}

impl SnapshotData {
    /// The snapshot as an unnamed file, positioned at its beginning. Blocks
    /// while the state is written.
    pub fn into_file(self, meta: &SnapshotMeta) -> io::Result<File> {
        let StateView { txn, dir, payloads } = match self {
            Self::File(mut f) => {
                f.rewind()?;
                return Ok(f);
            }
            Self::State(v) => *v,
        };
        let path = dir.join(format!("snapshot-{}.tmp", Timestamp::now().0));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        // Nothing is left behind however this ends.
        fs::remove_file(&path)?;
        let mut w = SnapshotWriter::new(file, meta)?;
        match txn.open_table(KV) {
            Ok(kv) => {
                for item in kv.iter().map_err(store_err)? {
                    let (k, v) = item.map_err(store_err)?;
                    if k.value().starts_with(keys::NODE_LOCAL) {
                        continue;
                    }
                    let whole = match &payloads {
                        Some((p, _)) => p.portable(v.value())?,
                        None => None,
                    };
                    w.pair(k.value(), whole.as_deref().unwrap_or(v.value()))?;
                }
            }
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(e) => return Err(store_err(e)),
        }
        let mut file = w.finish()?;
        file.rewind()?;
        Ok(file)
    }
}

pub type Snapshot = SnapshotOf<TypeConfig, SnapshotData>;

fn store_err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("redb: {e}"))
}

#[derive(Debug, Clone)]
struct Shared {
    db: Arc<Database>,
    dir: PathBuf,
    durable: Arc<Mutex<DurableMark>>,
    /// The log, if payloads stay in it.
    log: Option<(LogStore, Payloads)>,
}

#[derive(Debug)]
pub struct StateMachine {
    shared: Shared,
}

impl StateMachine {
    /// Open the state in `dir`, with all payloads in the database.
    pub fn open(dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_with(dir, None)
    }

    /// Open the state in `dir`; payloads of small objects stay in `log`.
    pub fn open_with(dir: impl AsRef<Path>, log: Option<&LogStore>) -> io::Result<Self> {
        let log = match log {
            Some(l) => Some((l.clone(), l.payloads()?)),
            None => None,
        };
        let dir = dir.as_ref();
        fs::create_dir_all(dir)?;
        // The default is 1 GiB. What is not in this cache is in that of the
        // operating system, which gives memory back when it is needed.
        let db = Database::builder()
            .set_cache_size(CACHE)
            .create(dir.join("store.redb"))
            .map_err(store_err)?;
        let shared = Shared {
            db: Arc::new(db),
            dir: dir.to_path_buf(),
            durable: Arc::new(Mutex::new(DurableMark {
                entries_since: 0,
                last: Instant::now(),
            })),
            log,
        };
        shared.remove_old_snapshots()?;
        Ok(Self { shared })
    }

    /// Make all applied state durable now (also done before snapshots).
    pub fn flush(&self) -> io::Result<()> {
        self.shared.flush_durable()
    }

    /// Reclaim the space of purged log segments.
    pub fn collector(
        &self,
        grace: Duration,
    ) -> impl Fn() -> io::Result<()> + Clone + Send + 'static {
        let shared = self.shared.clone();
        move || match &shared.log {
            Some((_, p)) => p.collect(&shared.db, grace, || shared.flush_durable()),
            None => Ok(()),
        }
    }

    /// Reads payloads that are not in the database.
    #[must_use]
    pub fn payloads(&self) -> Option<Payloads> {
        self.shared.log.as_ref().map(|(_, p)| p.clone())
    }

    /// Handle for linearizable reads (see `MetaGroup::read`).
    #[must_use]
    pub fn db(&self) -> Arc<Database> {
        self.shared.db.clone()
    }
}

impl Shared {
    fn applied_state(&self) -> io::Result<(Option<LogId>, StoredMembership)> {
        applied_state(&self.db.begin_read().map_err(store_err)?)
    }

    /// Apply a batch in one durable transaction; returns one result per entry.
    fn apply_batch(&self, entries: &[Entry]) -> io::Result<Vec<CommandResult>> {
        let durability = self.next_durability(entries.len() as u64)?;
        let mut txn = self.db.begin_write().map_err(store_err)?;
        txn.set_durability(durability).map_err(store_err)?;
        let mut results = Vec::with_capacity(entries.len());
        let mut last = None;
        let mut membership = None;
        let places = match &self.log {
            Some((log, _)) => log.places(entries)?,
            None => Vec::new(),
        };
        for (i, entry) in entries.iter().enumerate() {
            last = Some(entry.log_id);
            match &entry.payload {
                EntryPayload::Blank => results.push(Ok(Outcome::Done)),
                EntryPayload::Normal(cmd) => {
                    let place = places.get(i).and_then(Option::as_ref);
                    results.push(apply_command(&txn, cmd, entry.log_id.index, place)?)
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

    /// The state as it is now; `None` before anything was applied.
    fn snapshot(&self) -> io::Result<Option<Snapshot>> {
        let txn = self.db.begin_read().map_err(store_err)?;
        let (last_log_id, last_membership) = applied_state(&txn)?;
        Ok(last_log_id.map(|l| Snapshot {
            meta: SnapshotMeta {
                last_log_id: Some(l),
                last_membership,
            },
            snapshot: SnapshotData::State(Box::new(StateView {
                txn,
                dir: self.dir.clone(),
                payloads: self.log.as_ref().map(|(_, p)| (p.clone(), p.export())),
            })),
        }))
    }

    /// Delete the snapshot files of earlier versions. The database holds
    /// everything they do, which is checked first.
    fn remove_old_snapshots(&self) -> io::Result<()> {
        let dir = self.dir.join("snapshots");
        let name = match fs::read(dir.join("CURRENT")) {
            Ok(b) => String::from_utf8(codec::check_crc(&b)?.to_vec())
                .map_err(|_| invalid("CURRENT is not UTF-8"))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let old = SnapshotReader::open(File::open(dir.join(format!("{name}.snap")))?)?;
        if self.applied_state()?.0 < old.meta.last_log_id {
            return Err(invalid("the state machine is older than its last snapshot"));
        }
        // CURRENT last, so that an interrupted removal is repeated.
        for e in fs::read_dir(&dir)? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "snap" || x == "tmp") {
                fs::remove_file(&p)?;
            }
        }
        fs::remove_file(dir.join("CURRENT"))?;
        fs::remove_dir(&dir)
    }

    fn install(&self, meta: &SnapshotMeta, incoming: SnapshotData) -> io::Result<()> {
        // 1. Verify it completely before touching the state.
        let mut file = incoming.into_file(meta)?;
        let verified = SnapshotReader::open(file.try_clone()?)?.verify_to_end()?;
        if &verified != meta {
            return Err(invalid(
                "snapshot metadata does not match the install request",
            ));
        }
        // 2. Replace the contents in one durable transaction.
        file.rewind()?;
        let mut reader = SnapshotReader::open(file)?;
        let mut txn = self.db.begin_write().map_err(store_err)?;
        txn.set_durability(Durability::Immediate)
            .map_err(store_err)?;
        txn.delete_table(KV).map_err(store_err)?;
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
        txn.commit().map_err(store_err)
    }
}

/// Last applied log id and membership, from the same view as the data.
fn applied_state(txn: &ReadTransaction) -> io::Result<(Option<LogId>, StoredMembership)> {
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

/// Makes the state durable, after which the log behind it may go.
#[derive(Debug)]
pub struct SnapshotBuilder {
    shared: Shared,
}

impl RaftSnapshotBuilder<TypeConfig> for SnapshotBuilder {
    type SnapshotData = SnapshotData;

    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        let shared = self.shared.clone();
        let build = move || {
            shared.flush_durable()?;
            let s = shared.snapshot()?;
            s.ok_or_else(|| io::Error::other("nothing was applied yet"))
        };
        tokio::task::spawn_blocking(build)
            .await
            .map_err(|e| io::Error::other(format!("snapshot task: {e}")))?
    }
}

impl RaftStateMachine<TypeConfig> for StateMachine {
    type SnapshotData = SnapshotData;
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
        snapshot: SnapshotData,
    ) -> Result<(), io::Error> {
        let shared = self.shared.clone();
        let meta = meta.clone();
        tokio::task::spawn_blocking(move || shared.install(&meta, snapshot))
            .await
            .map_err(|e| io::Error::other(format!("install task: {e}")))?
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, io::Error> {
        self.shared.snapshot()
    }
}
