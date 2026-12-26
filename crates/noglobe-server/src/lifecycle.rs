//! Carries out the lifecycle rules of buckets, on the leader, and deletes
//! objects that were stored for a limited time.
//!
//! Ages end at midnight UTC, so there is something to do once a day, and when
//! rules change. The scan only proposes: the commit looks at each version
//! again, so an object written in the meantime is safe, and so is a repeated
//! or interrupted pass.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use noglobe_core::bucket::{Expiration, LifecycleRule, Tags, days_after};
use noglobe_core::manifest::{ObjectVersion, VersionBody};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;
use noglobe_meta::read::VersionEntry;
use noglobe_meta::{Command, Expired, ExpiredKind, ObjectExpiry, Outcome};
use noglobe_s3::tagging;

use crate::state::AppState;

const DAY: i64 = 24 * 3600 * 1_000_000_000;
const PAGE: usize = 1000;
/// Versions deleted per commit.
const BATCH: usize = 250;
/// Between two looks at the objects that end by themselves.
const TICK: Duration = Duration::from_secs(10);
/// Rules are looked at every so many ticks.
const RULES: u32 = 6;
/// Between two pages, so that a large bucket does not take all the resources.
const PAUSE: Duration = Duration::from_millis(10);

type Rules = Vec<(BucketName, Vec<LifecycleRule>)>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub versions: u32,
    pub uploads: u32,
}

