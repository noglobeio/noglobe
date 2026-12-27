//! Other servers that notifications and replicas are sent to.
//!
//! Only administrators name an address. The owner of a bucket chooses among
//! the targets by name, so nobody can make this server send requests to an
//! address of their choice.

use anyhow::Context as _;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use noglobe_core::name::BucketName;
use noglobe_iam::policy::action::ADMIN_RESOURCE;
use noglobe_iam::secret;
use noglobe_meta::{Command, Setting};
use noglobe_s3::forwarding::{NotificationRule, ReplicationRule};
use noglobe_s3::sigv4::{self, Credentials, UNSIGNED_PAYLOAD};
use noglobe_s3::uri::{self, Query};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::auth::{ApiError, ApiResult, Authed, authorize_admin, parse};
use crate::buckets_api::ok;
use crate::iam_api::{Call, authn, split};
use crate::objects::commit;
use crate::s3::tags::setting;
use crate::s3::versions::require_same_version;
use crate::state::AppState;

const MANAGE: &str = "admin:ManageConfig";
const PURPOSE: &str = "target-secret";
const PREFIX: &str = "target/";
/// Until the answer begins.
const ANSWER: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Webhook,
    S3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub name: String,
    pub kind: Kind,
    pub url: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub access_key: String,
    /// The secret key, or what signs notifications; sealed with the master key.
    #[serde(default)]
    secret: Option<String>,
    /// Certificate authority (PEM) to trust besides the usual ones.
    #[serde(default)]
    pub ca: String,
}

impl Target {
    /// The secret is bound to the address, so that it cannot be sent elsewhere.
    fn owner(&self) -> Vec<u8> {
        format!("{}\n{}", self.name, self.url).into_bytes()
    }

    pub fn secret(&self, state: &AppState) -> anyhow::Result<Zeroizing<String>> {
        let Some(s) = &self.secret else {
            return Ok(Zeroizing::default());
        };
        let sealed = data_encoding::BASE64.decode(s.as_bytes())?;
        let keys = &state.identity.master_keys;
        let plain = secret::open(keys, PURPOSE, &self.owner(), &sealed)?;
        Ok(Zeroizing::new(String::from_utf8(plain)?))
    }

    fn check(&self) -> Result<Url, String> {
        let u = Url::parse(&self.url).map_err(|e| format!("the address is not valid: {e}"))?;
        if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
            return Err("the address must begin with http:// or https://".into());
        }
        if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
            return Err("the address must not contain a user name or a fragment".into());
        }
        if self.kind == Kind::S3 {
            if u.path() != "/" || u.query().is_some() {
                return Err("the address of an S3 server has no path".into());
            }
            if self.access_key.is_empty() || self.region.is_empty() {
                return Err("an S3 server needs a region and an access key".into());
            }
        }
        Ok(u)
    }

    pub fn client(&self) -> anyhow::Result<reqwest::Client> {
        let mut b = reqwest::Client::builder()
            .user_agent("noglobe")
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(ANSWER)
            .tcp_nodelay(true)
            .pool_max_idle_per_host(32);
        let own = reqwest::Certificate::from_pem_bundle(self.ca.as_bytes())
            .context("the certificate authority is not valid")?;
        for c in own {
            b = b.add_root_certificate(c);
        }
        crate::net::client(b)
    }
}

pub async fn load(state: &AppState, name: &str) -> anyhow::Result<Option<Target>> {
    let key = format!("{PREFIX}{name}");
    let json = state.meta.read(move |v| v.server_setting(&key)).await?;
    Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
}

async fn all(state: &AppState) -> ApiResult<Vec<Target>> {
    let list = state.meta.read(|v| v.server_settings(PREFIX)).await?;
    let one = |(_, j): (String, String)| serde_json::from_str(&j).map_err(ApiError::internal);
    list.into_iter().map(one).collect()
}

/// Names of the targets of one kind, for those who configure a bucket.
pub async fn names(state: &AppState, kind: Kind) -> ApiResult<Vec<String>> {
    let list = all(state).await?;
    let list = list.into_iter().filter(|t| t.kind == kind);
    Ok(list.map(|t| t.name).collect())
}

// ------------------------------------------------------------ S3 requests

