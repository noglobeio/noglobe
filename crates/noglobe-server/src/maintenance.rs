//! Background upkeep of the object store: expire abandoned write intents,
//! delete chunk files nothing refers to any more (ADR-004), and restore
//! missing replicas (ADR-016). In a cluster only the leader does this.
//!
//! Files are deleted before their bookkeeping entry, so a crash in between
//! only repeats a harmless deletion.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use noglobe_chunk::erasure::Code;
use noglobe_core::id::ObjectId;
use noglobe_core::id::{ChunkId, DiskId, IntentId};
use noglobe_core::manifest::{ChunkLayout, ChunkRef, Shard, VersionBody};
use noglobe_core::time::Timestamp;
use noglobe_core::topology::FailureDomainLevel;
use noglobe_meta::apply::{DiskRef, GC_DELAY_NANOS, GcEntry, missing_replicas};
use noglobe_meta::{Command, CommandError, Outcome};
use tokio::runtime::Handle;

use crate::cluster::{chunks_by_intent, verified};
use crate::objects::{
    Candidate, Place, candidates, copy_chunk, locate, remove_replica, remove_replicas,
    restore_shard,
};
use crate::rebalance;
use crate::state::AppState;

const PAGE: usize = 1000;
/// Chunks repaired per pass; a pass runs again at once while there is more.
const REPAIRS: usize = 64;
pub const INTERVAL: Duration = Duration::from_secs(60);
/// Pause between passes in a cluster, where a returning node should be
/// brought up to date soon.
const CLUSTER_INTERVAL: Duration = Duration::from_secs(5);

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub expired_intents: u32,
    pub deleted_chunks: usize,
    pub orphans_deleted: usize,
    pub repaired: usize,
}

/// Before serving: no upload of an earlier process can still be running, so
/// every open intent is abandoned. Standalone only.
pub async fn recover(state: &AppState) -> anyhow::Result<()> {
    loop {
        let open = state.meta.read(|v| v.open_intents(PAGE)).await?;
        let n = open.len();
        for (intent_id, bucket, key) in open {
            let at = state.clock.now();
            state
                .meta
                .write(Command::AbortIntent {
                    intent_id,
                    bucket,
                    key,
                    at,
                })
                .await?
                .ok();
        }
        if n > 0 {
            tracing::info!(intents = n, "abandoned uploads of the previous run");
        }
        if n < PAGE {
            return Ok(());
        }
    }
}

pub async fn run_once(state: &Arc<AppState>) -> anyhow::Result<Report> {
    let mut report = Report::default();
    let lost = state.meta.read(|v| v.lost_disks()).await?;
    if let Ok(mut l) = state.lost_disks.write() {
        l.clone_from(&lost);
    }
    if !state.meta.is_leader() {
        return Ok(report);
    }
    let now = state.clock.now();
    // Asking first saves a commit per pass on an idle server.
    while !state.meta.read(|v| v.open_intents(1)).await?.is_empty() {
        let cmd = Command::ExpireIntents { now, limit: 1000 };
        let Ok(Outcome::Expired { count }) = state.meta.write(cmd).await? else {
            break;
        };
        report.expired_intents += count;
        if count < 1000 {
            break;
        }
    }
    collect_garbage(state, &lost, &mut report).await?;
    collect_aborted(state, &lost, &mut report).await?;
    for disk in lost {
        forget_disk(state, disk).await?;
    }
    repair(state, &mut report).await?;
    if report != Report::default() {
        tracing::info!(?report, "maintenance pass");
    }
    Ok(report)
}

