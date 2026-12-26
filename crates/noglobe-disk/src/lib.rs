//! Noglobe disk format.
//!
//! Responsibilities of this crate (see `docs/architecture/storage-format.md`):
//! * the versioned, checksummed disk **superblock** that binds a directory to
//!   a `DiskId` and `ClusterId`;
//! * the fixed **directory layout** of a formatted disk;
//! * **explicit, guarded formatting** — nothing in Noglobe formats a disk
//!   implicitly;
//! * **opening** a disk exclusively, with superblock redundancy checks;
//! * crash-safe file primitives (`fsutil`).
//!
//! The chunk engine, staging/publication and scrubbing build on this crate in
//! later milestones (see `docs/implementation/roadmap.md`).

pub mod direct;
pub mod disk;
pub mod error;
pub mod format;
pub mod fsutil;
pub mod layout;
pub mod pool;
pub mod superblock;

pub use disk::{Disk, SlotStatus, SuperblockHealth, inspect, open};
pub use error::DiskError;
pub use format::{FormatOptions, format};
pub use superblock::Superblock;