/// A bucket on another server.
pub(crate) struct Remote {
    http: reqwest::Client,
    url: Url,
    credentials: Credentials,
    bucket: String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RemoteError {
    #[error("{0}")]
    Transport(String),
    #[error("{status} {code}: {message}")]
    Refused {
        status: u16,
        code: String,
        message: String,
    },
    /// Cannot succeed, however often it is tried.
    #[error("{0}")]
    Impossible(String),
}

impl From<reqwest::Error> for RemoteError {
    fn from(e: reqwest::Error) -> Self {
        // The innermost cause says what happened; the address is known.
        let mut cause: &dyn std::error::Error = &e;
        while let Some(c) = cause.source() {
            cause = c;
        }
        Self::Transport(cause.to_string())
    }
}

pub(crate) type Headers = Vec<(String, String)>;

impl Remote {
    pub fn new(state: &AppState, t: &Target, bucket: &str) -> anyhow::Result<Self> {
        Ok(Self {
            http: t.client()?,
            url: t.check().map_err(anyhow::Error::msg)?,
            credentials: Credentials {
                access_key: t.access_key.clone(),
                secret: t.secret(state)?.to_string(),
                region: t.region.clone(),
            },
            bucket: bucket.into(),
        })
    }

    /// `key` is empty for requests about the bucket.
    pub async fn send(
        &self,
        method: reqwest::Method,
        key: &str,
        query: &[(&str, &str)],
        headers: Headers,
        body: Option<(reqwest::Body, u64)>,
        now: i64,
    ) -> Result<reqwest::Response, RemoteError> {
        let mut path = format!("/{}", self.bucket);
        if !key.is_empty() {
            path = format!("{path}/{}", uri::encode(key.as_bytes(), true));
        }
        let mut url = self.url.clone();
        url.set_path(&path);
        // Libraries shorten paths such as a/../b, which are proper keys.
        if url.path() != path {
            return Err(RemoteError::Impossible(
                "a key with /./ or /../ cannot be sent to another server".into(),
            ));
        }
        let pair = |(k, v): &(&str, &str)| {
            let e = |s: &str| uri::encode(s.as_bytes(), false);
            format!("{}={}", e(k), e(v))
        };
        let text = query.iter().map(pair).collect::<Vec<_>>().join("&");
        url.set_query((!text.is_empty()).then_some(&text));
        let owned = |(k, v): &(&str, &str)| (k.to_string(), v.to_string());
        let query = Query(query.iter().map(owned).collect());
        let host = url.host_str().unwrap_or_default();
        let host = match url.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_string(),
        };
        let mut headers = headers;
        headers.push(("host".into(), host));
        let r = sigv4::Request {
            method: method.as_str(),
            raw_path: &path,
            query: &query,
            headers: &headers,
        };
        let signed = sigv4::sign(&r, &self.credentials, UNSIGNED_PAYLOAD, now)
            .map_err(|e| RemoteError::Impossible(e.message))?;
        let empty = body.is_none() && matches!(method.as_str(), "PUT" | "POST");
        let mut req = self.http.request(method, url);
        for (k, v) in headers {
            let v = reqwest::header::HeaderValue::from_bytes(v.as_bytes())
                .map_err(|e| RemoteError::Impossible(e.to_string()))?;
            req = req.header(k, v);
        }
        for (k, v) in signed {
            req = req.header(k, v);
        }
        if let Some((b, len)) = body {
            req = req.header("content-length", len).body(b);
        } else if empty {
            req = req.header("content-length", 0);
        }
        let mut a = req.send().await?;
        let status = a.status();
        if status.is_success() {
            return Ok(a);
        }
        let mut text = Vec::new();
        while let Ok(Some(c)) = a.chunk().await {
            text.extend_from_slice(&c);
            if text.len() > 16 * 1024 {
                break;
            }
        }
        let text = String::from_utf8_lossy(&text);
        let element = |n: &str| {
            let v = text.split_once(&format!("<{n}>"));
            let v = v.and_then(|(_, r)| r.split_once("</")).map(|(v, _)| v);
            v.unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(300)
        };
        Err(RemoteError::Refused {
            status: status.as_u16(),
            code: element("Code").collect(),
            message: element("Message").collect(),
        })
    }
}