async fn collect_garbage(
    state: &Arc<AppState>,
    lost: &[DiskId],
    report: &mut Report,
) -> anyhow::Result<()> {
    // Entries fall due after GC_DELAY; a shorter time looks that much ahead.
    let keep = i64::from(state.config.storage.keep_deleted_hours) * 3600 * 1_000_000_000;
    let early = GC_DELAY_NANOS.saturating_sub(keep).max(0);
    let now = Timestamp(state.clock.now().0.saturating_add(early));
    loop {
        let due = state.meta.read(move |v| v.gc_due(now, PAGE)).await?;
        let full = due.len() == PAGE;
        // A chunk that was moved away may have come back to the same disk.
        let all: Vec<_> = due
            .iter()
            .flat_map(|e| e.targets.iter().map(|t| (t.disk_id, e.chunk_id)))
            .collect();
        let kept = state
            .meta
            .read(move |v| {
                let mut kept = HashSet::new();
                for (disk, chunk) in all {
                    if v.chunk_in_use(disk, chunk)? {
                        kept.insert((disk, chunk));
                    }
                }
                Ok(kept)
            })
            .await?;
        let (s, lost, rt) = (state.clone(), lost.to_vec(), Handle::current());
        let done = tokio::task::spawn_blocking(move || {
            // An entry stays queued until every replica is gone; a disk that
            // is only unreachable is asked again later.
            let replicas = |e: &GcEntry| {
                let gone = |d: &DiskId| lost.contains(d) || kept.contains(&(*d, e.chunk_id));
                let targets = e.targets.iter().filter(|t| !gone(&t.disk_id));
                let id = e.chunk_id;
                targets.map(|t| (t.disk_id, id)).collect::<Vec<_>>()
            };
            let all: Vec<_> = due.iter().flat_map(replicas).collect();
            let left = remove_replicas(&s, &rt, &all);
            due.into_iter()
                .filter(|e| !replicas(e).iter().any(|r| left.contains(r)))
                .map(|e| (e.due, e.chunk_id))
                .collect::<Vec<_>>()
        })
        .await?;
        let deleted = done.len();
        report.deleted_chunks += deleted;
        if deleted > 0 {
            state
                .meta
                .write(Command::FinishGc { entries: done })
                .await?
                .ok();
        }
        // Stop when nothing progresses, or everything due is done.
        if !full || deleted == 0 {
            return Ok(());
        }
    }
}

/// Every disk of the deployment, or `None` while some node is unreachable.
fn all_disks(state: &AppState) -> Option<Vec<(DiskId, Place)>> {
    let mut all: Vec<_> = state
        .stores
        .iter()
        .enumerate()
        .map(|(i, s)| (s.disk().superblock().disk_id, Place::Here(i)))
        .collect();
    for p in state.cluster.iter().flat_map(|c| c.peers.values()) {
        let info = p.info().filter(|_| p.is_alive())?;
        all.extend(info.disks.iter().map(|d| (*d, Place::There(p.clone()))));
    }
    Some(all)
}

/// Delete chunks written by uploads that were never published. Their files
/// are found by the intent id in the chunk header.
async fn collect_aborted(
    state: &Arc<AppState>,
    lost: &[DiskId],
    report: &mut Report,
) -> anyhow::Result<()> {
    let aborted = state.meta.read(|v| v.aborted_intents(10_000)).await?;
    if aborted.is_empty() {
        return Ok(());
    }
    let Some(disks) = all_disks(state) else {
        return Ok(());
    };
    let intents: Vec<IntentId> = aborted.iter().map(|a| a.intent_id).collect();
    for (disk, place) in disks {
        if lost.contains(&disk) {
            continue;
        }
        let found = match place {
            Place::Here(i) => {
                let (s, ids) = (state.clone(), intents.clone());
                tokio::task::spawn_blocking(move || chunks_by_intent(&s.stores[i], &ids)).await??
            }
            Place::There(p) => p.chunks_by_intent(disk, &intents).await?,
        };
        for chunk in found {
            if state
                .meta
                .read(move |v| v.chunk_in_use(disk, chunk))
                .await?
            {
                tracing::error!(chunk_id = %chunk, "chunk of an aborted upload is in use; kept");
                continue;
            }
            let (s, rt) = (state.clone(), Handle::current());
            let gone =
                tokio::task::spawn_blocking(move || remove_replica(&s, &rt, disk, chunk)).await?;
            anyhow::ensure!(gone, "orphan {chunk} could not be deleted");
            report.orphans_deleted += 1;
        }
    }
    state
        .meta
        .write(Command::FinishAborted { intents })
        .await?
        .ok();
    Ok(())
}

