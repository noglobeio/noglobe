//! A metadata Raft group: log store + state machine + OpenRaft instance.
//!
//! Every member serves reads and writes. A write is proposed by the leader;
//! other members hand it over through [`Forward`]. A linearizable read needs
//! a *read barrier* from the leader (ReadIndex: a quorum confirms that it
//! still leads) and then waits until the local state machine has applied up
//! to that point, so the data itself is always read locally.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use openraft::async_runtime::WatchReceiver;
use openraft::error::{ClientWriteError, InitializeError, LinearizableReadError, RaftError};
use openraft::network::{NetSnapshot, RaftNetworkFactory};
use openraft::raft::ReadPolicy;
use openraft::raft::linearizable_read::Linearizer;
use openraft::type_config::alias::WatchReceiverOf;
use openraft::{Config, Raft, RaftMetrics, SnapshotPolicy};
use redb::{Database, ReadableDatabase};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::command::{Command, CommandResult};
use crate::error::MetaError;
use crate::log_store::LogStore;
use crate::payloads::Payloads;
use crate::read::ReadView;
use crate::state_machine::{SnapshotData, StateMachine};
use crate::types::{LogId, MetaNode, RaftNodeId, TypeConfig};

pub type MetaRaft = Raft<TypeConfig, StateMachine>;

/// Tunables for a group. Defaults suit a LAN cluster; tests shorten timers.
#[derive(Debug, Clone)]
pub struct GroupConfig {
    pub heartbeat_ms: u64,
    pub election_timeout_min_ms: u64,
    pub election_timeout_max_ms: u64,
    /// Purge the log after at least this many applied entries, once it is also
    /// as large as the state. Until then it lets a member that was away catch
    /// up without receiving the whole state.
    pub snapshot_every: u64,
    /// A log of this size is purged even if the state is larger.
    pub log_max: u64,
    /// How often purged log segments are looked through.
    pub collect_every: Duration,
    /// They are deleted this long after nothing refers to them any more, for
    /// readers that have just looked something up.
    pub collect_grace: Duration,
    /// Entries kept in the log after a snapshot (for lagging followers).
    pub keep_after_snapshot: u64,
    pub segment_bytes: u64,
}

impl Default for GroupConfig {
    fn default() -> Self {
        Self {
            heartbeat_ms: 100,
            election_timeout_min_ms: 500,
            election_timeout_max_ms: 1000,
            snapshot_every: 10_000,
            log_max: 256 * 1024 * 1024,
            collect_every: Duration::from_secs(20),
            collect_grace: Duration::from_secs(30),
            keep_after_snapshot: 1_000,
            segment_bytes: crate::log_store::DEFAULT_SEGMENT_BYTES,
        }
    }
}

/// What a member must have applied before a read is linearizable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Barrier {
    leader: RaftNodeId,
    noop: LogId,
    committed: Option<LogId>,
}

/// Answer of the member that was asked to act as leader.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Reply<T> {
    Done(T),
    /// Certainly not proposed: this member does not lead.
    NotLeader,
    /// Failed, and it is unknown whether a write took effect.
    Failed(String),
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Transport to the leader for members that are not.
pub trait Forward: Send + Sync + std::fmt::Debug {
    /// `NotLeader` also covers "the request never left this node".
    fn write(&self, leader: RaftNodeId, cmd: Command)
    -> BoxFuture<'_, Reply<(u64, CommandResult)>>;
    fn barrier(&self, leader: RaftNodeId) -> BoxFuture<'_, Reply<Barrier>>;
}

tokio::task_local! {
    /// Reads of the running request must see everything finished before this.
    static REQUEST: Cell<Instant>;
}

/// Run `f` as one request: its reads share a read barrier.
///
/// A client can only expect to see what was finished before it sent the
/// request, so a barrier that began after the request arrived serves all of
/// its reads. Writes inside `f` move that point forward, so later reads see
/// them.
pub async fn one_request<F: Future>(f: F) -> F::Output {
    REQUEST.scope(Cell::new(Instant::now()), f).await
}

