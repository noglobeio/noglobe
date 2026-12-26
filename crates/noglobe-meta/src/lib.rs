//! Noglobe metadata engine.
//!
//! Metadata is a replicated state machine (ADR-002, ADR-014): an ordered
//! **Raft log** (OpenRaft) of [`Command`]s applied deterministically to a
//! transactional **redb** store. Standalone deployments run the same engine
//! as a single-voter group: commit = local fsync, no network.
//!
//! Modules:
//! * [`log_store`]: Raft log on Noglobe segment files (CRC per record, torn
//!   tail truncation, group commit).
//! * [`state_machine`]: redb state machine, snapshots.
//! * [`apply`]: deterministic command semantics (the business logic).
//! * [`keys`]: metadata key layout (data-model.md §6).
//! * [`group`]: a Raft group handle (open, initialize, write, linearizable read).
//! * [`events`]: what notifications and replication still have to deliver.
//! * [`payloads`]: payloads of small objects that stay in the log.
//! * [`network`]: in-process transport used by tests and single-process clusters.

pub mod apply;
pub mod codec;
pub mod command;
pub mod error;
pub mod events;
pub mod group;
pub mod iam;
pub mod keys;
pub mod log_store;
pub mod network;
pub mod payloads;
pub mod read;
pub mod snapshot;
pub mod state_machine;
pub mod types;
mod versions;

pub use command::{
    Command, CommandError, CommandResult, Expired, ExpiredKind, LockChange, Outcome, Setting,
    WhichVersion, WriteCondition,
};
pub use error::MetaError;
pub use group::{MetaGroup, one_request};
pub use types::{MetaNode, RaftNodeId, TypeConfig};
pub use versions::ObjectExpiry;