/// Drop every replica on a lost disk from the metadata, which queues the
/// affected chunks for repair.
async fn forget_disk(state: &Arc<AppState>, disk: DiskId) -> anyhow::Result<()> {
    let mut after = None;
    loop {
        let page = state
            .meta
            .read(move |v| v.chunks_on(disk, after, PAGE))
            .await?;
        let Some((last, _)) = page.last() else {
            return Ok(());
        };
        after = Some(*last);
        for (chunk_id, owner) in page {
            let r = state
                .meta
                .write(Command::MoveReplicas {
                    bucket: owner.bucket.clone(),
                    key: owner.key.clone(),
                    chunk_id,
                    add: Vec::new(),
                    drop: vec![disk],
                })
                .await?;
            match r {
                // Parts of an unfinished upload are handled once it is
                // completed; aborting removes them.
                Ok(_) | Err(CommandError::ChunkNotCurrent) => {}
                Err(e) => {
                    tracing::error!(%chunk_id, bucket = %owner.bucket, error = %e, "the lost disk held the only copy");
                }
            }
        }
    }
}

async fn repair(state: &Arc<AppState>, report: &mut Report) -> anyhow::Result<()> {
    let queue = state.meta.read(|v| v.repair_queue(REPAIRS)).await?;
    for (chunk_id, owner) in queue {
        match repair_chunk(state, chunk_id, &owner).await {
            Ok(true) => report.repaired += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(%chunk_id, error = %e, "repair failed; will retry"),
        }
    }
    Ok(())
}

/// Add the missing replicas of one chunk, as far as disks are available.
async fn repair_chunk(
    state: &Arc<AppState>,
    chunk_id: ChunkId,
    owner: &DiskRef,
) -> anyhow::Result<bool> {
    let (b, k) = (owner.bucket.clone(), owner.key.clone());
    let Some(version) = state
        .meta
        .read(move |v| v.version_with_chunk(&b, &k, chunk_id))
        .await?
    else {
        return Ok(false);
    };
    let VersionBody::Data(d) = version.body else {
        return Ok(false);
    };
    let policy = d.manifest.policy;
    let object = d.manifest.object_id;
    let chunk = d.manifest.parts.into_iter().flat_map(|p| p.chunks);
    let Some(chunk) = chunk.into_iter().find(|c| c.chunk_id == chunk_id) else {
        return Ok(false);
    };
    let missing = missing_replicas(&chunk, policy);
    let targets = vacant(state, &chunk, policy.spread);
    if let Some(code) = Code::of(policy)? {
        let targets = targets.into_iter().take(missing).collect();
        return repair_shards(state, (&chunk, code), object, owner, targets).await;
    }
    let mut add = Vec::new();
    for to in targets.into_iter().take(missing) {
        let (s, rt, c, t) = (state.clone(), Handle::current(), chunk.clone(), to.clone());
        let r = tokio::task::spawn_blocking(move || place(&s, &rt, &c, object, &t)).await?;
        match r {
            Ok(()) => add.push(state.target(to.disk)),
            Err(e) => {
                tracing::warn!(%chunk_id, disk_id = %to.disk, error = %e, "cannot restore a replica")
            }
        }
    }
    if add.is_empty() {
        return Ok(false);
    }
    let r = state
        .meta
        .write(Command::MoveReplicas {
            bucket: owner.bucket.clone(),
            key: owner.key.clone(),
            chunk_id,
            add: add.clone(),
            drop: Vec::new(),
        })
        .await?;
    if r.is_err() {
        // Deleted or replaced in the meantime: nobody needs the copies.
        let (s, rt) = (state.clone(), Handle::current());
        tokio::task::spawn_blocking(move || {
            for t in add {
                remove_replica(&s, &rt, t.disk_id, chunk_id);
            }
        })
        .await?;
        return Ok(false);
    }
    Ok(true)
}

