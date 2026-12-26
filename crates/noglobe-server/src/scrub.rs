//! Reads everything on the disks of this node again from time to time, so
//! that damage is found while other copies can still replace it. Every node
//! checks its own disks; what is missing is restored by the leader
//! ([`crate::maintenance`]).

use std::sync::Arc;
use std::time::Duration;

use noglobe_chunk::{ChunkError, ChunkStore};
use noglobe_core::id::{ChunkId, DiskId};
use noglobe_meta::apply::DiskRef;
use noglobe_meta::{Command, CommandError};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::cluster::verified;
use crate::s3::versions::require_same_version;
use crate::state::AppState;

const PREFIX: &str = "scrub/";
const PAGE: usize = 256;
const DAY: i64 = 24 * 3600 * 1_000_000_000;
/// How often the position is written down.
const SAVE: Duration = Duration::from_secs(60);
/// How often a node looks whether somebody asked for a check.
const LOOK: Duration = Duration::from_secs(5);
/// So many bad chunks in a row mean that the whole disk has a problem, for
/// example that it is not mounted. That is for a person to decide.
const TROUBLE: u32 = 16;
/// Objects named in the report.
const NAMED: usize = 20;

/// How far the check of one disk is. Times in nanoseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub started: i64,
    pub finished: Option<i64>,
    /// The last chunk that was checked.
    pub after: Option<String>,
    pub chunks: u64,
    pub bytes: u64,
    /// Bad copies that are replaced from good ones.
    pub replaced: u64,
    /// Bad copies without a good one.
    pub lost: u64,
    /// Objects those belong to, as far as there is room.
    pub lost_objects: Vec<String>,
    /// Why the check ended early.
    pub stopped: Option<String>,
}

enum Found {
    Good(u64),
    Bad(String),
    /// The disk did not answer properly; says nothing about the chunk.
    Unclear(String),
}

fn check(s: &ChunkStore, id: ChunkId) -> Found {
    let read = s.open(id).and_then(|mut r| {
        r.verify()?;
        Ok(r.len())
    });
    match read {
        Ok(len) => Found::Good(len),
        Err(e @ (ChunkError::NotFound(_) | ChunkError::Corrupt { .. })) => {
            Found::Bad(e.to_string())
        }
        // An unreadable sector.
        Err(ChunkError::Io { source, .. }) if source.raw_os_error() == Some(5) => {
            Found::Bad(source.to_string())
        }
        Err(e) => Found::Unclear(e.to_string()),
    }
}

fn name(disk: DiskId) -> String {
    format!("{PREFIX}{disk}")
}

async fn load(state: &AppState, disk: DiskId) -> anyhow::Result<Option<Progress>> {
    let v = state
        .meta
        .read(move |v| v.server_setting(&name(disk)))
        .await?;
    Ok(v.map(|v| serde_json::from_str(&v)).transpose()?)
}

async fn save(state: &AppState, disk: DiskId, p: &Progress) -> anyhow::Result<()> {
    let cmd = Command::SetServerSetting {
        name: name(disk),
        value: Some(serde_json::to_string(p)?),
    };
    state.meta.write(cmd).await??;
    Ok(())
}

/// The last or running check of every disk.
pub fn all(state: &AppState) -> anyhow::Result<Vec<(String, Progress)>> {
    let all = state.meta.read_local(|v| v.server_settings(PREFIX))?;
    let read = |(d, p): (String, String)| Ok((d, serde_json::from_str(&p)?));
    all.into_iter().map(read).collect()
}

/// Begin a new check of `disk` as soon as its node notices. `false` if one is
/// running.
pub async fn request(state: &AppState, disk: DiskId) -> anyhow::Result<bool> {
    match load(state, disk).await? {
        Some(p) if p.finished.is_none() => return Ok(false),
        None => return Ok(true),
        Some(_) => {}
    }
    save(state, disk, &Progress::default()).await?;
    Ok(true)
}

/// Check store `i`, from where an earlier process stopped.
pub async fn run_once(state: &Arc<AppState>, i: usize, p: &mut Progress) -> anyhow::Result<()> {
    let disk = state.stores[i].disk().superblock().disk_id;
    let speed = u64::from(state.config.storage.scrub_mib_per_second.max(1)) << 20;
    if p.started == 0 {
        p.started = state.clock.now().0;
        save(state, disk, p).await?;
    }
    let (mut after, mut saved, mut in_a_row) = (None, Instant::now(), 0);
    if let Some(a) = &p.after {
        after = Some(a.parse::<ChunkId>()?);
    }
    loop {
        let page = state
            .meta
            .read(move |v| v.chunks_on(disk, after, PAGE))
            .await?;
        let end = page.len() < PAGE;
        for (chunk, owner) in page {
            let begun = Instant::now();
            let s = state.clone();
            let found = tokio::task::spawn_blocking(move || check(&s.stores[i], chunk)).await?;
            let mut read = 0;
            match found {
                Found::Good(len) => (read, in_a_row) = (len, 0),
                Found::Bad(why) if is_expected(state, disk, chunk).await? => {
                    in_a_row += 1;
                    if in_a_row >= TROUBLE {
                        return give_up(state, disk, p, &why).await;
                    }
                    replace(state, i, chunk, &owner, &why, p).await?;
                }
                // Deleted or moved in the meantime.
                Found::Bad(_) => {}
                Found::Unclear(why) => {
                    in_a_row += 1;
                    tracing::warn!(%chunk, disk_id = %disk, error = %why, "cannot check a chunk");
                    if in_a_row >= TROUBLE {
                        return give_up(state, disk, p, &why).await;
                    }
                }
            }
            p.chunks += 1;
            p.bytes += read;
            p.after = Some(chunk.to_string());
            after = Some(chunk);
            if saved.elapsed() > SAVE {
                save(state, disk, p).await?;
                saved = Instant::now();
            }
            let least = Duration::from_micros(read.saturating_mul(1_000_000) / speed);
            tokio::time::sleep(least.saturating_sub(begun.elapsed())).await;
        }
        if end {
            break;
        }
    }
    p.finished = Some(state.clock.now().0);
    p.after = None;
    save(state, disk, p).await?;
    if p.chunks > 0 {
        tracing::info!(disk_id = %disk, chunks = p.chunks, bytes = p.bytes, replaced = p.replaced, lost = p.lost, "checked all data of a disk");
    }
    Ok(())
}

