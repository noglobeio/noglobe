//! Cluster topology records: nodes, disks, failure domains, placement targets.

use serde::{Deserialize, Serialize};

use crate::id::{ClusterId, DiskId, NodeId};

/// Levels of the failure-domain hierarchy, from narrowest to widest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureDomainLevel {
    Disk,
    Host,
    Rack,
    Zone,
}

/// Where a node physically lives. `host` is mandatory; wider levels are
/// optional and, when absent, collapse into the next narrower level for
/// placement purposes (an operator who does not declare racks gets no rack
/// spreading and Noglobe must not claim rack-level fault tolerance).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FailureDomain {
    pub zone: Option<String>,
    pub rack: Option<String>,
    pub host: String,
}

impl FailureDomain {
    /// The label identifying this domain at `level`, or `None` if the level
    /// is not declared. `Disk` is handled by the caller (each disk is its own
    /// domain).
    #[must_use]
    pub fn label(&self, level: FailureDomainLevel) -> Option<&str> {
        match level {
            FailureDomainLevel::Disk | FailureDomainLevel::Host => Some(&self.host),
            FailureDomainLevel::Rack => self.rack.as_deref(),
            FailureDomainLevel::Zone => self.zone.as_deref(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NodeState {
    /// Registered, not yet eligible for new placements.
    Joining,
    Active,
    /// No new placements; data is being moved off. Reversible.
    Draining,
    /// Missed heartbeats. Still a member; its data is still counted.
    Unreachable,
    /// Explicitly removed by an operator after all data was evacuated.
    Decommissioned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiskState {
    Online,
    /// Readable, not writable (operator choice or nearly full).
    ReadOnly,
    /// No new placements; data is being moved off.
    Draining,
    /// Not currently reachable/openable. Data still counted as present for
    /// accounting but not for read/write quorum.
    Offline,
    /// Declared failed by an operator or by the failure detector policy.
    /// Healing re-creates its data elsewhere. Never auto-wiped.
    Failed,
    /// Removed from the cluster after evacuation or replacement completed.
    Retired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDescriptor {
    pub node_id: NodeId,
    pub cluster_id: ClusterId,
    /// Internal (node-to-node) address, e.g. `10.0.0.5:9100`.
    pub internal_addr: String,
    pub failure_domain: FailureDomain,
    pub state: NodeState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskDescriptor {
    pub disk_id: DiskId,
    pub node_id: NodeId,
    /// Mount path on the owning node. Informational: identity is `disk_id`.
    pub path: String,
    pub capacity_bytes: u64,
    pub state: DiskState,
    pub format_version: u32,
}

/// The location of one chunk replica or erasure shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PlacementTarget {
    pub node_id: NodeId,
    pub disk_id: DiskId,
}
