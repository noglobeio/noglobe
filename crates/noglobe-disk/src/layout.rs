//! Fixed directory layout of a formatted disk (layout version 1).
//!
//! ```text
//! <root>/
//!   noglobe.sb          primary superblock          (commit point of `format`)
//!   noglobe.sb.backup   backup superblock
//!   noglobe.lock        advisory exclusive lock, held while a process uses the disk
//!   chunks/            committed chunk files
//!   packs/             many small chunks in few files; made when first used
//!   staging/           in-flight writes; never referenced by committed metadata
//!   meta/              embedded metadata store (standalone mode)
//!   quarantine/        corrupt or orphaned data moved aside; never auto-deleted
//! ```

use std::path::{Path, PathBuf};

pub const SUPERBLOCK_PRIMARY: &str = "noglobe.sb";
pub const SUPERBLOCK_BACKUP: &str = "noglobe.sb.backup";
pub const LOCK_FILE: &str = "noglobe.lock";

pub const CHUNKS_DIR: &str = "chunks";
pub const PACKS_DIR: &str = "packs";
pub const STAGING_DIR: &str = "staging";
pub const META_DIR: &str = "meta";
pub const QUARANTINE_DIR: &str = "quarantine";

/// Directories created by `format`, in creation order.
pub const LAYOUT_DIRS: &[&str] = &[CHUNKS_DIR, STAGING_DIR, META_DIR, QUARANTINE_DIR];

/// Entries a filesystem may create on its own that do not make a directory
/// "non-empty" for formatting purposes.
pub const IGNORED_ENTRIES: &[&str] = &["lost+found"];

#[derive(Debug, Clone)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn primary_superblock(&self) -> PathBuf {
        self.root.join(SUPERBLOCK_PRIMARY)
    }

    #[must_use]
    pub fn backup_superblock(&self) -> PathBuf {
        self.root.join(SUPERBLOCK_BACKUP)
    }

    #[must_use]
    pub fn lock_file(&self) -> PathBuf {
        self.root.join(LOCK_FILE)
    }

    #[must_use]
    pub fn chunks(&self) -> PathBuf {
        self.root.join(CHUNKS_DIR)
    }

    #[must_use]
    pub fn packs(&self) -> PathBuf {
        self.root.join(PACKS_DIR)
    }

    #[must_use]
    pub fn staging(&self) -> PathBuf {
        self.root.join(STAGING_DIR)
    }

    #[must_use]
    pub fn meta(&self) -> PathBuf {
        self.root.join(META_DIR)
    }

    #[must_use]
    pub fn quarantine(&self) -> PathBuf {
        self.root.join(QUARANTINE_DIR)
    }
}
