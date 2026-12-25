use std::io;
use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum DiskError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{0} is not a directory")]
    NotADirectory(PathBuf),
    #[error(
        "{0} is not a Noglobe disk (no superblock); format it explicitly with `noglobe disk format`"
    )]
    NotFormatted(PathBuf),
    #[error("{0} is already formatted as Noglobe disk {1}; refusing to format again")]
    AlreadyFormatted(PathBuf, String),
    #[error("{path} is not empty (found {entry:?}); Noglobe only formats empty directories")]
    NotEmpty { path: PathBuf, entry: String },
    #[error("format confirmation {given:?} does not match the disk path {expected:?}")]
    ConfirmationMismatch { expected: PathBuf, given: PathBuf },
    #[error("superblock at {path} is corrupt: {reason}")]
    CorruptSuperblock { path: PathBuf, reason: String },
    #[error(
        "primary and backup superblocks at {0} disagree; refusing to guess (run `noglobe disk inspect`)"
    )]
    SuperblockMismatch(PathBuf),
    #[error(
        "disk {path} uses format version {found}, this build supports {supported}; refusing to open"
    )]
    UnsupportedFormat {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error("disk {path} is missing layout directory {dir:?}; refusing to open a damaged layout")]
    LayoutDamaged { path: PathBuf, dir: &'static str },
    #[error("disk {0} is locked by another process")]
    InUse(PathBuf),
}

impl DiskError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