/// When the last completed barrier round began, in nanoseconds after `epoch`.
#[derive(Debug, Clone)]
struct LastRound {
    epoch: Instant,
    began: Arc<AtomicU64>,
}

impl LastRound {
    fn nanos(&self, t: Instant) -> u64 {
        let d = t.saturating_duration_since(self.epoch);
        u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
    }
}

type BarrierWaiter = oneshot::Sender<Result<(), MetaError>>;

#[derive(Debug, Clone)]
pub struct MetaGroup {
    id: RaftNodeId,
    raft: MetaRaft,
    db: Arc<Database>,
    payloads: Option<Payloads>,
    /// Upper bound on waiting for a leader with an established lease.
    lease_wait: Duration,
    forward: Option<Arc<dyn Forward>>,
    barriers: mpsc::UnboundedSender<BarrierWaiter>,
    last_round: LastRound,
}

fn raft_err(e: impl std::fmt::Display) -> MetaError {
    MetaError::Raft(e.to_string())
}

const RETRY: Duration = Duration::from_millis(10);

impl MetaGroup {
    /// Open the group stored under `dir` (`dir/log`, `dir/sm`) as member `id`.
    pub async fn open<N>(
        dir: &Path,
        id: RaftNodeId,
        cfg: &GroupConfig,
        network: N,
    ) -> Result<Self, MetaError>
    where
        N: RaftNetworkFactory<TypeConfig>,
        N::Network: NetSnapshot<TypeConfig, SnapshotData = SnapshotData>,
    {
        Self::open_with(dir, id, cfg, network, None).await
    }

    /// Like [`Self::open`]; `forward` lets this member serve requests while
    /// another one leads.
    pub async fn open_with<N>(
        dir: &Path,
        id: RaftNodeId,
        cfg: &GroupConfig,
        network: N,
        forward: Option<Arc<dyn Forward>>,
    ) -> Result<Self, MetaError>
    where
        N: RaftNetworkFactory<TypeConfig>,
        N::Network: NetSnapshot<TypeConfig, SnapshotData = SnapshotData>,
    {
        let log = LogStore::open_with(dir.join("log"), cfg.segment_bytes)?;
        let sm = StateMachine::open_with(dir.join("sm"), Some(&log))?;
        let (db, payloads, collect) = (sm.db(), sm.payloads(), sm.collector(cfg.collect_grace));
        let log_size = log.clone();
        let config = Config {
            cluster_name: "noglobe-meta".into(),
            heartbeat_interval: cfg.heartbeat_ms,
            election_timeout_min: cfg.election_timeout_min_ms,
            election_timeout_max: cfg.election_timeout_max_ms,
            snapshot_policy: SnapshotPolicy::Never,
            max_in_snapshot_log_to_keep: cfg.keep_after_snapshot,
            // Ask first whether the others miss the leader too. A node that is
            // merely slow or cut off then does not end a working leadership,
            // which allows short timeouts.
            enable_pre_vote: Some(true),
            ..Default::default()
        }
        .validate()
        .map_err(raft_err)?;
        let raft = Raft::new(id, Arc::new(config), network, log, sm)
            .await
            .map_err(raft_err)?;
        tokio::spawn(snapshots(
            raft.clone(),
            (cfg.snapshot_every, cfg.log_max),
            log_size,
            dir.join("sm/store.redb"),
        ));
        tokio::spawn(collections(raft.metrics(), cfg.collect_every, collect));
        // A new leader has a lease within two election timeouts; behind a
        // failed leader the election itself comes on top.
        let rounds = if forward.is_some() { 5 } else { 2 };
        let lease_wait = Duration::from_millis(cfg.election_timeout_max_ms.saturating_mul(rounds));
        let lease_wait = if forward.is_some() {
            // Several elections in a row may fail.
            lease_wait.max(Duration::from_secs(8))
        } else {
            lease_wait
        };
        let (barriers, rx) = mpsc::unbounded_channel();
        let group = Self {
            id,
            raft,
            db,
            payloads,
            lease_wait,
            forward,
            barriers,
            last_round: LastRound {
                epoch: Instant::now(),
                began: Arc::default(),
            },
        };
        tokio::spawn(barrier_rounds(
            rx,
            group.id,
            group.raft.clone(),
            group.forward.clone(),
            lease_wait,
            group.last_round.clone(),
        ));
        Ok(group)
    }

