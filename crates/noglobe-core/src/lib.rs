//! Noglobe core domain model.
//!
//! This crate is deliberately free of I/O, async runtimes and storage
//! dependencies. It defines the vocabulary shared by every other crate:
//! identifiers, validated names, object manifests, topology records and
//! durability policies. See `docs/architecture/data-model.md`.
//!
//! Serialization note: types here are persisted with a compact positional
//! binary format (postcard) in the metadata store. Enums therefore use serde's
//! default external tagging; internally tagged enums (`#[serde(tag = ...)]`)
//! are not allowed in this crate.

pub mod bucket;
pub mod checksum;
pub mod error;
pub mod id;
pub mod manifest;
pub mod name;
pub mod policy;
pub mod time;
pub mod topology;

pub use error::ValidationError;

/// Software version of this build, as reported by every binary.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
