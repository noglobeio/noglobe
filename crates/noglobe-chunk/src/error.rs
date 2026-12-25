use std::io;
use std::path::PathBuf;

use noglobe_core::id::ChunkId;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ChunkError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Disk(#[from] noglobe_disk::DiskError),
    #[error("chunk {chunk_id} at {path} is corrupt: {reason}")]
    Corrupt {
        chunk_id: ChunkId,
        path: PathBuf,
        reason: String,
    },
    #[error("chunk {0} not found")]
    NotFound(ChunkId),
    #[error("chunk {0} already exists; chunks are immutable")]
    AlreadyExists(ChunkId),
    #[error("chunk would exceed its maximum length of {max} bytes")]
    TooLarge { max: u64 },
    #[error("chunks must not be empty")]
    Empty,
    #[error("range {offset}+{len} is outside chunk of {chunk_len} bytes")]
    RangeOutOfBounds {
        offset: u64,
        len: u64,
        chunk_len: u64,
    },
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Only produced when the `failpoints` feature is enabled.
    #[error("injected crash at {0:?}")]
    InjectedCrash(crate::writer::CrashPoint),
}

impl ChunkError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// True if this error indicates on-disk corruption (as opposed to an
    /// operational error). Callers react by reading another replica and
    /// quarantining this one.
    #[must_use]
    pub fn is_corruption(&self) -> bool {
        matches!(self, Self::Corrupt { .. })
    }
}