    #[must_use]
    pub fn id(&self) -> RaftNodeId {
        self.id
    }

    #[must_use]
    pub fn raft(&self) -> &MetaRaft {
        &self.raft
    }

    /// The member currently believed to lead.
    #[must_use]
    pub fn leader(&self) -> Option<RaftNodeId> {
        self.raft.metrics().borrow_watched().current_leader
    }

    fn not_leader(&self) -> MetaError {
        let metrics = self.raft.metrics();
        let m = metrics.borrow_watched();
        let node = |id| m.membership_config.membership().get_node(id).cloned();
        MetaError::NotLeader {
            leader_id: m.current_leader,
            leader_node: m.current_leader.as_ref().and_then(node),
        }
    }

    #[must_use]
    pub fn is_leader(&self) -> bool {
        self.leader() == Some(self.id)
    }

    /// Initialize a brand-new group with `members` as voters. Calling it on
    /// an already-initialized group is a no-op (safe on every start).
    pub async fn initialize(
        &self,
        members: BTreeMap<RaftNodeId, MetaNode>,
    ) -> Result<(), MetaError> {
        match self.raft.initialize(members).await {
            Ok(()) => Ok(()),
            Err(RaftError::APIError(InitializeError::NotAllowed(_))) => Ok(()),
            Err(e) => Err(raft_err(e)),
        }
    }

    /// Initialize as a single-voter group (standalone).
    pub async fn initialize_single(&self) -> Result<(), MetaError> {
        self.initialize(BTreeMap::from([(self.id, MetaNode::default())]))
            .await
    }

    /// Wait until this node is leader with its lease established (used by a
    /// standalone node after (re)start, whose single voter must re-elect
    /// itself before it can serve linearizable reads and writes).
    pub async fn wait_until_leader(&self, timeout: Duration) -> Result<(), MetaError> {
        let id = self.id();
        self.raft()
            .wait(Some(timeout))
            .metrics(
                move |m| m.current_leader == Some(id) && m.state.is_leader(),
                "this node is leader",
            )
            .await
            .map(|_| ())
            .map_err(|e| MetaError::Unavailable(format!("no leadership within {timeout:?}: {e}")))
    }

    /// Propose a command and wait until it is committed **and applied**.
    pub async fn write(&self, cmd: Command) -> Result<CommandResult, MetaError> {
        Ok(self.write_indexed(cmd).await?.1)
    }

    /// Like [`Self::write`], also returning the command's log index.
    ///
    /// Elections are ridden out within a bounded window. A command is only
    /// proposed again if the first proposal certainly never happened, or if
    /// a second application is harmless ([`Command::is_replayable`]).
    pub async fn write_indexed(&self, cmd: Command) -> Result<(u64, CommandResult), MetaError> {
        let r = self.write_anywhere(cmd).await;
        // Whatever the outcome: a later read of this request must see it.
        let _ = REQUEST.try_with(|since| since.set(Instant::now()));
        r
    }

