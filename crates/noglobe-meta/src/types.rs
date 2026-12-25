//! OpenRaft type configuration.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::command::{Command, CommandResult};

/// Raft member id. Assigned by the control group when a node joins (P2);
/// the persistent node identity (`noglobe_core::id::NodeId`) is carried in
/// [`MetaNode`].
pub type RaftNodeId = u64;

/// Per-member information stored in Raft membership.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaNode {
    /// Internal RPC address (empty for in-process members).
    pub addr: String,
}

impl fmt::Display for MetaNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.addr.is_empty() {
            f.write_str("<local>")
        } else {
            f.write_str(&self.addr)
        }
    }
}

openraft::declare_raft_types!(
    /// Noglobe metadata Raft types.
    pub TypeConfig:
        D = Command,
        R = CommandResult,
        NodeId = RaftNodeId,
        Node = MetaNode,
);

pub type Entry = openraft::type_config::alias::EntryOf<TypeConfig>;
pub type LogId = openraft::type_config::alias::LogIdOf<TypeConfig>;
pub type Vote = openraft::type_config::alias::VoteOf<TypeConfig>;
pub type StoredMembership = openraft::type_config::alias::StoredMembershipOf<TypeConfig>;
pub type SnapshotMeta = openraft::type_config::alias::SnapshotMetaOf<TypeConfig>;
