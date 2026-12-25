//! Explicit, guarded disk formatting.
//!
//! Safety rules (ADR-001, recovery.md):
//! * Noglobe never formats implicitly: only this function, invoked from the
//!   `noglobe disk format` command, writes a superblock.
//! * The caller must repeat the disk path as confirmation.
//! * Only an empty directory is formatted (`lost+found` is ignored). The one
//!   exception is resuming a format interrupted by a crash: if the directory
//!   contains nothing but empty layout directories and our own temporary
//!   superblock files, and no superblock, formatting continues.
//! * The primary superblock is the commit point. It is written after the
//!   layout directories exist, so a disk with a valid superblock always has
//!   a complete layout.

use std::fs;
use std::path::{Path, PathBuf};

use noglobe_core::id::{ClusterId, DiskId};

use crate::DiskError;
use crate::fsutil::{self, sync_dir, temp_name};
use crate::layout::{self, IGNORED_ENTRIES, LAYOUT_DIRS, Layout};
use crate::superblock::{DecodeError, Superblock};

#[derive(Debug, Clone)]
pub struct FormatOptions {
    /// Cluster (deployment) this disk will belong to. All disks of a
    /// standalone multi-disk deployment share one cluster id.
    pub cluster_id: ClusterId,
    /// Must resolve to the same canonical path as the disk being formatted.
    pub confirm_path: PathBuf,
}

/// Format `path` as a new Noglobe disk and return its superblock.
pub fn format(path: &Path, opts: &FormatOptions) -> Result<Superblock, DiskError> {
    let root = fs::canonicalize(path).map_err(|e| DiskError::io(path, e))?;
    if !root.is_dir() {
        return Err(DiskError::NotADirectory(root));
    }
    let confirm =
        fs::canonicalize(&opts.confirm_path).unwrap_or_else(|_| opts.confirm_path.clone());
    if confirm != root {
        return Err(DiskError::ConfirmationMismatch {
            expected: root,
            given: opts.confirm_path.clone(),
        });
    }
    let layout = Layout::new(&root);

    for sb_path in [layout.primary_superblock(), layout.backup_superblock()] {
        if let Ok(bytes) = fs::read(&sb_path) {
            let id = Superblock::decode(&bytes)
                .map(|sb| sb.disk_id.to_string())
                .unwrap_or_else(|e: DecodeError| format!("<unreadable superblock: {e}>"));
            return Err(DiskError::AlreadyFormatted(root, id));
        }
    }
    check_empty_or_resumable(&root)?;

    for dir in LAYOUT_DIRS {
        let p = root.join(dir);
        match fs::create_dir(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(DiskError::io(&p, e)),
        }
        sync_dir(&p)?;
    }
    sync_dir(&root)?;

    let sb = Superblock::new(DiskId::generate(), opts.cluster_id);
    let bytes = sb.encode().map_err(|e| DiskError::CorruptSuperblock {
        path: root.clone(),
        reason: e.to_string(),
    })?;
    // Commit point.
    fsutil::write_atomic(&root, layout::SUPERBLOCK_PRIMARY, &bytes)?;
    fsutil::write_atomic(&root, layout::SUPERBLOCK_BACKUP, &bytes)?;

    tracing::warn!(
        target: "audit",
        event = "disk.format",
        path = %root.display(),
        disk_id = %sb.disk_id,
        cluster_id = %sb.cluster_id,
        "formatted disk"
    );
    Ok(sb)
}

fn check_empty_or_resumable(root: &Path) -> Result<(), DiskError> {
    let resumable_files = [
        temp_name(layout::SUPERBLOCK_PRIMARY),
        temp_name(layout::SUPERBLOCK_BACKUP),
    ];
    let entries = fs::read_dir(root).map_err(|e| DiskError::io(root, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| DiskError::io(root, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if IGNORED_ENTRIES.contains(&name.as_str()) || resumable_files.contains(&name) {
            continue;
        }
        let is_empty_layout_dir = LAYOUT_DIRS.contains(&name.as_str())
            && entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
            && fs::read_dir(entry.path())
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
        if !is_empty_layout_dir {
            return Err(DiskError::NotEmpty {
                path: root.to_path_buf(),
                entry: name,
            });
        }
    }
    Ok(())
}
