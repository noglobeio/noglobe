//! Opening and inspecting formatted disks.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::DiskError;
use crate::fsutil::write_atomic;
use crate::layout::{LAYOUT_DIRS, Layout};
use crate::layout::{SUPERBLOCK_BACKUP, SUPERBLOCK_PRIMARY};
use crate::superblock::{DISK_FORMAT_VERSION, OLDEST_FORMAT_VERSION, Superblock};

/// Result of reading one superblock slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum SlotStatus {
    Valid { superblock: Superblock },
    Missing,
    Corrupt { reason: String },
}

impl SlotStatus {
    fn read(path: &Path) -> Result<Self, DiskError> {
        match fs::read(path) {
            Ok(bytes) => Ok(match Superblock::decode(&bytes) {
                Ok(superblock) => Self::Valid { superblock },
                Err(e) => Self::Corrupt {
                    reason: e.to_string(),
                },
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::Missing),
            Err(e) => Err(DiskError::io(path, e)),
        }
    }

    fn valid(&self) -> Option<&Superblock> {
        match self {
            Self::Valid { superblock } => Some(superblock),
            _ => None,
        }
    }
}

/// Redundancy state of the superblock pair of an opened disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum SuperblockHealth {
    Healthy,
    /// One copy is missing or corrupt. The disk is usable; an operator should
    /// run the (planned) `noglobe disk repair-superblock` command. Noglobe does
    /// not rewrite superblocks automatically.
    Degraded {
        primary: SlotStatus,
        backup: SlotStatus,
    },
}

/// Read-only report of both superblock slots. Takes no lock and modifies
/// nothing; safe to run against a disk in use.
#[derive(Debug, Clone, Serialize)]
pub struct InspectReport {
    pub path: PathBuf,
    pub primary: SlotStatus,
    pub backup: SlotStatus,
}

pub fn inspect(path: &Path) -> Result<InspectReport, DiskError> {
    let layout = Layout::new(path);
    Ok(InspectReport {
        path: path.to_path_buf(),
        primary: SlotStatus::read(&layout.primary_superblock())?,
        backup: SlotStatus::read(&layout.backup_superblock())?,
    })
}

/// An opened disk. Holds an exclusive advisory lock for its lifetime so two
/// Noglobe processes can never write the same disk concurrently.
#[derive(Debug)]
pub struct Disk {
    layout: Layout,
    superblock: Superblock,
    health: SuperblockHealth,
    _lock: File,
}

impl Disk {
    #[must_use]
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    #[must_use]
    pub fn superblock(&self) -> &Superblock {
        &self.superblock
    }

    #[must_use]
    pub fn health(&self) -> &SuperblockHealth {
        &self.health
    }

    /// Record in the superblock that the disk may contain everything version
    /// [`DISK_FORMAT_VERSION`] allows, so that older builds refuse it instead
    /// of overlooking data. Changes no data. A missing or damaged copy of the
    /// superblock stays as it is.
    pub fn upgrade(&mut self) -> Result<(), DiskError> {
        if self.superblock.format_version == DISK_FORMAT_VERSION {
            return Ok(());
        }
        let from = self.superblock.format_version;
        let mut new = self.superblock.clone();
        new.format_version = DISK_FORMAT_VERSION;
        let root = self.layout.root();
        let bytes = new.encode().map_err(|e| DiskError::CorruptSuperblock {
            path: root.to_path_buf(),
            reason: e.to_string(),
        })?;
        for name in [SUPERBLOCK_PRIMARY, SUPERBLOCK_BACKUP] {
            if SlotStatus::read(&root.join(name))?.valid().is_some() {
                write_atomic(root, name, &bytes)?;
            }
        }
        tracing::info!(target: "audit", event = "disk.upgrade", path = %root.display(), from, to = DISK_FORMAT_VERSION, "disk format upgraded");
        self.superblock = new;
        Ok(())
    }
}

/// A crash during [`Disk::upgrade`] leaves copies that differ only in their
/// version; the newer one counts.
fn newer<'a>(a: &'a Superblock, b: &'a Superblock) -> Option<&'a Superblock> {
    let (old, new) = if a.format_version <= b.format_version {
        (a, b)
    } else {
        (b, a)
    };
    let same = Superblock {
        format_version: new.format_version,
        ..old.clone()
    };
    (same == *new).then_some(new)
}

/// Open a formatted disk. Never formats, repairs or creates layout entries
/// other than the lock file.
pub fn open(path: &Path) -> Result<Disk, DiskError> {
    let root = fs::canonicalize(path).map_err(|e| DiskError::io(path, e))?;
    if !root.is_dir() {
        return Err(DiskError::NotADirectory(root));
    }
    let report = inspect(&root)?;
    let superblock = match (report.primary.valid(), report.backup.valid()) {
        (Some(p), Some(b)) => match newer(p, b) {
            Some(sb) => sb.clone(),
            None => return Err(DiskError::SuperblockMismatch(root)),
        },
        (Some(sb), None) | (None, Some(sb)) => sb.clone(),
        (None, None) => {
            if let SlotStatus::Corrupt { reason } = &report.primary {
                return Err(DiskError::CorruptSuperblock {
                    path: root,
                    reason: reason.clone(),
                });
            }
            if let SlotStatus::Corrupt { reason } = &report.backup {
                return Err(DiskError::CorruptSuperblock {
                    path: root,
                    reason: reason.clone(),
                });
            }
            return Err(DiskError::NotFormatted(root));
        }
    };
    if !(OLDEST_FORMAT_VERSION..=DISK_FORMAT_VERSION).contains(&superblock.format_version) {
        return Err(DiskError::UnsupportedFormat {
            path: root,
            found: superblock.format_version,
            supported: DISK_FORMAT_VERSION,
        });
    }
    let health = if report.primary.valid().is_some() && report.backup.valid().is_some() {
        SuperblockHealth::Healthy
    } else {
        tracing::warn!(path = %root.display(), "superblock redundancy degraded");
        SuperblockHealth::Degraded {
            primary: report.primary,
            backup: report.backup,
        }
    };

    let layout = Layout::new(&root);
    for dir in LAYOUT_DIRS {
        if !root.join(dir).is_dir() {
            return Err(DiskError::LayoutDamaged { path: root, dir });
        }
    }

    let lock_path = layout.lock_file();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| DiskError::io(&lock_path, e))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(DiskError::InUse(root)),
        Err(TryLockError::Error(e)) => return Err(DiskError::io(&lock_path, e)),
    }

    Ok(Disk {
        layout,
        superblock,
        health,
        _lock: lock,
    })
}
