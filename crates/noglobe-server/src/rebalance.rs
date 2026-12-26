//! Moves existing data to where new data would be stored, which spreads it
//! over disks and nodes that were added. An administrator starts it; the
//! leader does the work, a little in each maintenance pass, and a new leader
//! goes on where the last one stopped.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use noglobe_chunk::erasure::Code;
use noglobe_core::id::{ChunkId, DiskId};
use noglobe_core::manifest::{ChunkLayout, ChunkRef, VersionBody, shard_len};
use noglobe_core::topology::FailureDomainLevel;
use noglobe_meta::Command;
use noglobe_meta::apply::DiskRef;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::time::Instant;

use crate::objects::{Candidate, candidates, copy_chunk, remove_replica};
use crate::state::AppState;

const NAME: &str = "rebalance";
const PAGE: usize = 128;
/// Chunks copied at the same time.
const PARALLEL: usize = 2;
/// Other upkeep gets its turn after this time.
const TURN: Duration = Duration::from_secs(5);
/// A chunk may have to wait until another one of its copies has moved.
const ROUNDS: u32 = 4;

/// Times in nanoseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub running: bool,
    pub started: i64,
    pub finished: Option<i64>,
    /// Disk that is worked on, and the last chunk of it.
    pub disk: Option<String>,
    pub after: Option<String>,
    pub round: u32,
    /// In this round.
    pub moved_now: u64,
    pub checked: u64,
    pub moved: u64,
    pub bytes: u64,
    pub failed: u64,
    /// Why it does not go on at the moment.
    pub waiting: Option<String>,
}

pub async fn load(state: &AppState) -> anyhow::Result<Progress> {
    let v = state.meta.read(|v| v.server_setting(NAME)).await?;
    let v = v.map(|v| serde_json::from_str(&v)).transpose()?;
    Ok(v.unwrap_or_default())
}

async fn save(state: &AppState, p: &Progress) -> anyhow::Result<()> {
    let cmd = Command::SetServerSetting {
        name: NAME.into(),
        value: Some(serde_json::to_string(p)?),
    };
    state.meta.write(cmd).await??;
    Ok(())
}

/// `false` if there is nothing to change.
pub async fn switch(state: &AppState, on: bool) -> anyhow::Result<bool> {
    let mut p = load(state).await?;
    if p.running == on {
        return Ok(false);
    }
    let now = state.clock.now().0;
    if on {
        p = Progress {
            running: true,
            started: now,
            ..Progress::default()
        };
    } else {
        p.running = false;
        p.waiting = None;
        p.finished = Some(now);
    }
    save(state, &p).await?;
    Ok(true)
}

/// Why nothing may be moved now: where data belongs is only certain while
/// every node answers.
fn obstacle(state: &AppState) -> Option<String> {
    let mut peers = state.cluster.iter().flat_map(|c| c.peers.values());
    let silent = peers.find(|p| !p.is_alive() || !p.answers() || p.info().is_none());
    silent.map(|p| format!("node {} does not answer", p.id))
}

fn disks(state: &AppState) -> BTreeSet<DiskId> {
    let mine = state.stores.iter().map(|s| s.disk().superblock().disk_id);
    let peers = state.cluster.iter().flat_map(|c| c.peers.values());
    let theirs = peers.filter_map(|p| p.info()).flat_map(|i| i.disks);
    mine.chain(theirs).collect()
}

/// Work for a few seconds. `true` if there is more to do at once.
pub async fn step(state: &Arc<AppState>) -> anyhow::Result<bool> {
    let mut p = load(state).await?;
    if !p.running {
        return Ok(false);
    }
    let waiting = obstacle(state);
    if waiting.is_some() || p.waiting.is_some() {
        let changed = p.waiting != waiting;
        p.waiting = waiting;
        if changed {
            save(state, &p).await?;
        }
        if p.waiting.is_some() {
            return Ok(false);
        }
    }
    let begun = Instant::now();
    while begun.elapsed() < TURN {
        let at = p.disk.as_deref().map(str::parse::<DiskId>).transpose()?;
        let Some(disk) = at.or_else(|| disks(state).first().copied()) else {
            break;
        };
        let after = p.after.as_deref().map(str::parse::<ChunkId>).transpose()?;
        let page = state
            .meta
            .read(move |v| v.chunks_on(disk, after, PAGE))
            .await?;
        let full = page.len() == PAGE;
        p.disk = Some(disk.to_string());
        if let Some((last, _)) = page.last() {
            p.after = Some(last.to_string());
        }
        p.checked += page.len() as u64;
        let one = |(id, owner)| one(state.clone(), disk, id, owner).boxed();
        let work: Vec<_> = page.into_iter().map(one).collect();
        let mut work = futures_util::stream::iter(work).buffer_unordered(PARALLEL);
        while let Some(r) = work.next().await {
            match r {
                Ok(Some(bytes)) => {
                    p.moved += 1;
                    p.moved_now += 1;
                    p.bytes += bytes;
                }
                Ok(None) => {}
                Err(e) => {
                    p.failed += 1;
                    tracing::warn!(error = %e, "cannot move a chunk; it stays where it is");
                }
            }
        }
        if full {
            continue;
        }
        p.after = None;
        let next = disks(state).into_iter().find(|d| *d > disk);
        p.disk = next.map(|d| d.to_string());
        if next.is_none() {
            p.round += 1;
            if p.moved_now == 0 || p.round >= ROUNDS {
                p.running = false;
                p.finished = Some(state.clock.now().0);
                tracing::info!(
                    moved = p.moved,
                    bytes = p.bytes,
                    failed = p.failed,
                    "data is spread evenly"
                );
                break;
            }
            p.moved_now = 0;
        }
    }
    // Somebody may have stopped it meanwhile.
    let now = load(state).await?;
    if !now.running {
        p.running = false;
        p.finished = now.finished;
    }
    save(state, &p).await?;
    Ok(p.running)
}

