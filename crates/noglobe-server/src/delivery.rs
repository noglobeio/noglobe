//! Delivers queued events: notifications to web hooks, and replicas of
//! objects to other S3 servers. Runs on the leader; see
//! [`noglobe_meta::events`] for the queues.
//!
//! Events of one key are delivered in order, those of different keys at the
//! same time. What fails is tried again, for up to [`GIVE_UP`].

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use futures_util::stream;
use futures_util::{FutureExt, StreamExt};
use noglobe_core::bucket::TAGGING;
use noglobe_core::checksum::Checksum;
use noglobe_core::manifest::{
    EXPIRES_AT, ObjectData, ObjectVersion, SEALED_KEY, VersionBody, VersioningState, plain_len,
};
use noglobe_core::name::BucketName;
use noglobe_core::time::Timestamp;
use noglobe_meta::events::{Event, EventId, EventKind, QueueId, REPLICA, Route};
use noglobe_meta::read::{VersionEntry, VersionPosition};
use noglobe_meta::{Command, Setting};
use noglobe_s3::checksum;
use noglobe_s3::forwarding::{NotificationRule, ReplicationRule};
use noglobe_s3::xml::timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::objects::ObjectReader;
use crate::s3::tags::setting;
use crate::s3::versions::version_name;
use crate::state::AppState;
use crate::targets::{self, Headers, Kind, Remote, RemoteError, Target};

const CHECK: Duration = Duration::from_millis(500);
/// Events looked at together.
const WINDOW: usize = 512;
/// Objects sent to one target at the same time, and parts of an object.
const PARALLEL: usize = 32;
const PARALLEL_PARTS: usize = 4;
/// Events in one notification.
const RECORDS: usize = 50;
const RETRY: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(60);
pub const GIVE_UP: i64 = 7 * 24 * 3600 * 1_000_000_000;
/// Existing objects wait here rather than in a queue that is this long.
const SYNC_WAIT: u64 = 10_000;
const SYNC_PAGE: usize = 1000;

const STATUS: &str = "delivery/";
const SYNC: &str = "sync/";

fn hex(q: &QueueId) -> String {
    data_encoding::HEXLOWER.encode(q)
}

/// The queue of a rule. Another target or bucket makes it another queue.
fn queue_of(b: &BucketName, setting: Setting, parts: &[&str]) -> QueueId {
    let mut h = blake3::Hasher::new();
    for p in [b.as_str(), setting.name()].iter().chain(parts) {
        h.update(&(p.len() as u64).to_be_bytes());
        h.update(p.as_bytes());
    }
    let mut id = [0; 16];
    id.copy_from_slice(&h.finalize().as_bytes()[..16]);
    id
}

pub fn notify_queue(b: &BucketName, r: &NotificationRule) -> QueueId {
    queue_of(b, Setting::Notifications, &[&r.id, &r.target])
}

pub fn replicate_queue(b: &BucketName, r: &ReplicationRule) -> QueueId {
    queue_of(b, Setting::Replication, &[&r.id, &r.target, &r.bucket])
}

const EVENTS: &[(&str, EventKind)] = &[
    ("s3:ObjectCreated:Put", EventKind::Put),
    ("s3:ObjectCreated:Copy", EventKind::Copy),
    (
        "s3:ObjectCreated:CompleteMultipartUpload",
        EventKind::Multipart,
    ),
    ("s3:ObjectRemoved:Delete", EventKind::Deleted),
    (
        "s3:ObjectRemoved:DeleteMarkerCreated",
        EventKind::MarkerCreated,
    ),
    ("s3:LifecycleExpiration:Delete", EventKind::Expired),
    (
        "s3:LifecycleExpiration:DeleteMarkerCreated",
        EventKind::ExpiredMarker,
    ),
    ("s3:ObjectTagging:Put", EventKind::TagsSet),
    ("s3:ObjectTagging:Delete", EventKind::TagsRemoved),
];