/// Ask the other server for the bucket, before a rule depends on it.
pub async fn check_bucket(state: &AppState, target: &str, bucket: &str) -> Result<(), String> {
    let t = load(state, target).await.map_err(|e| e.to_string())?;
    let t = t
        .filter(|t| t.kind == Kind::S3)
        .ok_or_else(|| format!("there is no S3 target {target:?}"))?;
    BucketName::new(bucket).map_err(|e| e.to_string())?;
    let r = Remote::new(state, &t, bucket).map_err(|e| e.to_string())?;
    let now = state.clock.now().0.div_euclid(1_000_000_000);
    let head = r.send(reqwest::Method::HEAD, "", &[], Vec::new(), None, now);
    let fail = |e: String| format!("bucket {bucket:?} at {target:?} cannot be used: {e}");
    match tokio::time::timeout(Duration::from_secs(10), head).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(fail(e.to_string())),
        Err(_) => Err(fail("no answer".into())),
    }
}

// ---------------------------------------------------------- administration

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/admin/targets", get(list).post(create))
        .route(
            "/v1/admin/targets/{name}",
            axum::routing::put(update).delete(remove),
        )
        .route("/v1/admin/targets/{name}/test", post(test))
}

async fn manage(state: &AppState, c: &Call) -> ApiResult<Authed> {
    let a = authn(state, c).await?;
    authorize_admin(state, &a, c.ip, MANAGE, ADMIN_RESOURCE).await?;
    Ok(a)
}

fn missing(name: &str) -> ApiError {
    let m = format!("there is no target {name:?}");
    ApiError::new(StatusCode::NOT_FOUND, "NoSuchEntity", m)
}

/// Buckets with a rule for a target.
async fn users(state: &AppState, name: &str) -> ApiResult<Vec<BucketName>> {
    let all = state.meta.read(|v| v.buckets()).await?;
    let mut out = Vec::new();
    for b in all {
        let n: Option<Vec<NotificationRule>> =
            setting(state, &b.name, Setting::Notifications).await?;
        let r: Option<Vec<ReplicationRule>> = setting(state, &b.name, Setting::Replication).await?;
        let used = n.iter().flatten().any(|r| r.target == name)
            || r.iter().flatten().any(|r| r.target == name);
        if used {
            out.push(b.name);
        }
    }
    Ok(out)
}

async fn list(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    manage(&state, &split(&state, req).await?).await?;
    let mut out = Vec::new();
    for t in all(&state).await? {
        out.push(json!({
            "name": t.name,
            "kind": t.kind,
            "url": t.url,
            "region": t.region,
            "access_key": t.access_key,
            "has_secret": t.secret.is_some(),
            "ca": t.ca,
            "buckets": users(&state, &t.name).await?,
        }));
    }
    ok(json!({ "targets": out }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    #[serde(default)]
    name: Option<String>,
    kind: Kind,
    url: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    access_key: String,
    /// Left out: keep the one there is.
    #[serde(default)]
    secret: Option<String>,
    #[serde(default)]
    ca: String,
}

async fn create(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    let a = manage(&state, &c).await?;
    let b: Body = parse(&c.body)?;
    let name = b.name.clone().unwrap_or_default();
    let fits = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-';
    if name.is_empty() || name.len() > 64 || !name.bytes().all(fits) {
        return Err(ApiError::bad_request(
            "a name consists of 1 to 64 lower-case letters, digits and hyphens",
        ));
    }
    if load(&state, &name)
        .await
        .map_err(ApiError::internal)?
        .is_some()
    {
        let m = format!("the target {name:?} exists");
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "EntityAlreadyExists",
            m,
        ));
    }
    save(&state, &a, name, b, None).await
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = manage(&state, &c).await?;
    let b: Body = parse(&c.body)?;
    let old = load(&state, &name).await.map_err(ApiError::internal)?;
    let old = old.ok_or_else(|| missing(&name))?;
    if old.kind != b.kind {
        return Err(ApiError::bad_request("the kind cannot be changed"));
    }
    save(&state, &a, name, b, Some(old)).await
}