async fn is_expected(state: &AppState, disk: DiskId, chunk: ChunkId) -> anyhow::Result<bool> {
    let used = state.meta.read(move |v| v.chunk_in_use(disk, chunk)).await;
    Ok(used?)
}

async fn give_up(
    state: &AppState,
    disk: DiskId,
    p: &mut Progress,
    why: &str,
) -> anyhow::Result<()> {
    tracing::error!(disk_id = %disk, error = %why, "many chunks in a row cannot be read; the check ends here and nothing more is changed. Is the disk mounted and healthy?");
    p.stopped = Some(format!("{TROUBLE} chunks in a row cannot be read: {why}"));
    p.finished = Some(state.clock.now().0);
    p.after = None;
    save(state, disk, p).await
}

/// Forget the bad copy, which has a new one made from the others.
async fn replace(
    state: &Arc<AppState>,
    i: usize,
    chunk: ChunkId,
    owner: &DiskRef,
    why: &str,
    p: &mut Progress,
) -> anyhow::Result<()> {
    let disk = state.stores[i].disk().superblock().disk_id;
    let forget = Command::MoveReplicas {
        bucket: owner.bucket.clone(),
        key: owner.key.clone(),
        chunk_id: chunk,
        add: Vec::new(),
        drop: vec![disk],
    };
    match state.meta.write(forget).await? {
        Ok(_) => {
            tracing::warn!(%chunk, disk_id = %disk, error = %why, "a bad copy is replaced");
            p.replaced += 1;
            // Moves it to quarantine, unless there is a good one already.
            let s = state.clone();
            tokio::task::spawn_blocking(move || verified(&s.stores[i], chunk)).await?;
        }
        // Of an upload that is not finished: completing it fails or not, but
        // there is no version that could be repaired.
        Err(CommandError::ChunkNotCurrent) => {
            tracing::warn!(%chunk, disk_id = %disk, error = %why, "a bad part of an unfinished upload");
        }
        Err(e) => {
            tracing::error!(%chunk, disk_id = %disk, bucket = %owner.bucket, key = owner.key.as_str(), error = %why, reason = %e, "a chunk is damaged and there is no good copy");
            p.lost += 1;
            let object = format!("{}/{}", owner.bucket, owner.key.as_str());
            if p.lost_objects.len() < NAMED && !p.lost_objects.contains(&object) {
                p.lost_objects.push(object);
            }
        }
    }
    Ok(())
}

async fn one_disk(state: Arc<AppState>, i: usize) {
    let disk = state.stores[i].disk().superblock().disk_id;
    let every = i64::from(state.config.storage.scrub_days) * DAY;
    loop {
        let due = async {
            if !state.meta.is_leader() && state.meta.leader().is_none() {
                return Ok(());
            }
            // Older nodes do not know the command that keeps the position.
            if require_same_version(&state).is_err() {
                return Ok(());
            }
            let mut p = load(&state, disk).await?.unwrap_or_default();
            if p.finished.is_some() {
                if state.clock.now().0 < p.started.saturating_add(every) {
                    return Ok(());
                }
                p = Progress::default();
            }
            run_once(&state, i, &mut p).await
        };
        let r: anyhow::Result<()> = due.await;
        if let Err(e) = r {
            tracing::warn!(disk_id = %disk, error = %e, "checking the disk was interrupted; will continue");
        }
        let begun = Instant::now();
        while begun.elapsed() < SAVE {
            tokio::time::sleep(LOOK).await;
            if requested(&state, disk) {
                break;
            }
        }
    }
}

fn requested(state: &AppState, disk: DiskId) -> bool {
    let v = state.meta.read_local(|v| v.server_setting(&name(disk)));
    let p = v.ok().flatten();
    let p = p.and_then(|p| serde_json::from_str::<Progress>(&p).ok());
    p.is_some_and(|p| p.started == 0 && p.finished.is_none())
}

/// Run until the server drains.
pub async fn run(state: Arc<AppState>, mut stop: watch::Receiver<bool>) {
    if state.config.storage.scrub_days == 0 {
        return;
    }
    let all = (0..state.stores.len()).map(|i| one_disk(state.clone(), i));
    tokio::select! {
        _ = futures_util::future::join_all(all) => {}
        _ = stop.wait_for(|s| *s) => {}
    }
}
