//! Noglobe chunk engine (local disk).
//!
//! A *chunk* is an immutable file holding up to `max_len` logical bytes,
//! stored as interleaved `data ‖ crc32c` blocks between a fixed 4 KiB header
//! and a 64-byte footer that carries the logical length and a BLAKE3 digest.
//! See `docs/architecture/storage-format.md` §3.
//!
//! Guarantees provided here:
//! * A chunk file appears under `chunks/` only after its complete content
//!   (including a valid footer) has been fsynced, and the link is made
//!   durable by fsyncing the parent directory before `finish` returns.
//! * Publication into `chunks/` never replaces an existing file.
//! * Every byte returned by a read has been verified against its block CRC.
//! * Chunks up to 1 MiB are collected in memory and appended to a *pack*, where
//!   many of them share one flush ([`pack`]). Larger ones are written as they
//!   arrive, with 1 MiB in memory.
//!
//! The API is synchronous; async callers run it on a blocking pool.

pub mod erasure;
pub mod error;
pub mod format;
mod matrix;
pub mod pack;
pub mod reader;
pub mod store;
pub mod writer;

pub use error::ChunkError;
pub use pack::PACK_MAX;
pub use reader::ChunkReader;
pub use store::{ChunkStore, StagingReport};
pub use writer::{ChunkInfo, ChunkWriter, CrashPoint};