    async fn write_anywhere(&self, cmd: Command) -> Result<(u64, CommandResult), MetaError> {
        let deadline = Instant::now() + self.lease_wait;
        loop {
            let leader = self.leader();
            let reply = match (leader, &self.forward) {
                (Some(l), Some(f)) if l != self.id => {
                    let lost = || Reply::Failed("the leader was lost while writing".into());
                    let answer = while_leading(&self.raft, l, f.write(l, cmd.clone()));
                    answer.await.unwrap_or_else(lost)
                }
                _ => self.write_here(&cmd).await,
            };
            let failure = match reply {
                Reply::Done(r) => return Ok(r),
                Reply::NotLeader => None,
                Reply::Failed(e) => Some(e),
            };
            let retry = failure.is_none() || cmd.is_replayable();
            if !retry || Instant::now() >= deadline {
                return Err(match failure {
                    None => self.not_leader(),
                    Some(e) => MetaError::Unavailable(e),
                });
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    /// Propose on this member, which should be the leader.
    pub async fn write_here(&self, cmd: &Command) -> Reply<(u64, CommandResult)> {
        // Asked first, because once proposed a loss of leadership leaves the
        // outcome open.
        if !self.is_leader() {
            return Reply::NotLeader;
        }
        match self.raft.client_write(cmd.clone()).await {
            Ok(resp) => Reply::Done((resp.log_id.index, resp.data)),
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(f))) => match f.reason {
                // Both are refusals before anything is appended.
                openraft::error::ForwardReason::LeaseExpired
                | openraft::error::ForwardReason::LeadershipTransfer => Reply::NotLeader,
                openraft::error::ForwardReason::NotLeader => {
                    Reply::Failed("leadership was lost while writing".into())
                }
            },
            Err(e) => Reply::Failed(e.to_string()),
        }
    }

    /// Obtain a read barrier on this member, which should be the leader.
    pub async fn barrier_here(&self) -> Reply<Barrier> {
        barrier_here(self.id, &self.raft).await
    }

    /// Linearizable read of local state behind a read barrier.
    pub async fn read<T>(
        &self,
        f: impl FnOnce(&ReadView) -> io::Result<T>,
    ) -> Result<T, MetaError> {
        let covered = REQUEST.try_with(Cell::get).is_ok_and(|since| {
            self.last_round.began.load(Ordering::Acquire) > self.last_round.nanos(since)
        });
        if !covered {
            let (tx, rx) = oneshot::channel();
            let stopped = || MetaError::Unavailable("the metadata group has stopped".into());
            self.barriers.send(tx).map_err(|_| stopped())?;
            rx.await.map_err(|_| stopped())??;
        }
        self.read_local(f)
    }

    /// Read the locally applied state without a linearizability check.
    /// For diagnostics and tests only; never for serving client requests.
    pub fn read_local<T>(
        &self,
        f: impl FnOnce(&ReadView) -> io::Result<T>,
    ) -> Result<T, MetaError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|e| MetaError::Store(e.to_string()))?;
        let view = ReadView::new(&txn, self.payloads.clone())?;
        Ok(f(&view)?)
    }

    /// Stop the group and make all applied state durable.
    pub async fn shutdown(&self) -> Result<(), MetaError> {
        self.raft.shutdown().await.map_err(raft_err)?;
        let store = |e: redb::Error| MetaError::Store(e.to_string());
        let mut txn = self.db.begin_write().map_err(|e| store(e.into()))?;
        txn.set_durability(redb::Durability::Immediate)
            .map_err(|e| store(e.into()))?;
        txn.commit().map_err(|e| store(e.into()))
    }
}

async fn barrier_here(id: RaftNodeId, raft: &MetaRaft) -> Reply<Barrier> {
    match raft.get_read_linearizer(ReadPolicy::ReadIndex).await {
        Ok(l) => Reply::Done(Barrier {
            leader: id,
            noop: *l.noop_log_id(),
            committed: l.committed().copied(),
        }),
        // Includes a fresh leader that has not committed in its term yet.
        Err(RaftError::APIError(LinearizableReadError::ForwardToLeader(_))) => Reply::NotLeader,
        Err(e) => Reply::Failed(e.to_string()),
    }
}

