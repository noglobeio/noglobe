//! Startup checks. Noglobe refuses to start rather than guess: an unformatted,
//! foreign, duplicated or damaged disk is a fatal configuration error.

use std::collections::HashMap;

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

/// Open disks as chunk stores and recover their staging areas. This is the
/// server start path; `open_disks` alone is used by `--check-config`, which
/// must not modify anything.
pub fn open_stores(config: &Config) -> anyhow::Result<Vec<ChunkStore>> {
    open_disks(config)?
        .into_iter()
        .map(|disk| {
            let root = disk.layout().root().to_path_buf();
            let store = ChunkStore::new(disk)
                .with_context(|| format!("initialising chunk store on {}", root.display()))?;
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