async fn save(
    state: &AppState,
    a: &Authed,
    name: String,
    b: Body,
    old: Option<Target>,
) -> ApiResult {
    let mut t = Target {
        name,
        kind: b.kind,
        url: b.url.trim().into(),
        region: b.region,
        access_key: b.access_key,
        secret: None,
        ca: b.ca,
    };
    t.check().map_err(ApiError::bad_request)?;
    t.client()
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    t.secret = match (b.secret.filter(|s| !s.is_empty()), old) {
        (Some(s), _) => {
            let sealed = secret::seal(
                crate::auth::master(state)?,
                PURPOSE,
                &t.owner(),
                s.as_bytes(),
            );
            Some(data_encoding::BASE64.encode(&sealed))
        }
        (None, Some(o)) if o.secret.is_some() && o.url != t.url => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "SecretRequired",
                "enter the secret again when changing the address",
            ));
        }
        (None, o) => o.and_then(|o| o.secret),
    };
    if t.kind == Kind::S3 && t.secret.is_none() {
        return Err(ApiError::bad_request("an S3 server needs a secret key"));
    }
    put(state, &t.name, Some(&t)).await?;
    tracing::info!(target: "audit", event = "admin.target.put", user = %a.user.name, name = t.name, url = t.url);
    ok(json!({ "name": t.name }))
}

async fn put(state: &AppState, name: &str, t: Option<&Target>) -> ApiResult<()> {
    require_same_version(state)?;
    let cmd = Command::SetServerSetting {
        name: format!("{PREFIX}{name}"),
        value: t
            .map(serde_json::to_string)
            .transpose()
            .map_err(ApiError::internal)?,
    };
    commit(state, cmd).await?;
    Ok(())
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let a = manage(&state, &split(&state, req).await?).await?;
    let found = load(&state, &name).await.map_err(ApiError::internal)?;
    found.ok_or_else(|| missing(&name))?;
    let used = users(&state, &name).await?;
    if let Some(b) = used.first() {
        let m = format!("the target is used by bucket {b}");
        return Err(ApiError::new(StatusCode::CONFLICT, "DeleteConflict", m));
    }
    put(&state, &name, None).await?;
    tracing::info!(target: "audit", event = "admin.target.delete", user = %a.user.name, name);
    ok(json!({}))
}

/// Can the target be reached, and does it accept the credentials?
async fn test(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    manage(&state, &split(&state, req).await?).await?;
    let t = load(&state, &name).await.map_err(ApiError::internal)?;
    let t = t.ok_or_else(|| missing(&name))?;
    let r = tokio::time::timeout(Duration::from_secs(15), probe(&state, &t)).await;
    let r = r.unwrap_or_else(|_| Err("no answer within 15 seconds".into()));
    let (works, message) = match r {
        Ok(()) => (true, String::new()),
        Err(m) => (false, m),
    };
    ok(json!({ "ok": works, "message": message }))
}

async fn probe(state: &AppState, t: &Target) -> Result<(), String> {
    let now = state.clock.now();
    if t.kind == Kind::Webhook {
        let body = json!({ "EventName": "noglobe:Test", "Records": [] });
        let hook = crate::delivery::Webhook::new(state, t).map_err(|e| e.to_string())?;
        return hook.post(&body, now).await.map_err(|e| e.to_string());
    }
    let remote = Remote::new(state, t, "").map_err(|e| e.to_string())?;
    let secs = now.0.div_euclid(1_000_000_000);
    let r = remote.send(reqwest::Method::GET, "", &[], Vec::new(), None, secs);
    match r.await {
        // The key is good, it may just not list all buckets.
        Ok(_) => Ok(()),
        Err(RemoteError::Refused { code, .. }) if code == "AccessDenied" => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Summary of a queue for the console.
pub(crate) fn queue_json(s: noglobe_meta::events::QueueState, status: Option<Value>) -> Value {
    json!({
        "waiting": s.waiting,
        "lost": s.lost,
        "error": status.as_ref().and_then(|s| s.get("error")).cloned(),
        "since": status.as_ref().and_then(|s| s.get("at")).cloned(),
    })
}

/// Is `k` a key that can be sent to another server?
#[cfg(test)]
fn sendable(k: &noglobe_core::name::ObjectKey) -> bool {
    let mut u = Url::parse("http://h/").expect("constant");
    let path = format!("/b/{}", uri::encode(k.as_str().as_bytes(), true));
    u.set_path(&path);
    u.path() == path
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keys_that_would_change_on_the_way_are_noticed() {
        let ok = |k: &str| sendable(&noglobe_core::name::ObjectKey::new(k).unwrap());
        for k in ["a", "a//b", "ü ?#%2F", "a/", ".hidden", "a..b/c", "'()*!"] {
            assert!(ok(k), "{k}");
        }
        for k in ["a/../b", "./a", "a/.", ".."] {
            assert!(!ok(k), "{k}");
        }
    }
}
