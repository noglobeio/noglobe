//! Settings of buckets and versions of objects in the web console.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::Method;
use axum::routing::{get, post, put};
use noglobe_core::bucket::{
    DefaultRetention, Expiration, LifecycleRule, Lock, NoncurrentExpiration, ObjectLock,
    RetentionMode, Tags, check_rules,
};
use noglobe_core::manifest::{VersionBody, VersioningState};
use noglobe_core::name::BucketName;
use noglobe_core::time::Timestamp;
use noglobe_meta::events::QueueId;
use noglobe_meta::read::{VersionEntry, VersionPosition};
use noglobe_meta::{Setting, WhichVersion};
use noglobe_s3::cors::{self, CorsRule};
use noglobe_s3::forwarding::{NotificationRule, ReplicationRule};
use noglobe_s3::{Code, S3Error, tagging};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::auth::{ApiError, ApiResult};
use crate::buckets_api::{Call, arn, body_json, ok};
use crate::delivery;
use crate::iam_api::ts;
use crate::s3::{self, forward, tags, versions};
use crate::state::AppState;
use crate::targets::{self, Kind};

/// Versions shown of one object, and deleted objects per page.
const PAGE: usize = 500;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/buckets/{bucket}/versioning", put(put_versioning))
        .route("/v1/buckets/{bucket}/encryption", put(put_encryption))
        .route("/v1/buckets/{bucket}/object-lock", put(put_object_lock))
        .route(
            "/v1/buckets/{bucket}/lifecycle",
            get(get_lifecycle).put(put_lifecycle),
        )
        .route(
            "/v1/buckets/{bucket}/versions",
            get(list_versions).post(change_version),
        )
        .route("/v1/buckets/{bucket}/tags", put(put_tags))
        .route("/v1/buckets/{bucket}/object/tags", put(put_object_tags))
        .route("/v1/buckets/{bucket}/cors", put(put_cors))
        .route(
            "/v1/buckets/{bucket}/notifications",
            get(get_notifications).put(put_notifications),
        )
        .route(
            "/v1/buckets/{bucket}/replication",
            get(get_replication).put(put_replication),
        )
        .route(
            "/v1/buckets/{bucket}/replication/sync",
            post(sync_replication),
        )
        .route("/v1/buckets/{bucket}/deleted", get(list_deleted))
        .route("/v1/buckets/{bucket}/undelete", post(undelete))
}

/// Settings shown with a bucket, and what the user may do about them.
pub(crate) async fn describe(
    c: &Call,
    b: &BucketName,
    versioning: VersioningState,
    out: &mut Map<String, Value>,
    can: &mut Map<String, Value>,
) -> ApiResult<()> {
    let state = &c.state;
    let versioning = match versioning {
        VersioningState::Unversioned => "off",
        VersioningState::Enabled => "enabled",
        VersioningState::Suspended => "suspended",
    };
    let lock = versions::object_lock(state, b).await?;
    out.insert("versioning".into(), versioning.into());
    out.insert("object_lock".into(), json!(lock.map(LockBody::from)));
    out.insert(
        "encryption".into(),
        json!({
            "enabled": versions::encryption(state, b).await?,
            "by_server": state.config.storage.encrypt,
        }),
    );
    let (bucket, objects) = (arn(b), format!("{}/*", arn(b)));
    for (name, action, on) in [
        ("write_versioning", "PutBucketVersioning", &bucket),
        ("write_encryption", "PutEncryptionConfiguration", &bucket),
        (
            "write_object_lock",
            "PutBucketObjectLockConfiguration",
            &bucket,
        ),
        ("read_lifecycle", "GetLifecycleConfiguration", &bucket),
        ("write_lifecycle", "PutLifecycleConfiguration", &bucket),
        ("list_versions", "ListBucketVersions", &bucket),
        ("read_versions", "GetObjectVersion", &objects),
        ("delete_versions", "DeleteObjectVersion", &objects),
        ("read_tags", "GetBucketTagging", &bucket),
        ("write_tags", "PutBucketTagging", &bucket),
        ("read_cors", "GetBucketCors", &bucket),
        ("write_cors", "PutBucketCors", &bucket),
        ("read_notifications", "GetBucketNotification", &bucket),
        ("write_notifications", "PutBucketNotification", &bucket),
        ("read_replication", "GetReplicationConfiguration", &bucket),
        ("write_replication", "PutReplicationConfiguration", &bucket),
    ] {
        can.insert(name.into(), c.may(Some(b), action, on).await?.into());
    }
    if can["read_tags"] == true {
        let t: Option<Tags> = tags::setting(state, b, Setting::Tags).await?;
        out.insert("tags".into(), json!(t.unwrap_or_default()));
    }
    if can["read_cors"] == true {
        let r: Option<Vec<CorsRule>> = tags::setting(state, b, Setting::Cors).await?;
        out.insert("cors".into(), json!(r.unwrap_or_default()));
    }
    Ok(())
}