/// Until the server drains.
pub async fn run(state: Arc<AppState>, mut stop: tokio::sync::watch::Receiver<bool>) {
    let mut done: Option<(i64, Rules)> = None;
    for tick in 0u32.. {
        let work = async {
            end_objects(&state).await?;
            if tick.is_multiple_of(RULES) {
                check(&state, &mut done).await?;
            }
            anyhow::Ok(())
        };
        tokio::select! {
            r = work => if let Err(e) = r {
                tracing::warn!(error = %e, "lifecycle pass failed; will retry");
            },
            _ = stop.wait_for(|s| *s) => return,
        }
        tokio::select! {
            () = tokio::time::sleep(TICK) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

/// Delete the objects whose own time has come, on the leader. Returns how many.
///
/// In a bucket with versions this is what a rule would do in steps: the key
/// ends with a delete marker, the version is removed, and so is a marker with
/// nothing left behind it. Older versions stay. Each step is repeated until
/// the version is gone, so a pass may be interrupted anywhere.
pub async fn end_objects(state: &Arc<AppState>) -> anyhow::Result<u32> {
    if !state.meta.is_leader() {
        return Ok(0);
    }
    let now = state.clock.now();
    let (mut after, mut ended) = (None::<ObjectExpiry>, 0);
    loop {
        let a = after.take();
        let page = state
            .meta
            .read(move |v| {
                let page = v.expired_objects(now, a.as_ref(), BATCH)?;
                let mut due = Vec::new();
                for e in &page {
                    // Hidden already, but locked: nothing to do until the lock ends.
                    let current = v.current_seq(&e.bucket, &e.key)?;
                    let hidden = current.is_some_and(|(seq, _)| seq != e.seq);
                    let lock = v.lock_at(&e.bucket, &e.key, e.seq)?;
                    if !hidden || lock.permits_deletion(now, false) {
                        due.push(e.clone());
                    }
                }
                Ok((page.len() < BATCH, page.last().cloned(), due))
            })
            .await?;
        let (complete, last, page) = page;
        let mut buckets: BTreeMap<BucketName, Vec<ObjectExpiry>> = BTreeMap::new();
        for e in &page {
            buckets.entry(e.bucket.clone()).or_default().push(e.clone());
        }
        for (b, due) in buckets {
            let items = |kind| {
                let one = |e: &ObjectExpiry| Expired {
                    key: e.key.clone(),
                    seq: e.seq,
                    kind,
                };
                due.iter().map(one).collect::<Vec<_>>()
            };
            // Each kind skips what is not, or no longer, of that kind.
            let current = expire(state, &b, items(ExpiredKind::Current)).await?;
            let removed = expire(state, &b, items(ExpiredKind::Noncurrent)).await?;
            let keys: Vec<_> = due.iter().map(|e| e.key.clone()).collect();
            let bucket = b.clone();
            let markers = state
                .meta
                .read(move |v| {
                    let mut out = Vec::new();
                    for key in keys {
                        if let Some((seq, true)) = v.current_seq(&bucket, &key)? {
                            let kind = ExpiredKind::Marker;
                            out.push(Expired { key, seq, kind });
                        }
                    }
                    Ok(out)
                })
                .await?;
            expire(state, &b, markers).await?;
            let count = current.max(removed);
            ended += count;
            if count > 0 {
                tracing::info!(target: "audit", event = "object.expired", bucket = %b, count);
            }
        }
        if complete {
            return Ok(ended);
        }
        after = last;
        tokio::time::sleep(PAUSE).await;
    }
}

async fn check(state: &Arc<AppState>, done: &mut Option<(i64, Rules)>) -> anyhow::Result<()> {
    if !state.meta.is_leader() {
        *done = None;
        return Ok(());
    }
    let now = state.clock.now();
    let due = Some((now.0.div_euclid(DAY), rules(state).await?));
    if *done == due {
        return Ok(());
    }
    run_once(state).await?;
    *done = due;
    Ok(())
}

async fn rules(state: &AppState) -> anyhow::Result<Rules> {
    let all = state.meta.read(|v| {
        let mut out = Vec::new();
        for b in v.buckets()? {
            let rules = v.lifecycle(&b.name)?;
            if rules.iter().any(|r| r.enabled) {
                out.push((b.name, rules));
            }
        }
        Ok(out)
    });
    Ok(all.await?)
}

pub async fn run_once(state: &Arc<AppState>) -> anyhow::Result<Report> {
    let mut report = Report::default();
    for (bucket, rules) in rules(state).await? {
        let before = report;
        expire_versions(state, &bucket, &rules, &mut report).await?;
        abort_uploads(state, &bucket, &rules, &mut report).await?;
        if report != before {
            let versions = report.versions - before.versions;
            let uploads = report.uploads - before.uploads;
            tracing::info!(target: "audit", event = "lifecycle.expired", %bucket, versions, uploads);
        }
    }
    Ok(report)
}

/// Goes through the versions of a bucket in listing order.
struct Scan<'a> {
    rules: &'a [LifecycleRule],
    now: Timestamp,
    /// The version seen last and how many of its key were seen before it.
    last: Option<(ObjectKey, Timestamp, u32)>,
    /// A delete marker that goes if no version of its key follows.
    marker: Option<Expired>,
    due: Vec<Expired>,
}

impl Scan<'_> {
    fn see(&mut self, seq: u64, v: &ObjectVersion) {
        let (size, tags, is_marker) = match &v.body {
            VersionBody::Data(d) => (d.size(), tagging::of(d), false),
            VersionBody::DeleteMarker => (0, Tags::new(), true),
        };
        let rules = self.rules.iter();
        let mut rules = rules.filter(|r| r.applies_to(v.key.as_str(), size, &tags));
        let expired = |kind| Expired {
            key: v.key.clone(),
            seq,
            kind,
        };
        let newer = self.last.take().filter(|(k, ..)| *k == v.key);
        let Some((_, replaced_at, newer)) = newer else {
            // The current version of the next key.
            self.due.extend(self.marker.take());
            if is_marker {
                let goes = |r: &LifecycleRule| {
                    r.expiration == Some(Expiration::DeleteMarker)
                        || r.has_expired(v.created_at, self.now)
                };
                self.marker = rules.any(goes).then(|| expired(ExpiredKind::Marker));
            } else if rules.any(|r| r.has_expired(v.created_at, self.now)) {
                self.due.push(expired(ExpiredKind::Current));
            }
            self.last = Some((v.key.clone(), v.created_at, 1));
            return;
        };
        self.marker = None;
        // `newer` counts the current version too.
        let goes = |r: &LifecycleRule| {
            r.noncurrent
                .is_some_and(|n| newer > n.keep && days_after(replaced_at, n.days) <= self.now)
        };
        if rules.any(goes) {
            self.due.push(expired(ExpiredKind::Noncurrent));
        }
        self.last = Some((v.key.clone(), v.created_at, newer.saturating_add(1)));
    }
}

async fn expire_versions(
    state: &Arc<AppState>,
    bucket: &BucketName,
    rules: &[LifecycleRule],
    report: &mut Report,
) -> anyhow::Result<()> {
    if !rules
        .iter()
        .any(|r| r.enabled && (r.expiration.is_some() || r.noncurrent.is_some()))
    {
        return Ok(());
    }
    let mut scan = Scan {
        rules,
        now: state.clock.now(),
        last: None,
        marker: None,
        due: Vec::new(),
    };
    let mut after = None;
    loop {
        let (b, a) = (bucket.clone(), after.take());
        let page = state
            .meta
            .read(move |v| v.list_versions(&b, "", None, a.as_ref(), PAGE))
            .await?;
        after = page.entries.last().map(VersionEntry::position);
        for e in &page.entries {
            if let VersionEntry::Version { seq, version, .. } = e {
                scan.see(*seq, version);
            }
        }
        if !page.truncated {
            scan.due.extend(scan.marker.take());
        }
        let due = std::mem::take(&mut scan.due);
        for items in due.chunks(BATCH) {
            report.versions += expire(state, bucket, items.to_vec()).await?;
        }
        if !page.truncated {
            return Ok(());
        }
        tokio::time::sleep(PAUSE).await;
    }
}

async fn expire(state: &AppState, bucket: &BucketName, items: Vec<Expired>) -> anyhow::Result<u32> {
    // Locked versions stay; asking first keeps them out of the log.
    let b = bucket.clone();
    let now = state.clock.now();
    let items = state
        .meta
        .read(move |v| {
            let mut out = Vec::with_capacity(items.len());
            for i in items {
                let locked = i.kind == ExpiredKind::Noncurrent
                    && !v.lock_at(&b, &i.key, i.seq)?.permits_deletion(now, false);
                if !locked {
                    out.push(i);
                }
            }
            Ok(out)
        })
        .await?;
    if items.is_empty() {
        return Ok(0);
    }
    let cmd = Command::Expire {
        bucket: bucket.clone(),
        items,
        at: now,
    };
    match state.meta.write(cmd).await? {
        Ok(Outcome::Expired { count }) => Ok(count),
        // The bucket was deleted in the meantime.
        _ => Ok(0),
    }
}

async fn abort_uploads(
    state: &Arc<AppState>,
    bucket: &BucketName,
    rules: &[LifecycleRule],
    report: &mut Report,
) -> anyhow::Result<()> {
    let now = state.clock.now();
    for r in rules.iter().filter(|r| r.enabled) {
        let Some(days) = r.abort_uploads else {
            continue;
        };
        let mut after: Option<(String, noglobe_core::id::UploadId)> = None;
        loop {
            let (b, p, a) = (bucket.clone(), r.prefix.clone(), after.take());
            let page = state
                .meta
                .read(move |v| {
                    let a = a.as_ref().map(|(k, id)| (k.as_str(), Some(*id)));
                    v.uploads(&b, &p, a, PAGE)
                })
                .await?;
            for u in &page {
                if days_after(u.initiated_at, days) > now {
                    continue;
                }
                let cmd = Command::AbortUpload {
                    bucket: bucket.clone(),
                    key: u.key.clone(),
                    upload_id: u.upload_id,
                    at: now,
                };
                if state.meta.write(cmd).await?.is_ok() {
                    report.uploads += 1;
                }
            }
            if page.len() < PAGE {
                break;
            }
            after = page
                .last()
                .map(|u| (u.key.as_str().to_string(), u.upload_id));
        }
    }
    Ok(())
}
