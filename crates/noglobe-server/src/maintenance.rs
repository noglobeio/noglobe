//! Background upkeep of the object store: expire abandoned write intents and
//! delete chunk files nothing refers to any more (ADR-004).
//!
//! Files are deleted before their bookkeeping entry, so a crash in between
//! only repeats a harmless deletion.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use noglobe_core::id::{ChunkId, IntentId};
use noglobe_meta::{Command, Outcome};

use crate::state::AppState;

const PAGE: usize = 1000;
pub const INTERVAL: Duration = Duration::from_secs(60);

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub expired_intents: u32,
    pub deleted_chunks: usize,
    pub orphans_deleted: usize,
}

/// Before serving: no upload of an earlier process can still be running, so
/// every open intent is abandoned.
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
    let now = state.clock.now();
    loop {
        let cmd = Command::ExpireIntents { now, limit: 1000 };
        let Ok(Outcome::Expired { count }) = state.meta.write(cmd).await? else {
            break;
        };
        report.expired_intents += count;
        if count < 1000 {
            break;
        }
    }
    collect_garbage(state, &mut report).await?;
    collect_aborted(state, &mut report).await?;
    if report != Report::default() {
        tracing::info!(?report, "maintenance pass");
    }
    Ok(report)
}

async fn collect_garbage(state: &Arc<AppState>, report: &mut Report) -> anyhow::Result<()> {
    let now = state.clock.now();
    loop {
        let due = state.meta.read(move |v| v.gc_due(now, PAGE)).await?;
        let full = due.len() == PAGE;
        let s = state.clone();
        let done = tokio::task::spawn_blocking(move || {
            due.into_iter()
                .filter(|e| {
                    e.targets.iter().all(|t| {
                        // A disk that is not attached keeps its entry queued.
                        let store = s
                            .stores
                            .iter()
                            .find(|x| x.disk().superblock().disk_id == t.disk_id);
                        match store.map(|x| x.remove(e.chunk_id)) {
                            Some(Ok(_)) => true,
                            Some(Err(err)) => {
                                tracing::warn!(error = %err, "cannot delete chunk");
                                false
                            }
                            None => false,
                        }
                    })
                })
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

/// Delete chunks written by uploads that were never published. Their files
/// are found by the intent id in the chunk header.
async fn collect_aborted(state: &Arc<AppState>, report: &mut Report) -> anyhow::Result<()> {
    let aborted = state.meta.read(|v| v.aborted_intents(10_000)).await?;
    if aborted.is_empty() {
        return Ok(());
    }
    let ids: HashSet<IntentId> = aborted.iter().map(|a| a.intent_id).collect();
    let s = state.clone();
    let found = tokio::task::spawn_blocking(move || {
        let mut found: Vec<(usize, ChunkId)> = Vec::new();
        for (i, store) in s.stores.iter().enumerate() {
            for id in store.list()? {
                match store.open(id) {
                    Ok(r) if ids.contains(&r.header().intent_id) => found.push((i, id)),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "unreadable chunk during orphan scan"),
                }
            }
        }
        Ok::<_, noglobe_chunk::ChunkError>(found)
    })
    .await??;
    for (i, chunk) in found {
        let disk = state.stores[i].disk().superblock().disk_id;
        if state
            .meta
            .read(move |v| v.chunk_in_use(disk, chunk))
            .await?
        {
            tracing::error!(chunk_id = %chunk, "chunk of an aborted upload is in use; kept");
            continue;
        }
        let s = state.clone();
        tokio::task::spawn_blocking(move || s.stores[i].remove(chunk)).await??;
        report.orphans_deleted += 1;
    }
    let intents = aborted.into_iter().map(|a| a.intent_id).collect();
    state
        .meta
        .write(Command::FinishAborted { intents })
        .await?
        .ok();
    Ok(())
}

/// Run until the server drains.
pub async fn run(state: Arc<AppState>, mut stop: tokio::sync::watch::Receiver<bool>) {
    loop {
        if let Err(e) = run_once(&state).await {
            tracing::warn!(error = %e, "maintenance pass failed; will retry");
        }
        tokio::select! {
            () = tokio::time::sleep(INTERVAL) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}