/// Compute missing shards again and store them on `targets`.
async fn repair_shards(
    state: &Arc<AppState>,
    (chunk, code): (&ChunkRef, Code),
    object: ObjectId,
    owner: &DiskRef,
    targets: Vec<Candidate>,
) -> anyhow::Result<bool> {
    let ChunkLayout::ErasureCoded { shards, .. } = &chunk.layout else {
        return Ok(false);
    };
    let lost = (0..code.width()).filter(|i| shards.get(*i).is_some_and(Option::is_none));
    let (id, mut repaired) = (chunk.chunk_id, false);
    for (index, to) in lost.zip(targets) {
        let (s, rt, c, t) = (state.clone(), Handle::current(), chunk.clone(), to.clone());
        let job = move || {
            // A shard whose confirmation got lost may be there. Nothing refers
            // to it, and it may be another one than this.
            if !remove_replica(&s, &rt, t.disk, id) {
                return Err("an unfinished shard is in the way".into());
            }
            restore_shard(&s, &rt, (&c, code), index, object, &t)
        };
        let digest = match tokio::task::spawn_blocking(job).await? {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(chunk_id = %id, disk_id = %to.disk, error = %e, "cannot restore a shard");
                continue;
            }
        };
        let place = Command::PlaceShard {
            bucket: owner.bucket.clone(),
            key: owner.key.clone(),
            chunk_id: id,
            index: u8::try_from(index)?,
            shard: Shard {
                target: state.target(to.disk),
                digest,
            },
        };
        if state.meta.write(place).await?.is_err() {
            // Deleted or replaced in the meantime: nobody needs the shard.
            let (s, rt) = (state.clone(), Handle::current());
            tokio::task::spawn_blocking(move || remove_replica(&s, &rt, to.disk, id)).await?;
            return Ok(false);
        }
        repaired = true;
    }
    Ok(repaired)
}

/// Candidates that hold no replica yet and keep the policy's spread.
fn vacant(state: &AppState, chunk: &ChunkRef, spread: FailureDomainLevel) -> Vec<Candidate> {
    let replicas: Vec<_> = match &chunk.layout {
        ChunkLayout::Replicated { replicas } => replicas.clone(),
        ChunkLayout::ErasureCoded { shards, .. } => {
            shards.iter().flatten().map(|s| s.target).collect()
        }
        ChunkLayout::Inline { .. } => return Vec::new(),
    };
    let mut free = candidates(state, chunk.chunk_id, FailureDomainLevel::Disk);
    let taken: Vec<_> = free
        .iter()
        .filter(|c| replicas.iter().any(|r| r.disk_id == c.disk))
        .map(|c| c.node)
        .collect();
    free.retain(|c| !replicas.iter().any(|r| r.disk_id == c.disk));
    if spread == FailureDomainLevel::Disk {
        // Nodes without a replica first.
        free.sort_by_key(|c| taken.contains(&c.node));
        return free;
    }
    let mut nodes = taken;
    free.retain(|c| {
        let new = !nodes.contains(&c.node);
        nodes.push(c.node);
        new
    });
    free
}

/// Make sure `to` holds an intact copy: one may already be there from a
/// write whose confirmation got lost.
fn place(
    state: &Arc<AppState>,
    rt: &Handle,
    chunk: &ChunkRef,
    object: ObjectId,
    to: &Candidate,
) -> Result<(), String> {
    let existing = match locate(state, to.disk).ok_or("the disk is gone")? {
        Place::Here(i) => verified(&state.stores[i], chunk.chunk_id),
        Place::There(p) => rt
            .block_on(p.verify_chunk(to.disk, chunk.chunk_id))
            .map_err(|e| e.to_string())?,
    };
    match existing {
        Some((len, digest)) if len == chunk.len && digest == chunk.digest => Ok(()),
        Some(_) => Err("a different chunk with the same id is in the way".into()),
        None => copy_chunk(state, rt, chunk, object, to),
    }
}

/// Run until the server drains.
pub async fn run(state: Arc<AppState>, mut stop: tokio::sync::watch::Receiver<bool>) {
    loop {
        // Every step can be repeated, so stopping in the middle is safe.
        let pass = tokio::select! {
            r = async {
                let r = run_once(&state).await?;
                let more = state.meta.is_leader() && rebalance::step(&state).await?;
                anyhow::Ok((r, more))
            } => r,
            _ = stop.wait_for(|s| *s) => return,
        };
        noglobe_disk::pool::trim();
        let pause = match pass {
            Ok((r, more)) if more || r.repaired == REPAIRS => Duration::ZERO,
            Ok(_) if state.cluster.is_some() => CLUSTER_INTERVAL,
            Ok(_) => INTERVAL,
            Err(e) => {
                tracing::warn!(error = %e, "maintenance pass failed; will retry");
                INTERVAL.min(CLUSTER_INTERVAL)
            }
        };
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = state.upkeep.notified() => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}