fn audit(c: &Call, event: &str, b: &BucketName) {
    tracing::info!(target: "audit", event, user = %c.who.user.name, bucket = %b, via = "console");
}

#[derive(Deserialize)]
struct Switch {
    enabled: bool,
}

async fn put_versioning(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutBucketVersioning").await?;
    let body: Switch = body_json(req).await?;
    versions::set_versioning(&state, &b, body.enabled).await?;
    audit(&c, "s3.bucket.versioning.put", &b);
    ok(json!({}))
}

async fn put_encryption(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutEncryptionConfiguration").await?;
    let body: Switch = body_json(req).await?;
    versions::set_encryption(&state, &b, body.enabled).await?;
    audit(&c, "s3.bucket.encryption.put", &b);
    ok(json!({}))
}

#[derive(Deserialize)]
struct TagsBody {
    tags: Tags,
}

async fn put_tags(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutBucketTagging").await?;
    let body: TagsBody = body_json(req).await?;
    let t = tagging::check(body.tags, tagging::MAX_BUCKET_TAGS)?;
    let t = Some(&t).filter(|t| !t.is_empty());
    tags::set_setting(&state, &b, Setting::Tags, t, Vec::new()).await?;
    audit(&c, "s3.bucket.tags.put", &b);
    ok(json!({}))
}

/// Tags of the current version of an object.
async fn put_object_tags(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let (b, k) = c.object(&name, "PutObjectTagging").await?;
    let body: TagsBody = body_json(req).await?;
    let t = tagging::check(body.tags, tagging::MAX_OBJECT_TAGS)?;
    let at = (&b, &k, WhichVersion::Current);
    tags::set_object_tags(&state, &c.who.user.name, at, &t).await?;
    ok(json!({}))
}

#[derive(Deserialize)]
struct CorsBody {
    rules: Vec<CorsRule>,
}

async fn put_cors(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutBucketCors").await?;
    let body: CorsBody = body_json(req).await?;
    let rules = (!body.rules.is_empty()).then_some(&body.rules);
    if let Some(r) = rules {
        cors::check(r)?;
    }
    tags::set_setting(&state, &b, Setting::Cors, rules, Vec::new()).await?;
    audit(&c, "s3.bucket.cors.put", &b);
    ok(json!({}))
}

#[derive(Serialize, Deserialize)]
struct LockBody {
    /// `null`: versions are only locked one by one.
    default: Option<RetentionBody>,
}

#[derive(Serialize, Deserialize)]
struct RetentionBody {
    mode: String,
    period: u32,
    years: bool,
}

impl From<ObjectLock> for LockBody {
    fn from(l: ObjectLock) -> Self {
        Self {
            default: l.default.map(|d| RetentionBody {
                mode: d.mode.as_str().into(),
                period: d.period,
                years: d.years,
            }),
        }
    }
}

async fn put_object_lock(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutBucketObjectLockConfiguration").await?;
    let body: LockBody = body_json(req).await?;
    let bad = || ApiError::bad_request("the default retention must be 1 day to 100 years");
    let default = body
        .default
        .map(|d| {
            let most = if d.years { 100 } else { 36_500 };
            let mode = RetentionMode::parse(&d.mode).ok_or_else(bad)?;
            if !(1..=most).contains(&d.period) {
                return Err(bad());
            }
            Ok(DefaultRetention {
                mode,
                period: d.period,
                years: d.years,
            })
        })
        .transpose()?;
    versions::set_object_lock(&state, &b, ObjectLock { default }).await?;
    audit(&c, "s3.bucket.object_lock.put", &b);
    ok(json!({}))
}