/// The answer of `leader`, or `None` as soon as this member knows that it leads
/// no longer: a machine that failed never answers.
async fn while_leading<T>(
    raft: &MetaRaft,
    leader: RaftNodeId,
    answer: impl Future<Output = T>,
) -> Option<T> {
    let mut metrics = raft.metrics();
    let deposed = async {
        while metrics.borrow_watched().current_leader == Some(leader) {
            if metrics.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        biased;
        r = answer => Some(r),
        () = deposed => None,
    }
}

/// Serves read barriers in rounds: all reads that wait when a round starts
/// share it. A read never joins a round that began before it, because that
/// round may have missed a write that completed in between.
async fn barrier_rounds(
    mut rx: mpsc::UnboundedReceiver<BarrierWaiter>,
    id: RaftNodeId,
    raft: MetaRaft,
    forward: Option<Arc<dyn Forward>>,
    patience: Duration,
    last_round: LastRound,
) {
    let mut waiting = Vec::new();
    while rx.recv_many(&mut waiting, usize::MAX).await > 0 {
        let began = Instant::now();
        let deadline = began + patience;
        let result = loop {
            let leader = raft.metrics().borrow_watched().current_leader;
            let reply = match (leader, &forward) {
                (Some(l), Some(f)) if l != id => {
                    let answer = while_leading(&raft, l, f.barrier(l)).await;
                    answer.unwrap_or(Reply::NotLeader)
                }
                _ => barrier_here(id, &raft).await,
            };
            let failure = match reply {
                Reply::Done(b) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let l = Linearizer::<TypeConfig>::new(b.leader, b.noop, b.committed, None);
                    match l.try_await_ready(&raft, Some(left)).await {
                        Ok(Ok(_)) => break Ok(()),
                        Ok(Err(_)) => "this node lags behind the leader".to_string(),
                        Err(e) => break Err(e.to_string()),
                    }
                }
                Reply::NotLeader => "no leader is available".to_string(),
                Reply::Failed(e) => e,
            };
            if Instant::now() >= deadline {
                break Err(failure);
            }
            tokio::time::sleep(RETRY).await;
        };
        if result.is_ok() {
            let began = last_round.nanos(began);
            last_round.began.store(began, Ordering::Release);
        }
        for w in waiting.drain(..) {
            let _ = w.send(result.clone().map_err(MetaError::Unavailable));
        }
    }
}

/// Reclaims the space of purged log segments until the group stops.
async fn collections(
    mut metrics: WatchReceiverOf<TypeConfig, RaftMetrics<TypeConfig>>,
    every: Duration,
    collect: impl Fn() -> io::Result<()> + Clone + Send + 'static,
) {
    let mut turn = tokio::time::interval(every);
    loop {
        tokio::select! {
            r = metrics.changed() => match r {
                Ok(()) => continue,
                Err(_) => return,
            },
            _ = turn.tick() => {}
        }
        match tokio::task::spawn_blocking(collect.clone()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::error!(error = %e, "cannot clean up old log segments"),
            Err(_) => return,
        }
    }
}

/// Decides when to purge the log (see [`GroupConfig::snapshot_every`]).
async fn snapshots(raft: MetaRaft, (every, log_max): (u64, u64), log: LogStore, state: PathBuf) {
    let mut metrics = raft.metrics();
    let mut asked_at = 0;
    while metrics.changed().await.is_ok() {
        let (applied, last) = {
            let m = metrics.borrow_watched();
            (
                m.last_applied.map_or(0, |l| l.index),
                m.snapshot.map_or(0, |l| l.index),
            )
        };
        if applied < last.max(asked_at).saturating_add(every) {
            continue;
        }
        let state = std::fs::metadata(&state).map_or(0, |m| m.len());
        if log.bytes().unwrap_or(0) < state.min(log_max) {
            continue;
        }
        asked_at = applied;
        if raft.trigger().snapshot().await.is_err() {
            return;
        }
    }
}
