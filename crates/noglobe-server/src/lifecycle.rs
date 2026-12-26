//! Carries out the lifecycle rules of buckets, on the leader.
//!
//! Ages end at midnight UTC, so there is something to do once a day, and when
//! rules change. The scan only proposes: the commit looks at each version
//! again, so an object written in the meantime is safe, and so is a repeated
//! or interrupted pass.

use std::sync::Arc;
use std::time::Duration;

use noglobe_core::bucket::{Expiration, LifecycleRule, Tags, days_after};
use noglobe_core::manifest::{ObjectVersion, VersionBody};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;
use noglobe_meta::read::VersionEntry;
use noglobe_meta::{Command, Expired, ExpiredKind, Outcome};
use noglobe_s3::tagging;

use crate::state::AppState;

const DAY: i64 = 24 * 3600 * 1_000_000_000;
const PAGE: usize = 1000;
/// Versions deleted per commit.
const BATCH: usize = 250;
const CHECK: Duration = Duration::from_secs(60);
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
    loop {
        tokio::select! {
            r = check(&state, &mut done) => if let Err(e) = r {
                tracing::warn!(error = %e, "lifecycle pass failed; will retry");
            },
            _ = stop.wait_for(|s| *s) => return,
        }
        tokio::select! {
            () = tokio::time::sleep(CHECK) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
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
