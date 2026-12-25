//! Startup checks. Noglobe refuses to start rather than guess: an unformatted,
//! foreign, duplicated or damaged disk is a fatal configuration error.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, bail};
use noglobe_chunk::ChunkStore;
use noglobe_disk::{Disk, SuperblockHealth};

use crate::config::Config;

pub fn open_disks(config: &Config) -> anyhow::Result<Vec<Disk>> {
    let mut disks = Vec::with_capacity(config.disks.len());
    for d in &config.disks {
        let disk = noglobe_disk::open(&d.path)
            .with_context(|| format!("opening disk {}", d.path.display()))?;
        if let SuperblockHealth::Degraded { .. } = disk.health() {
            tracing::warn!(path = %d.path.display(), "disk superblock redundancy degraded");
        }
        tracing::info!(
            path = %disk.layout().root().display(),
            disk_id = %disk.superblock().disk_id,
            "disk opened"
        );
        disks.push(disk);
    }

    let mut ids = HashMap::new();
    for disk in &disks {
        let sb = disk.superblock();
        if let Some(prev) = ids.insert(sb.disk_id, disk.layout().root()) {
            bail!(
                "disk id {} appears at both {} and {} (cloned disk or duplicate mount); refusing to start",
                sb.disk_id,
                prev.display(),
                disk.layout().root().display()
            );
        }
    }
    let cluster = disks[0].superblock().cluster_id;
    if let Some(foreign) = disks.iter().find(|d| d.superblock().cluster_id != cluster) {
        bail!(
            "disk {} belongs to cluster {}, but {} belongs to {}; refusing to mix deployments",
            foreign.layout().root().display(),
            foreign.superblock().cluster_id,
            disks[0].layout().root().display(),
            cluster
        );
    }
    Ok(disks)
}

/// Nobody but the account that runs the server may read what it stores. Called
/// before anything is created; applies to this process.
pub fn keep_files_private() {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
}

/// Close directories that an earlier version left readable for everyone.
fn close_directories(root: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for dir in ["chunks", "meta", "quarantine", "staging"] {
        let dir = root.join(dir);
        let Ok(m) = std::fs::metadata(&dir) else {
            continue;
        };
        if m.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            tracing::info!(directory = %dir.display(), "removed access for other accounts");
        }
    }
    Ok(())
}

/// Every connection needs an open file. Take as many as this process may have.
fn raise_file_limit() -> Option<u64> {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let now = getrlimit(Resource::Nofile);
    let most = now.maximum.unwrap_or(1 << 20).min(1 << 20);
    if now.current.is_some_and(|c| c < most) {
        let wanted = Rlimit {
            current: Some(most),
            maximum: now.maximum,
        };
        if let Err(e) = setrlimit(Resource::Nofile, wanted) {
            tracing::warn!(error = %e, "cannot raise the limit of open files");
        }
    }
    getrlimit(Resource::Nofile).current
}

/// Open disks as chunk stores and recover their staging areas. This is the
/// server start path; `open_disks` alone is used by `--check-config`, which
/// must not modify anything.
pub fn open_stores(config: &Config) -> anyhow::Result<Vec<ChunkStore>> {
    // An eighth of the allowed open files at most; the rest is for connections.
    let files = raise_file_limit().unwrap_or(256);
    let disks = config.disks.len().max(1) as u64;
    let open_chunks = usize::try_from((files / 8 / disks).min(1024)).unwrap_or(0);
    open_disks(config)?
        .into_iter()
        .map(|disk| {
            let root = disk.layout().root().to_path_buf();
            close_directories(&root)
                .with_context(|| format!("restricting access to {}", root.display()))?;
            let store = ChunkStore::new(disk)
                .with_context(|| format!("initialising chunk store on {}", root.display()))?
                .keep_open(open_chunks)
                .with_packs()
                .with_context(|| format!("opening packs on {}", root.display()))?;
            let report = store
                .recover_staging()
                .with_context(|| format!("recovering staging on {}", root.display()))?;
            if !report.unknown.is_empty() {
                tracing::warn!(disk = %root.display(), unknown = ?report.unknown, "unknown files in staging/");
            }
            Ok(store)
        })
        .collect()
}