// --------------------------------------------- notifications, replication

#[derive(Deserialize)]
struct RulesBody {
    rules: Vec<Value>,
}

impl RulesBody {
    /// The state of the queue comes with every rule and means nothing here, so
    /// that a client can change what it has read and send it back.
    fn rules<T: serde::de::DeserializeOwned>(self) -> ApiResult<Vec<T>> {
        let one = |mut r: Value| {
            if let Value::Object(o) = &mut r {
                o.remove("queue");
            }
            serde_json::from_value(r).map_err(|e| ApiError::bad_request(e.to_string()))
        };
        self.rules.into_iter().map(one).collect()
    }
}

/// A rule with the state of its queue.
async fn with_queue(state: &AppState, rule: impl Serialize, q: QueueId) -> ApiResult<Value> {
    let waiting = state.meta.read(move |v| v.queue(&q)).await?;
    let status = delivery::status(state, &q)
        .await
        .map_err(ApiError::internal)?;
    let mut v = json!(rule);
    v["queue"] = targets::queue_json(waiting, status);
    Ok(v)
}

async fn get_notifications(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "GetBucketNotification").await?;
    let mut rules = Vec::new();
    for r in forward::notifications(&state, &b).await? {
        let q = delivery::notify_queue(&b, &r);
        rules.push(with_queue(&state, r, q).await?);
    }
    let targets = targets::names(&state, Kind::Webhook).await?;
    ok(json!({ "rules": rules, "targets": targets }))
}

async fn put_notifications(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutBucketNotification").await?;
    let rules: Vec<NotificationRule> = body_json::<RulesBody>(req).await?.rules()?;
    forward::set_notifications(&state, &b, &rules).await?;
    audit(&c, "s3.bucket.notification.put", &b);
    ok(json!({}))
}

async fn get_replication(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "GetReplicationConfiguration").await?;
    let mut rules = Vec::new();
    for r in forward::replication(&state, &b).await? {
        let q = delivery::replicate_queue(&b, &r);
        let mut v = with_queue(&state, r, q).await?;
        let syncing = delivery::is_syncing(&state, &q).await;
        v["queue"]["syncing"] = syncing.map_err(ApiError::internal)?.into();
        rules.push(v);
    }
    let targets = targets::names(&state, Kind::S3).await?;
    ok(json!({ "rules": rules, "targets": targets }))
}

async fn put_replication(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutReplicationConfiguration").await?;
    let rules: Vec<ReplicationRule> = body_json::<RulesBody>(req).await?.rules()?;
    forward::set_replication(&state, &b, &rules).await?;
    audit(&c, "s3.bucket.replication.put", &b);
    ok(json!({}))
}

#[derive(Deserialize)]
struct SyncBody {
    /// Of the rule.
    id: String,
}

/// Send all objects of the bucket again.
async fn sync_replication(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutReplicationConfiguration").await?;
    let body: SyncBody = body_json(req).await?;
    let rules = forward::replication(&state, &b).await?;
    let mut rules = rules.iter().filter(|r| r.enabled);
    let rule = rules
        .find(|r| r.id == body.id)
        .ok_or_else(|| ApiError::bad_request("there is no enabled rule with this id"))?;
    let q = delivery::replicate_queue(&b, rule);
    delivery::start_sync(&state, &b, q)
        .await
        .map_err(ApiError::internal)?;
    audit(&c, "s3.bucket.replication.sync", &b);
    ok(json!({}))
}

// -------------------------------------------------------------- lifecycle

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleBody {
    id: String,
    enabled: bool,
    #[serde(default)]
    prefix: String,
    larger_than: Option<u64>,
    smaller_than: Option<u64>,
    expire_days: Option<u32>,
    /// Unix seconds, midnight UTC.
    expire_date: Option<i64>,
    #[serde(default)]
    expire_markers: bool,
    noncurrent_days: Option<u32>,
    noncurrent_keep: Option<u32>,
    abort_days: Option<u32>,
    #[serde(default)]
    tags: Tags,
}