/// Bits of the events a pattern such as `s3:ObjectCreated:*` stands for.
fn kinds(pattern: &str) -> Option<u32> {
    let fits = |name: &str| match pattern.strip_suffix('*') {
        Some(p) => p.ends_with(':') && name.starts_with(p),
        None => name == pattern,
    };
    let bits = EVENTS.iter().filter(|(n, _)| fits(n));
    Some(bits.fold(0, |all, (_, k)| all | k.bit())).filter(|b| *b != 0)
}

pub fn notify_routes(b: &BucketName, rules: &[NotificationRule]) -> Result<Vec<Route>, String> {
    let mut out = Vec::new();
    for r in rules {
        let mut bits = 0;
        for e in &r.events {
            bits |= kinds(e).ok_or_else(|| format!("{e:?} is not an event"))?;
        }
        out.push(Route {
            setting: Setting::Notifications,
            queue: notify_queue(b, r),
            kinds: bits,
            prefix: r.prefix.clone(),
            suffix: r.suffix.clone(),
        });
    }
    Ok(out)
}

pub fn replicate_routes(b: &BucketName, rules: &[ReplicationRule]) -> Vec<Route> {
    use EventKind::{
        Copy, Deleted, Expired, ExpiredMarker, MarkerCreated, Multipart, Put, TagsRemoved, TagsSet,
    };
    let made = [Put, Copy, Multipart, TagsSet, TagsRemoved];
    let gone = [Deleted, MarkerCreated, Expired, ExpiredMarker];
    let bits = |k: &[EventKind]| k.iter().fold(0, |all, k| all | k.bit());
    let route = |r: &ReplicationRule| Route {
        setting: Setting::Replication,
        queue: replicate_queue(b, r),
        kinds: bits(&made) | if r.deletes { bits(&gone) } else { 0 },
        prefix: r.prefix.clone(),
        suffix: String::new(),
    };
    rules.iter().filter(|r| r.enabled).map(route).collect()
}

// ---------------------------------------------------------------- the task