/// Move the copy of a chunk on `disk`, if it belongs somewhere else. Returns
/// how many bytes were moved.
async fn one(
    state: Arc<AppState>,
    disk: DiskId,
    id: ChunkId,
    owner: DiskRef,
) -> anyhow::Result<Option<u64>> {
    let (b, k) = (owner.bucket.clone(), owner.key.clone());
    let version = state
        .meta
        .read(move |v| v.version_with_chunk(&b, &k, id))
        .await?;
    // Parts of an unfinished upload have no version yet.
    let Some(VersionBody::Data(d)) = version.map(|v| v.body) else {
        return Ok(None);
    };
    let (policy, object) = (d.manifest.policy, d.manifest.object_id);
    let mut chunks = d.manifest.parts.into_iter().flat_map(|p| p.chunks);
    let Some(chunk) = chunks.find(|c| c.chunk_id == id) else {
        return Ok(None);
    };
    // What to copy, and all disks that hold something of the chunk.
    let (copy, held, width) = match &chunk.layout {
        ChunkLayout::Replicated { replicas } => {
            let held: Vec<_> = replicas.iter().map(|r| r.disk_id).collect();
            let width = held.len();
            (chunk.clone(), held, width)
        }
        ChunkLayout::ErasureCoded { shards, .. } => {
            let mine = shards.iter().flatten().find(|s| s.target.disk_id == disk);
            let (Some(mine), Some(code)) = (mine, Code::of(policy)?) else {
                return Ok(None);
            };
            let one = ChunkRef {
                chunk_id: id,
                offset: 0,
                len: shard_len(chunk.len, code.data),
                digest: mine.digest.clone(),
                layout: ChunkLayout::Replicated {
                    replicas: vec![mine.target],
                },
            };
            let held = shards.iter().flatten().map(|s| s.target.disk_id);
            (one, held.collect(), shards.len())
        }
        ChunkLayout::Inline { .. } => return Ok(None),
    };
    let Some(to) = better(&state, id, policy.spread, disk, &held, width) else {
        return Ok(None);
    };
    let (s, rt, target) = (state.clone(), Handle::current(), to.disk);
    let used = state.meta.read(move |v| v.chunk_in_use(target, id)).await?;
    anyhow::ensure!(!used, "the chunk moved meanwhile");
    let len = copy.len;
    let copied = tokio::task::spawn_blocking(move || {
        // Left by an attempt that did not finish; nothing refers to it.
        if !remove_replica(&s, &rt, to.disk, id) {
            return Err("an unfinished copy is in the way".to_string());
        }
        copy_chunk(&s, &rt, &copy, object, &to)
    });
    copied
        .await?
        .map_err(|e| anyhow::anyhow!("chunk {id}: {e}"))?;
    let cmd = Command::MoveChunk {
        bucket: owner.bucket,
        key: owner.key,
        chunk_id: id,
        from: disk,
        to: state.target(target),
        at: state.clock.now(),
    };
    // Without an answer the copy stays: it may be the one that counts now.
    if state.meta.write(cmd).await?.is_err() {
        // Deleted, replaced or repaired meanwhile.
        let (s, rt) = (state.clone(), Handle::current());
        tokio::task::spawn_blocking(move || remove_replica(&s, &rt, target, id)).await?;
        return Ok(None);
    }
    Ok(Some(len))
}

/// The best disk for the copy on `disk`, unless that is one of the best.
fn better(
    state: &AppState,
    id: ChunkId,
    spread: FailureDomainLevel,
    disk: DiskId,
    held: &[DiskId],
    width: usize,
) -> Option<Candidate> {
    let mut best = candidates(state, id, spread);
    best.truncate(width);
    if best.iter().any(|c| c.disk == disk) {
        return None;
    }
    let all = candidates(state, id, FailureDomainLevel::Disk);
    let others: Vec<_> = held.iter().filter(|d| **d != disk).collect();
    let taken = |c: &Candidate| {
        let same_node = |o: &&Candidate| o.node == c.node && others.contains(&&o.disk);
        others.contains(&&c.disk)
            || (spread != FailureDomainLevel::Disk && all.iter().any(|o| same_node(&o)))
    };
    best.into_iter().find(|c| !taken(c))
}