impl From<LifecycleRule> for RuleBody {
    fn from(r: LifecycleRule) -> Self {
        let (mut expire_days, mut expire_date, mut expire_markers) = (None, None, false);
        match r.expiration {
            Some(Expiration::Days(d)) => expire_days = Some(d),
            Some(Expiration::Date(t)) => expire_date = Some(ts(t)),
            Some(Expiration::DeleteMarker) => expire_markers = true,
            None => {}
        }
        Self {
            id: r.id,
            enabled: r.enabled,
            prefix: r.prefix,
            larger_than: r.larger_than,
            smaller_than: r.smaller_than,
            expire_days,
            expire_date,
            expire_markers,
            noncurrent_days: r.noncurrent.map(|n| n.days),
            noncurrent_keep: r.noncurrent.map(|n| n.keep),
            abort_days: r.abort_uploads,
            tags: r.tags,
        }
    }
}

impl TryFrom<RuleBody> for LifecycleRule {
    type Error = ApiError;
    fn try_from(r: RuleBody) -> Result<Self, ApiError> {
        let expiration = match (r.expire_days, r.expire_date, r.expire_markers) {
            (None, None, false) => None,
            (Some(d), None, false) => Some(Expiration::Days(d)),
            (None, Some(t), false) => Some(Expiration::Date(Timestamp(
                t.checked_mul(1_000_000_000)
                    .ok_or_else(|| ApiError::bad_request("the date is out of range"))?,
            ))),
            (None, None, true) => Some(Expiration::DeleteMarker),
            _ => {
                return Err(ApiError::bad_request(format!(
                    "rule {:?} says more than once when objects expire",
                    r.id
                )));
            }
        };
        Ok(Self {
            id: r.id,
            enabled: r.enabled,
            prefix: r.prefix,
            larger_than: r.larger_than,
            smaller_than: r.smaller_than,
            expiration,
            noncurrent: r.noncurrent_days.map(|days| NoncurrentExpiration {
                days,
                keep: r.noncurrent_keep.unwrap_or(0),
            }),
            abort_uploads: r.abort_days,
            tags: tagging::check(r.tags, tagging::MAX_OBJECT_TAGS)?,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Rules {
    rules: Vec<RuleBody>,
}

async fn get_lifecycle(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "GetLifecycleConfiguration").await?;
    let rules = versions::lifecycle(&state, &b).await?;
    let rules = rules.into_iter().map(RuleBody::from).collect();
    ok(json!(Rules { rules }))
}

async fn put_lifecycle(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutLifecycleConfiguration").await?;
    let body: Rules = body_json(req).await?;
    let rules = body
        .rules
        .into_iter()
        .map(LifecycleRule::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    if !rules.is_empty() {
        check_rules(&rules).map_err(|e| ApiError::bad_request(e.to_string()))?;
    }
    versions::set_lifecycle(&state, &b, rules).await?;
    audit(&c, "s3.bucket.lifecycle.put", &b);
    ok(json!({}))
}

// --------------------------------------------------------------- versions

/// All versions of one object, newest first.
async fn list_versions(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "ListBucketVersions").await?;
    let key = c.key()?;
    let (k, now) = (key.clone(), state.clock.now());
    let (found, more) = state
        .meta
        .read(move |v| {
            let page = v.list_versions(&b, k.as_str(), None, None, PAGE)?;
            let mut out: Vec<(bool, _, Lock)> = Vec::new();
            for e in page.entries {
                let VersionEntry::Version {
                    seq,
                    is_latest,
                    version,
                } = e
                else {
                    continue;
                };
                // Longer names with the same beginning follow.
                if version.key != k {
                    return Ok((out, false));
                }
                let lock = v.lock_at(&b, &k, seq)?;
                out.push((is_latest, version, lock));
            }
            Ok((out, page.truncated))
        })
        .await?;
    let list: Vec<_> = found
        .into_iter()
        .map(|(latest, v, lock)| {
            let (size, etag) = match &v.body {
                VersionBody::Data(d) => (Some(d.size()), Some(d.etag.trim_matches('"'))),
                VersionBody::DeleteMarker => (None, None),
            };
            json!({
                "id": versions::version_name(v.version_id),
                "latest": latest,
                "marker": size.is_none(),
                "size": size,
                "etag": etag,
                "modified": ts(v.created_at),
                "legal_hold": lock.legal_hold,
                "retention": lock.retention.filter(|r| r.until > now).map(|r| json!({
                    "mode": r.mode.as_str(),
                    "until": ts(r.until),
                })),
            })
        })
        .collect();
    ok(json!({"versions": list, "more": more}))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Restore,
    Delete,
}

#[derive(Deserialize)]
struct VersionBodyRequest {
    key: String,
    id: String,
    action: Action,
}

/// Make an old version the current one again, or delete one for good.
async fn change_version(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let body: VersionBodyRequest = body_json(req).await?;
    let id = versions::parse_version(&body.id)?;
    let user = &c.who.user.name;
    match body.action {
        Action::Restore => {
            let (b, k) = c.object_named(&name, &body.key, "GetObjectVersion").await?;
            c.object_named(&name, &body.key, "PutObject").await?;
            s3::restore_version(&state, user, &b, &k, id).await?;
        }
        Action::Delete => {
            let (b, k) = c
                .object_named(&name, &body.key, "DeleteObjectVersion")
                .await?;
            s3::bucket(&state, &b).await?;
            // Governance retention can only be bypassed with an S3 client.
            s3::delete_version(&state, user, (&b, &k, id), false).await?;
        }
    }
    ok(json!({}))
}

/// Objects below a prefix that are hidden by a delete marker.
async fn list_deleted(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    debug_assert_eq!(req.method(), Method::GET);
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "ListBucketVersions").await?;
    let prefix = c.query.get("prefix").unwrap_or("").to_string();
    // `{position}:{key}`, as returned below.
    let bad = || S3Error::from(Code::InvalidArgument);
    let mut after = match c.arg("after") {
        None => None,
        Some(a) => {
            let (seq, key) = a.split_once(':').ok_or_else(bad)?;
            Some(VersionPosition {
                key: key.to_string(),
                seq: Some(seq.parse().map_err(|_| bad())?),
            })
        }
    };
    let mut found = Vec::new();
    // Objects with many versions, none of them deleted, fill whole pages.
    for _ in 0..20 {
        let (n, p, a) = (b.clone(), prefix.clone(), after.take());
        let page = state
            .meta
            .read(move |v| v.list_versions(&n, &p, None, a.as_ref(), PAGE))
            .await?;
        after = page
            .entries
            .last()
            .filter(|_| page.truncated)
            .map(VersionEntry::position);
        for e in page.entries {
            if let VersionEntry::Version {
                is_latest: true,
                version,
                ..
            } = e
                && matches!(version.body, VersionBody::DeleteMarker)
            {
                found.push(json!({
                    "key": version.key.as_str(),
                    "id": versions::version_name(version.version_id),
                    "deleted_at": ts(version.created_at),
                }));
            }
        }
        if after.is_none() || found.len() >= PAGE {
            break;
        }
    }
    let next = after.map(|p| format!("{}:{}", p.seq.unwrap_or(0), p.key));
    ok(json!({"entries": found, "next": next}))
}

#[derive(Deserialize)]
struct Undelete {
    key: String,
    /// The delete marker.
    id: String,
}

/// Remove a delete marker, which brings the object back.
async fn undelete(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let body: Undelete = body_json(req).await?;
    let id = versions::parse_version(&body.id)?;
    let (b, k) = c
        .object_named(&name, &body.key, "DeleteObjectVersion")
        .await?;
    let found = versions::load_version(&state, &b, &k, Some(id), true).await?;
    // Never delete data here, whatever the client sent.
    if !found.is_some_and(|(v, _)| matches!(v.body, VersionBody::DeleteMarker)) {
        return Err(S3Error::from(Code::NoSuchVersion).into());
    }
    s3::delete_version(&state, &c.who.user.name, (&b, &k, id), false).await?;
    ok(json!({}))
}