/// Until the server drains.
pub async fn run(state: Arc<AppState>, mut stop: tokio::sync::watch::Receiver<bool>) {
    let busy: Arc<Mutex<HashSet<QueueId>>> = Arc::default();
    loop {
        if state.meta.is_leader()
            && let Err(e) = begin(&state, &busy, &stop).await
        {
            tracing::warn!(error = %e, "cannot look for events to deliver");
        }
        tokio::select! {
            () = tokio::time::sleep(CHECK) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

/// Start work on queues with events that nobody works on.
async fn begin(
    state: &Arc<AppState>,
    busy: &Arc<Mutex<HashSet<QueueId>>>,
    stop: &tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let (queues, syncs) = state
        .meta
        .read(|v| Ok((v.queues()?, v.server_settings(SYNC)?)))
        .await?;
    for (id, json) in syncs {
        sync_page(state, &id, &json).await?;
    }
    for (q, _) in queues {
        let free = busy.lock().is_ok_and(|mut b| b.insert(q));
        if !free {
            continue;
        }
        let (state, busy, mut stop) = (state.clone(), busy.clone(), stop.clone());
        tokio::spawn(async move {
            tokio::select! {
                () = drain(&state, q) => {}
                _ = stop.wait_for(|s| *s) => {}
            }
            if let Ok(mut b) = busy.lock() {
                b.remove(&q);
            }
        });
    }
    Ok(())
}

/// Deliver the events of a queue until it is empty.
async fn drain(state: &Arc<AppState>, q: QueueId) {
    let mut wait = RETRY;
    let mut route: Option<(String, Receiver)> = None;
    while state.meta.is_leader() {
        let r = step(state, q, &mut route).await;
        let error = match r {
            Ok(Step::Empty) => return,
            Ok(Step::Done { error }) => error,
            Err(e) => Some(format!("{e:#}")),
        };
        let failed = error.is_some();
        if let Err(e) = report(state, q, error).await {
            tracing::debug!(error = %e, "cannot record the state of a queue");
        }
        if failed {
            // Settings may be wrong and corrected by now.
            route = None;
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(RETRY_MOST);
        } else {
            wait = RETRY;
        }
    }
}

enum Step {
    Empty,
    Done { error: Option<String> },
}

enum Receiver {
    Hook(Webhook, NotificationRule),
    Bucket(Arc<Remote>),
}

/// Who receives the events of a queue. `None`: nobody any more.
async fn receiver(
    state: &AppState,
    b: &BucketName,
    q: QueueId,
) -> anyhow::Result<Option<(String, Receiver)>> {
    let hooks: Option<Vec<NotificationRule>> = setting(state, b, Setting::Notifications).await?;
    let hook = hooks.into_iter().flatten();
    if let Some(r) = hook.into_iter().find(|r| notify_queue(b, r) == q) {
        let t = target(state, &r.target, Kind::Webhook).await?;
        let stamp = serde_json::to_string(&(&t, &r))?;
        return Ok(Some((stamp, Receiver::Hook(Webhook::new(state, &t)?, r))));
    }
    let copies: Option<Vec<ReplicationRule>> = setting(state, b, Setting::Replication).await?;
    let copy = copies.into_iter().flatten().filter(|r| r.enabled);
    if let Some(r) = copy.into_iter().find(|r| replicate_queue(b, r) == q) {
        let t = target(state, &r.target, Kind::S3).await?;
        let stamp = serde_json::to_string(&(&t, &r))?;
        let remote = Arc::new(Remote::new(state, &t, &r.bucket)?);
        return Ok(Some((stamp, Receiver::Bucket(remote))));
    }
    Ok(None)
}

async fn target(state: &AppState, name: &str, kind: Kind) -> anyhow::Result<Target> {
    let t = targets::load(state, name).await?;
    t.filter(|t| t.kind == kind)
        .ok_or_else(|| anyhow::anyhow!("the target {name:?} does not exist"))
}

async fn step(
    state: &Arc<AppState>,
    q: QueueId,
    route: &mut Option<(String, Receiver)>,
) -> anyhow::Result<Step> {
    let (events, queue) = state
        .meta
        .read(move |v| Ok((v.queued(&q, WINDOW)?, v.queue(&q)?)))
        .await?;
    let Some((_, first)) = events.first() else {
        return Ok(Step::Empty);
    };
    let bucket = first.bucket.clone();
    let ids = || events.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    if route.is_none() {
        *route = receiver(state, &bucket, q).await?;
    }
    let Some((_, to)) = route else {
        finish(state, q, ids()).await?;
        return Ok(Step::Done { error: None });
    };
    let now = state.clock.now();
    let (mut done, mut error) = match to {
        Receiver::Hook(hook, rule) => notify(state, hook, rule, &events).await,
        Receiver::Bucket(remote) => {
            if queue.lost > 0 && queue.waiting <= WINDOW as u64 {
                // Some changes were not queued; look at everything again.
                start_sync(state, &bucket, q).await?;
            }
            replicate(state, remote, &events).await
        }
    };
    let finished: HashSet<EventId> = done.iter().copied().collect();
    for (id, e) in &events {
        if !finished.contains(id) && now.0.saturating_sub(e.at.0) > GIVE_UP {
            tracing::error!(bucket = %e.bucket, key = e.key.as_str(), kind = ?e.kind, "event given up after 7 days");
            done.push(*id);
        }
    }
    if done.len() == events.len() {
        error = None;
    }
    if !done.is_empty() {
        finish(state, q, done).await?;
    }
    Ok(Step::Done { error })
}

async fn finish(state: &AppState, queue: QueueId, events: Vec<EventId>) -> anyhow::Result<()> {
    let cmd = Command::FinishEvents { queue, events };
    state.meta.write(cmd).await??;
    Ok(())
}

/// What the console shows about a queue; written only when it changes.
#[derive(Serialize, Deserialize, PartialEq)]
struct Status {
    error: String,
    at: i64,
}

pub async fn status(state: &AppState, q: &QueueId) -> anyhow::Result<Option<Value>> {
    let name = format!("{STATUS}{}", hex(q));
    let json = state.meta.read(move |v| v.server_setting(&name)).await?;
    Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
}

async fn report(state: &AppState, q: QueueId, error: Option<String>) -> anyhow::Result<()> {
    let old = status(state, &q).await?;
    let old = old.as_ref().and_then(|s| s["error"].as_str());
    if old == error.as_deref() {
        return Ok(());
    }
    if let Some(e) = &error {
        tracing::warn!(
            queue = hex(&q),
            error = e,
            "cannot deliver events; will retry"
        );
    }
    let at = state.clock.now().0.div_euclid(1_000_000_000);
    let value = error.map(|error| serde_json::to_string(&Status { error, at }));
    set(state, format!("{STATUS}{}", hex(&q)), value.transpose()?).await
}

async fn set(state: &AppState, name: String, value: Option<String>) -> anyhow::Result<()> {
    let cmd = Command::SetServerSetting { name, value };
    state.meta.write(cmd).await??;
    Ok(())
}

// --------------------------------------------------------- existing objects

/// Position of a run that queues all objects of a bucket.
#[derive(Serialize, Deserialize)]
struct Sync {
    bucket: BucketName,
    after: Option<(String, Option<u64>)>,
}

pub async fn start_sync(state: &AppState, b: &BucketName, q: QueueId) -> anyhow::Result<()> {
    let s = Sync {
        bucket: b.clone(),
        after: None,
    };
    let json = serde_json::to_string(&s)?;
    set(state, format!("{SYNC}{}", hex(&q)), Some(json)).await
}

pub async fn is_syncing(state: &AppState, q: &QueueId) -> anyhow::Result<bool> {
    let name = format!("{SYNC}{}", hex(q));
    Ok(state
        .meta
        .read(move |v| v.server_setting(&name))
        .await?
        .is_some())
}

async fn sync_page(state: &AppState, id: &str, json: &str) -> anyhow::Result<()> {
    let s: Sync = serde_json::from_str(json)?;
    let queue: QueueId = data_encoding::HEXLOWER
        .decode(id.as_bytes())?
        .as_slice()
        .try_into()?;
    let name = format!("{SYNC}{id}");
    let after = s.after.map(|(key, seq)| VersionPosition { key, seq });
    let b = s.bucket.clone();
    let (waiting, page) = state
        .meta
        .read(move |v| {
            let waiting = v.queue(&queue)?.waiting;
            if waiting > SYNC_WAIT || v.bucket(&b)?.is_none() {
                return Ok((waiting, Default::default()));
            }
            let page = v.list_versions(&b, "", None, after.as_ref(), SYNC_PAGE)?;
            Ok((waiting, page))
        })
        .await?;
    if waiting > SYNC_WAIT {
        return Ok(());
    }
    let mut items = Vec::new();
    for e in &page.entries {
        if let VersionEntry::Version {
            seq,
            is_latest: true,
            version,
        } = e
            && let VersionBody::Data(d) = &version.body
            && d.headers.get(REPLICA).is_none_or(|s| s != "REPLICA")
        {
            items.push((version.key.clone(), *seq));
        }
    }
    let mut more = page.truncated;
    if !items.is_empty() {
        let cmd = Command::EnqueueExisting {
            bucket: s.bucket.clone(),
            queue,
            items,
            at: state.clock.now(),
        };
        // The rule is gone, or its bucket.
        more &= state.meta.write(cmd).await?.is_ok();
    }
    let next = page.entries.last().map(VersionEntry::position);
    let value = next.filter(|_| more).map(|p| Sync {
        bucket: s.bucket,
        after: Some((p.key, p.seq)),
    });
    let value = value.map(|v| serde_json::to_string(&v)).transpose()?;
    set(state, name, value).await
}

// ----------------------------------------------------------- notifications

pub(crate) struct Webhook {
    http: reqwest::Client,
    url: String,
    secret: Zeroizing<String>,
}

impl Webhook {
    pub fn new(state: &AppState, t: &Target) -> anyhow::Result<Self> {
        Ok(Self {
            http: t.client()?,
            url: t.url.clone(),
            secret: t.secret(state)?,
        })
    }

    /// With a secret, the receiver can check where the request is from:
    /// `X-Noglobe-Signature: t={seconds},v1={HMAC-SHA256("{seconds}.{body}")}`.
    pub async fn post(&self, body: &Value, now: Timestamp) -> Result<(), RemoteError> {
        let body = body.to_string();
        let mut r = self
            .http
            .post(&self.url)
            .timeout(Duration::from_secs(30))
            .header("content-type", "application/json");
        if !self.secret.is_empty() {
            let t = now.0.div_euclid(1_000_000_000);
            let key =
                aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, self.secret.as_bytes());
            let mac = aws_lc_rs::hmac::sign(&key, format!("{t}.{body}").as_bytes());
            let mac = data_encoding::HEXLOWER.encode(mac.as_ref());
            r = r.header("x-noglobe-signature", format!("t={t},v1={mac}"));
        }
        let a = r.body(body).send().await?;
        if a.status().is_success() {
            return Ok(());
        }
        Err(RemoteError::Refused {
            status: a.status().as_u16(),
            code: "the web hook refused the notification".into(),
            message: String::new(),
        })
    }
}

/// One record as S3 describes it.
fn record(region: &str, rule: &NotificationRule, (id, e): &(EventId, Event)) -> Value {
    let name = EVENTS.iter().find(|(_, k)| *k == e.kind);
    let name = name.map_or("", |(n, _)| n.trim_start_matches("s3:"));
    let key = noglobe_s3::uri::encode(e.key.as_str().as_bytes(), true);
    let mut object = json!({
        "key": key,
        "sequencer": format!("{:016X}{:08X}", id.0, id.1),
    });
    if !e.etag.is_empty() {
        object["size"] = e.size.into();
        object["eTag"] = e.etag.trim_matches('"').into();
    }
    if e.version.is_some() {
        object["versionId"] = version_name(e.version).into();
    }
    json!({
        "eventVersion": "2.1",
        "eventSource": "noglobe:s3",
        "awsRegion": region,
        "eventTime": timestamp(e.at.0),
        "eventName": name,
        "s3": {
            "s3SchemaVersion": "1.0",
            "configurationId": rule.id,
            "bucket": { "name": e.bucket, "arn": format!("arn:noglobe:s3:::{}", e.bucket) },
            "object": object,
        },
    })
}

type Delivered = (Vec<EventId>, Option<String>);

async fn notify(
    state: &AppState,
    hook: &Webhook,
    rule: &NotificationRule,
    events: &[(EventId, Event)],
) -> Delivered {
    let mut done = Vec::new();
    for batch in events.chunks(RECORDS) {
        let region = &state.config.s3.region;
        let records: Vec<_> = batch.iter().map(|e| record(region, rule, e)).collect();
        let body = json!({
            "EventName": format!("s3:{}", records[0]["eventName"].as_str().unwrap_or("")),
            "Key": format!("{}/{}", batch[0].1.bucket, batch[0].1.key.as_str()),
            "Records": records,
        });
        if let Err(e) = hook.post(&body, state.clock.now()).await {
            return (done, Some(e.to_string()));
        }
        done.extend(batch.iter().map(|(id, _)| *id));
    }
    (done, None)
}

// ------------------------------------------------------------- replication

/// Trying again may help. The rest is about the object itself.
fn passing(e: &RemoteError) -> bool {
    match e {
        RemoteError::Transport(_) => true,
        RemoteError::Impossible(_) => false,
        RemoteError::Refused { status, code, .. } => {
            matches!(*status, 401 | 403 | 408 | 429 | 500..)
                || matches!(
                    &**code,
                    "NoSuchBucket" | "RequestTimeout" | "BadDigest" | "NoSuchUpload"
                )
        }
    }
}

async fn replicate(
    state: &Arc<AppState>,
    remote: &Arc<Remote>,
    events: &[(EventId, Event)],
) -> Delivered {
    let mut keys: BTreeMap<&str, Vec<&(EventId, Event)>> = BTreeMap::new();
    for e in events {
        keys.entry(e.1.key.as_str()).or_default().push(e);
    }
    let of_key = |of_key: Vec<&'_ (EventId, Event)>| {
        let (state, remote) = (state.clone(), remote.clone());
        let of_key: Vec<_> = of_key.into_iter().cloned().collect();
        send_in_order(state, remote, of_key).boxed()
    };
    let work: Vec<_> = keys.into_values().map(of_key).collect();
    let mut work = stream::iter(work).buffer_unordered(PARALLEL);
    let (mut done, mut error) = (Vec::new(), None);
    while let Some((d, e)) = work.next().await {
        done.extend(d);
        error = error.or(e);
    }
    (done, error)
}

async fn send_in_order(
    state: Arc<AppState>,
    remote: Arc<Remote>,
    events: Vec<(EventId, Event)>,
) -> Delivered {
    let mut done = Vec::new();
    for (id, e) in events {
        match replicate_one(&state, &remote, &e).await {
            Ok(()) => done.push(id),
            Err(err) if passing(&err) => return (done, Some(err.to_string())),
            Err(err) => {
                tracing::error!(bucket = %e.bucket, key = e.key.as_str(), error = %err, "an object cannot be replicated");
                done.push(id);
            }
        }
    }
    (done, None)
}

fn local(e: impl std::fmt::Display) -> RemoteError {
    RemoteError::Transport(format!("reading here: {e}"))
}

async fn replicate_one(
    state: &Arc<AppState>,
    remote: &Arc<Remote>,
    e: &Event,
) -> Result<(), RemoteError> {
    let (b, k, id) = (e.bucket.clone(), e.key.clone(), e.version);
    let found = state
        .meta
        .read(move |v| {
            let Some(rec) = v.bucket(&b)? else {
                return Ok(None);
            };
            let current = v.object(&b, &k)?;
            let named = match id {
                Some(_) => v.object_version(&b, &k, id)?,
                None => None,
            };
            Ok(Some((rec.versioning, current, named)))
        })
        .await
        .map_err(local)?;
    let Some((versioning, current, named)) = found else {
        return Ok(());
    };
    let is_data = |v: &ObjectVersion| matches!(v.body, VersionBody::Data(_));
    let now = || state.clock.now().0.div_euclid(1_000_000_000);
    let replica = || vec![(REPLICA.to_string(), "REPLICA".to_string())];
    match e.kind {
        EventKind::Deleted | EventKind::Expired if versioning != VersioningState::Unversioned => {
            // One version was removed for good. That is not repeated, so that
            // the other site keeps what is deleted here by mistake.
            Ok(())
        }
        EventKind::Deleted
        | EventKind::Expired
        | EventKind::MarkerCreated
        | EventKind::ExpiredMarker => {
            if current.as_ref().is_some_and(is_data) {
                // Written again since; that has an event of its own.
                return Ok(());
            }
            let r = remote.send(Method::DELETE, e.key.as_str(), &[], replica(), None, now());
            match r.await {
                Ok(_) => Ok(()),
                Err(RemoteError::Refused { code, .. }) if code == "NoSuchKey" => Ok(()),
                Err(e) => Err(e),
            }
        }
        _ => {
            let v = if e.version.is_some() {
                named
            } else {
                current.clone()
            };
            let Some(v) = v else { return Ok(()) };
            let VersionBody::Data(d) = &v.body else {
                return Ok(());
            };
            if d.needs_customer_key() {
                let m = "the object is encrypted with a key that only the client has";
                return Err(RemoteError::Impossible(m.into()));
            }
            let newest = current.is_some_and(|c| c.version_id == v.version_id);
            if matches!(e.kind, EventKind::TagsSet | EventKind::TagsRemoved) {
                if !newest {
                    return Ok(());
                }
                match send_tags(remote, e, d, now()).await {
                    Err(RemoteError::Refused { code, .. }) if code == "NoSuchKey" => {}
                    r => return r,
                }
            }
            if e.kind == EventKind::Existing {
                // Changed or deleted since it was listed: that has an event of
                // its own, which may have been sent already.
                if !newest || is_there(remote, e, d, now()).await? {
                    return Ok(());
                }
            }
            send_object(state, remote, e, d, now()).await
        }
    }
}

/// Does the other server have the same object already?
async fn is_there(
    remote: &Remote,
    e: &Event,
    d: &ObjectData,
    now: i64,
) -> Result<bool, RemoteError> {
    let key = e.key.as_str();
    let head = remote.send(Method::HEAD, key, &[], Vec::new(), None, now);
    let same = match head.await {
        Ok(r) => {
            let etag = r.headers().get("etag").and_then(|t| t.to_str().ok());
            etag == Some(&d.etag)
        }
        Err(RemoteError::Refused { status: 404, .. }) => false,
        Err(e) => return Err(e),
    };
    if same && d.headers.contains_key(TAGGING) {
        send_tags(remote, e, d, now).await?;
    }
    Ok(same)
}

async fn send_tags(
    remote: &Remote,
    e: &Event,
    d: &ObjectData,
    now: i64,
) -> Result<(), RemoteError> {
    let doc = noglobe_s3::tagging::to_xml(&noglobe_s3::tagging::of(d));
    let mut sum = checksum::Hasher::md5();
    sum.update(doc.as_bytes());
    let headers = vec![
        ("content-md5".into(), checksum::to_base64(&sum.finish())),
        ("content-type".into(), "application/xml".into()),
    ];
    let len = doc.len() as u64;
    let body = Some((doc.into(), len));
    let query = [("tagging", "")];
    remote
        .send(Method::PUT, e.key.as_str(), &query, headers, body, now)
        .await?;
    Ok(())
}

/// Headers that describe the object at the other server.
fn describe(d: &ObjectData, now: i64) -> Headers {
    let mut h: Headers = vec![(REPLICA.into(), "REPLICA".into())];
    if let Some(t) = &d.content_type {
        h.push(("content-type".into(), t.clone()));
    }
    for (k, v) in &d.headers {
        match k.as_str() {
            SEALED_KEY => h.push(("x-amz-server-side-encryption".into(), "AES256".into())),
            REPLICA => {}
            // Understood by noglobe; other servers keep the copy.
            EXPIRES_AT => {
                let left = v.parse::<i64>().unwrap_or(0) - now;
                h.push((crate::s3::EXPIRES_IN.into(), left.max(60).to_string()));
            }
            TAGGING => h.push((k.clone(), v.clone())),
            _ => h.push((k.clone(), v.clone())),
        }
    }
    let user = d.user_metadata.iter();
    h.extend(user.map(|(k, v)| (format!("x-amz-meta-{k}"), v.clone())));
    h
}

async fn body(
    state: &Arc<AppState>,
    d: &ObjectData,
    start: u64,
    len: u64,
) -> Result<Option<(reqwest::Body, u64)>, RemoteError> {
    let reader =
        ObjectReader::new(state.clone(), d, None, start, len).map_err(|e| local(e.message))?;
    let body: Body = reader.into_body().await.map_err(|e| local(e.message))?;
    let stream = body.into_data_stream();
    Ok(Some((reqwest::Body::wrap_stream(stream), len)))
}

fn md5(sum: &Checksum) -> (String, String) {
    ("content-md5".into(), checksum::to_base64(sum))
}

async fn send_object(
    state: &Arc<AppState>,
    remote: &Arc<Remote>,
    e: &Event,
    d: &ObjectData,
    now: i64,
) -> Result<(), RemoteError> {
    let key = e.key.as_str();
    let parts = &d.manifest.parts;
    let multipart = d.etag.contains('-') && !parts.is_empty();
    if !multipart {
        let mut h = describe(d, now);
        if let Some(p) = parts.first() {
            h.push(md5(&p.md5));
        }
        let data = body(state, d, 0, d.size()).await?;
        remote.send(Method::PUT, key, &[], h, data, now).await?;
        return Ok(());
    }
    // The same parts, so that the ETag is the same too.
    let r = remote
        .send(
            Method::POST,
            key,
            &[("uploads", "")],
            describe(d, now),
            None,
            now,
        )
        .await?;
    let text = r.text().await?;
    let id = text
        .split_once("<UploadId>")
        .and_then(|(_, r)| r.split_once("</"));
    let id = id.map(|(id, _)| id.to_string());
    let id = &id.ok_or_else(|| RemoteError::Transport("the answer has no UploadId".into()))?;
    let mut start = 0;
    let mut list = Vec::new();
    for p in parts {
        let len = if d.is_encrypted() {
            plain_len(p.size)
        } else {
            p.size
        };
        list.push((p.part_number, start, len, &p.md5));
        start += len;
    }
    let send_part = |(n, start, len, sum): (u32, u64, u64, &Checksum)| {
        let (number, sum) = (n.to_string(), md5(sum));
        async move {
            let data = body(state, d, start, len).await?;
            let query = [("partNumber", &*number), ("uploadId", id)];
            let now = state.clock.now().0.div_euclid(1_000_000_000);
            let r = remote
                .send(Method::PUT, key, &query, vec![sum], data, now)
                .await?;
            let tag = r.headers().get("etag").and_then(|t| t.to_str().ok());
            Ok::<_, RemoteError>((n, tag.unwrap_or_default().to_string()))
        }
        .boxed()
    };
    let sent = async {
        let work: Vec<_> = list.into_iter().map(send_part).collect();
        let mut sent = stream::iter(work).buffered(PARALLEL_PARTS);
        let mut doc = String::from("<CompleteMultipartUpload>");
        while let Some(p) = sent.next().await {
            let (n, tag) = p?;
            let tag = tag.trim_matches('"');
            doc.push_str(&format!(
                "<Part><PartNumber>{n}</PartNumber><ETag>&quot;{tag}&quot;</ETag></Part>"
            ));
        }
        doc.push_str("</CompleteMultipartUpload>");
        let len = doc.len() as u64;
        let now = state.clock.now().0.div_euclid(1_000_000_000);
        let query = [("uploadId", id.as_str())];
        let r = remote
            .send(
                Method::POST,
                key,
                &query,
                Vec::new(),
                Some((doc.into(), len)),
                now,
            )
            .await?;
        // S3 may report a failure after it began to answer.
        let text = r.text().await?;
        if text.contains("<Error>") {
            return Err(RemoteError::Transport(
                "the upload was not completed".into(),
            ));
        }
        Ok(())
    }
    .await;
    if sent.is_err() {
        let query = [("uploadId", id.as_str())];
        let now = state.clock.now().0.div_euclid(1_000_000_000);
        let _ = remote
            .send(Method::DELETE, key, &query, Vec::new(), None, now)
            .await;
    }
    sent
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn event_names() {
        let k = |p: &str| kinds(p);
        assert_eq!(k("s3:ObjectCreated:Put"), Some(EventKind::Put.bit()));
        let created = EventKind::Put.bit() | EventKind::Copy.bit() | EventKind::Multipart.bit();
        assert_eq!(k("s3:ObjectCreated:*"), Some(created));
        for bad in [
            "s3:*Created",
            "s3:ObjectCreated",
            "*",
            "s3:ObjectRestore:*",
            "",
        ] {
            assert_eq!(k(bad), None, "{bad}");
        }
    }

    #[test]
    fn queues_differ() {
        let b = BucketName::new("bkt").unwrap();
        let q = |p: &[&str]| queue_of(&b, Setting::Replication, p);
        assert_ne!(q(&["a", "bc"]), q(&["ab", "c"]));
        assert_ne!(q(&["a"]), queue_of(&b, Setting::Notifications, &["a"]));
    }
}
