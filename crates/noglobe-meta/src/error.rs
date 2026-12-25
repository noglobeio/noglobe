use thiserror::Error;

use crate::types::{MetaNode, RaftNodeId};

/// Errors from the metadata group API. Deterministic command outcomes
/// (e.g. `NoSuchBucket`) are not errors here; see [`crate::CommandError`].
#[derive(Debug, Error)]
pub enum MetaError {
    #[error("not the leader; leader is {leader_id:?} at {leader_node:?}")]
    NotLeader {
        leader_id: Option<RaftNodeId>,
        leader_node: Option<MetaNode>,
    },
    #[error("metadata group unavailable: {0}")]
    Unavailable(String),
    #[error("metadata storage error: {0}")]
    Storage(#[from] std::io::Error),
    #[error("metadata store error: {0}")]
    Store(String),
    #[error("raft error: {0}")]
    Raft(String),
}
