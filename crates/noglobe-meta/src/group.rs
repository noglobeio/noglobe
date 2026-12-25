//! A metadata Raft group: log store + state machine + OpenRaft instance.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use openraft::error::{ClientWriteError, ForwardReason, InitializeError, RaftError};
use openraft::network::{NetSnapshot, RaftNetworkFactory};
use openraft::raft::ReadPolicy;
use openraft::{Config, Raft, SnapshotPolicy};
use redb::{Database, ReadableDatabase};

use crate::command::{Command, CommandResult};
use crate::error::MetaError;
use crate::log_store::LogStore;
use crate::read::ReadView;
use crate::state_machine::StateMachine;
use crate::types::{MetaNode, RaftNodeId, TypeConfig};

pub type MetaRaft = Raft<TypeConfig, StateMachine>;

/// Tunables for a group. Defaults suit a LAN cluster; tests shorten timers.
#[derive(Debug, Clone)]
pub struct GroupConfig {
    pub heartbeat_ms: u64,
    pub election_timeout_min_ms: u64,
    pub election_timeout_max_ms: u64,
    /// Build a snapshot after this many applied entries.
    pub snapshot_every: u64,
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
            keep_after_snapshot: 1_000,
            segment_bytes: crate::log_store::DEFAULT_SEGMENT_BYTES,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MetaGroup {
    id: RaftNodeId,
    raft: MetaRaft,
    db: Arc<Database>,
    /// Upper bound on waiting for a new leader's lease before a write.
    lease_wait: Duration,
}

fn raft_err(e: impl std::fmt::Display) -> MetaError {
    MetaError::Raft(e.to_string())
}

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
        N::Network: NetSnapshot<TypeConfig, SnapshotData = std::fs::File>,
    {
        let log = LogStore::open_with(dir.join("log"), cfg.segment_bytes)?;
        let sm = StateMachine::open(dir.join("sm"))?;
        let db = sm.db();
        let config = Config {
            cluster_name: "noglobe-meta".into(),
            heartbeat_interval: cfg.heartbeat_ms,
            election_timeout_min: cfg.election_timeout_min_ms,
            election_timeout_max: cfg.election_timeout_max_ms,
            snapshot_policy: SnapshotPolicy::LogsSinceLast(cfg.snapshot_every),
            max_in_snapshot_log_to_keep: cfg.keep_after_snapshot,
            ..Default::default()
        }
        .validate()
        .map_err(raft_err)?;
        let raft = Raft::new(id, Arc::new(config), network, log, sm)
            .await
            .map_err(raft_err)?;
        let lease_wait = Duration::from_millis(cfg.election_timeout_max_ms.saturating_mul(2));
        Ok(Self {
            id,
            raft,
            db,
            lease_wait,
        })
    }

    #[must_use]
    pub fn id(&self) -> RaftNodeId {
        self.id
    }

    #[must_use]
    pub fn raft(&self) -> &MetaRaft {
        &self.raft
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

    /// Initialize as a single-voter group (standalone).
    pub async fn initialize_single(&self) -> Result<(), MetaError> {
        self.initialize(BTreeMap::from([(self.id, MetaNode::default())]))
            .await
    }

    /// Propose a command and wait until it is committed **and applied**.
    pub async fn write(&self, cmd: Command) -> Result<CommandResult, MetaError> {
        Ok(self.write_indexed(cmd).await?.1)
    }

    /// Like [`Self::write`], also returning the command's log index.
    ///
    /// A freshly elected leader refuses writes until its leader lease is
    /// established (`ForwardReason::LeaseExpired`). That refusal happens
    /// before anything is appended, so it is retried here within a bounded
    /// window instead of being surfaced to clients.
    pub async fn write_indexed(&self, cmd: Command) -> Result<(u64, CommandResult), MetaError> {
        let deadline = tokio::time::Instant::now() + self.lease_wait;
        loop {
            match self.raft.client_write(cmd.clone()).await {
                Ok(resp) => return Ok((resp.log_id.index, resp.data)),
                Err(RaftError::APIError(ClientWriteError::ForwardToLeader(f))) => {
                    if f.reason == ForwardReason::LeaseExpired
                        && tokio::time::Instant::now() < deadline
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        continue;
                    }
                    return Err(MetaError::NotLeader {
                        leader_id: f.leader_id,
                        leader_node: f.leader_node,
                    });
                }
                Err(e) => return Err(raft_err(e)),
            }
        }
    }

    /// Linearizable read: confirm leadership with a quorum (ReadIndex), wait
    /// until the state machine has applied up to that point, then read.
    pub async fn read<T>(
        &self,
        f: impl FnOnce(&ReadView) -> io::Result<T>,
    ) -> Result<T, MetaError> {
        // Like writes, a freshly elected leader cannot serve ReadIndex reads
        // until it has committed an entry in its term; that refusal (and a
        // transient "no leader known" during election) is retried within the
        // same bounded window. A redirect to another node is returned at once.
        let deadline = tokio::time::Instant::now() + self.lease_wait;
        loop {
            match self.raft.ensure_linearizable(ReadPolicy::ReadIndex).await {
                Ok(_) => break,
                Err(RaftError::APIError(
                    openraft::error::LinearizableReadError::ForwardToLeader(f),
                )) => {
                    let transient = f.reason == ForwardReason::LeaseExpired
                        || f.leader_id.is_none()
                        || f.leader_id == Some(self.id());
                    if transient && tokio::time::Instant::now() < deadline {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        continue;
                    }
                    return Err(MetaError::NotLeader {
                        leader_id: f.leader_id,
                        leader_node: f.leader_node,
                    });
                }
                Err(other) => return Err(MetaError::Unavailable(other.to_string())),
            }
        }
        let txn = self
            .db
            .begin_read()
            .map_err(|e| MetaError::Store(e.to_string()))?;
        let view = ReadView::new(&txn)?;
        Ok(f(&view)?)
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
        let view = ReadView::new(&txn)?;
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
