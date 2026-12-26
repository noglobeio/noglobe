//! In-process Raft transport.
//!
//! Connects groups living in the same process: used by tests (with fault
//! injection) and as the transport of a single-voter standalone group, which
//! never sends RPCs. The gRPC transport arrives with the cluster layer (M6).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

use openraft::AnyError;
use openraft::error::{NetworkError, RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::{RPCOption, RaftNetworkFactory, v2::RaftNetworkV2};
use openraft::raft::{
    AppendEntriesRequest, AppendResult, SnapshotResponse, VoteRequest, VoteResponse,
};
use openraft::type_config::alias::VoteOf;

use crate::group::MetaRaft;
use crate::state_machine::{Snapshot, SnapshotData};
use crate::types::{MetaNode, RaftNodeId, TypeConfig};

#[derive(Debug, Default)]
struct RouterState {
    nodes: HashMap<RaftNodeId, MetaRaft>,
    /// Nodes cut off from everyone (simulated partition / crash).
    isolated: HashSet<RaftNodeId>,
}

/// Routes RPCs between in-process Raft instances.
#[derive(Debug, Clone, Default)]
pub struct LocalRouter {
    state: Arc<Mutex<RouterState>>,
}

impl LocalRouter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, id: RaftNodeId, raft: MetaRaft) {
        if let Ok(mut s) = self.state.lock() {
            s.nodes.insert(id, raft);
        }
    }

    pub fn unregister(&self, id: RaftNodeId) {
        if let Ok(mut s) = self.state.lock() {
            s.nodes.remove(&id);
        }
    }

    /// Cut `id` off from all other nodes (both directions).
    pub fn isolate(&self, id: RaftNodeId) {
        if let Ok(mut s) = self.state.lock() {
            s.isolated.insert(id);
        }
    }

    pub fn heal(&self, id: RaftNodeId) {
        if let Ok(mut s) = self.state.lock() {
            s.isolated.remove(&id);
        }
    }

    fn route(&self, from: RaftNodeId, to: RaftNodeId) -> Result<MetaRaft, Unreachable<TypeConfig>> {
        let s = self
            .state
            .lock()
            .map_err(|_| unreachable("router poisoned"))?;
        if s.isolated.contains(&from) || s.isolated.contains(&to) {
            return Err(unreachable("partitioned"));
        }
        s.nodes
            .get(&to)
            .cloned()
            .ok_or_else(|| unreachable("node not running"))
    }
}

fn unreachable(msg: &str) -> Unreachable<TypeConfig> {
    Unreachable::new(&AnyError::error(msg))
}

/// The factory handed to one Raft instance (knows its own id).
#[derive(Debug, Clone)]
pub struct LocalNetwork {
    pub router: LocalRouter,
    pub from: RaftNodeId,
}

impl RaftNetworkFactory<TypeConfig> for LocalNetwork {
    type Network = LocalConnection;

    async fn new_client(&mut self, target: RaftNodeId, _node: &MetaNode) -> Self::Network {
        LocalConnection {
            router: self.router.clone(),
            from: self.from,
            to: target,
        }
    }
}

#[derive(Debug)]
pub struct LocalConnection {
    router: LocalRouter,
    from: RaftNodeId,
    to: RaftNodeId,
}

fn net_err(e: impl std::fmt::Display) -> NetworkError<TypeConfig> {
    NetworkError::new(&AnyError::error(e.to_string()))
}

impl RaftNetworkV2<TypeConfig> for LocalConnection {
    type SnapshotData = SnapshotData;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        let target = self.router.route(self.from, self.to)?;
        target
            .append_entries(rpc)
            .await
            .map_err(|e| RPCError::Network(net_err(e)))
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        let target = self.router.route(self.from, self.to)?;
        target
            .vote(rpc)
            .await
            .map_err(|e| RPCError::Network(net_err(e)))
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<TypeConfig>,
        snapshot: Snapshot,
        _cancel: impl Future<Output = ReplicationClosed> + Send + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let target = self.router.route(self.from, self.to)?;
        target
            .install_full_snapshot(vote, snapshot)
            .await
            .map_err(|e| StreamingError::Network(net_err(e)))
    }
}
