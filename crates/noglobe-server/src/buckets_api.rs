//! Bucket and object endpoints of the web console. They share the engine and
//! the permission checks of the S3 API; only the authentication (console
//! session instead of a request signature) and the format (JSON) differ.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::UploadId;
use noglobe_core::manifest::{CUSTOMER_KEY, EXPIRES_AT, SEALED_KEY, VersionBody};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::{DurabilityPolicy, Redundancy};
use noglobe_iam::policy::Context;
use noglobe_meta::read::ListEntry;
use noglobe_s3::semantics::{ByteRange, parse_range};
use noglobe_s3::uri::{self, Query};
use noglobe_s3::{Code, S3Error};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{
    ApiError, ApiResult, Authed, KeyCaller, allowed_s3, client_ip, identify, parse,
    request_context, session_has_mfa,
};
use crate::iam_api::ts;
use crate::objects::{self, Attributes, MAX_PUT, ObjectReader, Payload, Source, Verifier};
use crate::preview;
use crate::s3;
use crate::state::AppState;

/// Objects deleted per request when a folder is removed.
const DELETE_BATCH: usize = 500;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/buckets", get(list).post(create))
        .route("/v1/buckets/{bucket}", get(detail).delete(remove))
        .route(
            "/v1/buckets/{bucket}/policy",
            get(get_policy).put(put_policy).delete(delete_policy),
        )
        .route("/v1/buckets/{bucket}/objects", get(list_objects))
        .route("/v1/buckets/{bucket}/object", get(head).put(upload))
        .route("/v1/buckets/{bucket}/download", get(download))
        .route("/v1/buckets/{bucket}/preview", get(preview))
        .route("/v1/buckets/{bucket}/delete", post(delete_objects))
        .route(
            "/v1/buckets/{bucket}/uploads",
            get(list_uploads).post(begin_upload).delete(abort_upload),
        )
        .route("/v1/buckets/{bucket}/uploads/part", put(upload_part))
        .route(
            "/v1/buckets/{bucket}/uploads/complete",
            post(complete_upload),
        )
        .merge(crate::bucket_settings_api::routes())
        .merge(crate::sharing_api::routes())
}

/// Session, permissions and query of one console request.
pub(crate) struct Call {
    pub state: Arc<AppState>,
    pub who: Authed,
    context: Context,
    pub query: Query,
    ip: Option<IpAddr>,
}

impl Call {
    /// Reads what it needs from `req` up front: the returned future must not
    /// borrow the request, whose body cannot be shared between threads.
    pub(crate) fn new(
        state: &Arc<AppState>,
        req: &Request,
    ) -> impl Future<Output = ApiResult<Self>> + Send + use<> {
        let ip: Option<IpAddr> = client_ip(state, req);
        let csrf = req.method() != Method::GET && req.method() != Method::HEAD;
        let headers = req.headers().clone();
        let key = req.extensions().get::<KeyCaller>().cloned();
        let query = req.uri().query().unwrap_or("").to_string();
        let state = state.clone();
        async move {
            let who = identify(&state, &headers, key, csrf).await?;
            let mfa = session_has_mfa(&who.session, &who.user);
            Ok(Self {
                context: request_context(&state, &who.user.name, ip, mfa),
                query: Query::parse(&query)?,
                state,
                who,
                ip,
            })
        }
    }

    pub(crate) async fn may(
        &self,
        b: Option<&BucketName>,
        action: &str,
        arn: &str,
    ) -> ApiResult<bool> {
        let action = format!("s3:{action}");
        allowed_s3(
            &self.state,
            &self.who.user,
            self.who.key_policy(),
            b,
            &action,
            arn,
            &self.context,
        )
        .await
    }

    async fn require(&self, b: Option<&BucketName>, action: &str, arn: &str) -> ApiResult<()> {
        if self.may(b, action, arn).await? {
            return Ok(());
        }
        self.state.metrics.denied(crate::metrics::Service::S3);
        tracing::info!(target: "audit", event = "s3.denied", user = %self.who.user.name, action, resource = arn, ip = ?self.ip, via = "console");
        Err(ApiError::forbidden(format!(
            "s3:{action} is not allowed on {arn}"
        )))
    }

    /// Permission on the bucket itself, then its existence.
    pub(crate) async fn bucket(&self, name: &str, action: &str) -> ApiResult<BucketName> {
        let b = bucket_name(name)?;
        self.require(Some(&b), action, &arn(&b)).await?;
        s3::bucket(&self.state, &b).await?;
        Ok(b)
    }

    pub(crate) fn key(&self) -> ApiResult<ObjectKey> {
        Ok(uri::object_key(self.query.get("key").unwrap_or(""))?)
    }

    fn upload_id(&self) -> ApiResult<UploadId> {
        parse_upload_id(self.query.get("id"))
    }

    pub(crate) fn arg(&self, name: &str) -> Option<String> {
        self.query
            .get(name)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    }

    pub(crate) async fn object(
        &self,
        name: &str,
        action: &str,
    ) -> ApiResult<(BucketName, ObjectKey)> {
        self.object_named(name, self.query.get("key").unwrap_or(""), action)
            .await
    }

    pub(crate) async fn object_named(
        &self,
        name: &str,
        key: &str,
        action: &str,
    ) -> ApiResult<(BucketName, ObjectKey)> {
        let (b, k) = (bucket_name(name)?, uri::object_key(key)?);
        self.require(Some(&b), action, &format!("{}/{}", arn(&b), k.as_str()))
            .await?;
        Ok((b, k))
    }
}

pub(crate) fn arn(b: &BucketName) -> String {
    format!("arn:noglobe:s3:::{b}")
}

pub(crate) fn bucket_name(s: &str) -> ApiResult<BucketName> {
    BucketName::new(s).map_err(|e| ApiError::bad_request(e.to_string()))
}

pub(crate) async fn body_json<T: for<'de> Deserialize<'de>>(req: Request) -> ApiResult<T> {
    let b = axum::body::to_bytes(req.into_body(), 1024 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("request body too large"))?;
    parse(&b)
}

pub(crate) fn ok(v: Value) -> ApiResult {
    Ok(axum::Json(v).into_response())
}

// --------------------------------------------------------------- buckets

async fn list(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let all = state
        .meta
        .read(|v| {
            v.buckets()?
                .into_iter()
                .map(|b| {
                    let usage = v.bucket_usage(&b.name)?;
                    let policy = v.bucket_policy(&b.name)?.is_some();
                    let public = s3::sharing::exposure(v, &b.name)?;
                    Ok((b, usage, policy, public))
                })
                .collect::<std::io::Result<Vec<_>>>()
        })
        .await?;
    let see_all = c
        .may(None, "ListAllMyBuckets", "arn:noglobe:s3:::*")
        .await?;
    let mut list = Vec::new();
    for (b, usage, policy, public) in all {
        if see_all || c.may(Some(&b.name), "ListBucket", &arn(&b.name)).await? {
            list.push(json!({
                "name": b.name.as_str(),
                "created_at": ts(b.created_at),
                "objects": usage.objects,
                "bytes": usage.bytes,
                "has_policy": policy,
                "public": public.filter(|_| state.config.s3.sharing),
            }));
        }
    }
    ok(json!({
        "buckets": list,
        "can_create": c.may(None, "CreateBucket", "arn:noglobe:s3:::*").await?,
    }))
}

#[derive(Deserialize)]
struct CreateBody {
    name: String,
    #[serde(default)]
    versioning: bool,
    /// Can only be decided on here if the bucket must never exist without it.
    #[serde(default)]
    object_lock: bool,
    #[serde(default)]
    encryption: bool,
}

async fn create(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let body: CreateBody = body_json(req).await?;
    let b = bucket_name(&body.name)?;
    c.require(None, "CreateBucket", &arn(&b)).await?;
    // The permissions for the settings are checked before anything is created.
    for (wanted, action) in [
        (body.versioning, "PutBucketVersioning"),
        (body.object_lock, "PutBucketObjectLockConfiguration"),
        (body.encryption, "PutEncryptionConfiguration"),
    ] {
        if wanted {
            c.require(Some(&b), action, &arn(&b)).await?;
        }
    }
    s3::new_bucket(&state, &c.who.user.name, b.clone(), body.object_lock).await?;
    if body.versioning && !body.object_lock {
        s3::versions::set_versioning(&state, &b, true).await?;
    }
    if body.encryption {
        s3::versions::set_encryption(&state, &b, true).await?;
    }
    Ok((StatusCode::CREATED, axum::Json(json!({"name": b.as_str()}))).into_response())
}

async fn detail(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "ListBucket").await?;
    let rec = s3::bucket(&state, &b).await?;
    let n = b.clone();
    let (usage, policy, uploads, public) = state
        .meta
        .read(move |v| {
            Ok((
                v.bucket_usage(&n)?,
                v.bucket_policy(&n)?.is_some(),
                v.uploads(&n, "", None, 1000)?.len(),
                s3::sharing::exposure(v, &n)?,
            ))
        })
        .await?;
    let (bucket, objects) = (arn(&b), format!("{}/*", arn(&b)));
    let mut can = serde_json::Map::new();
    for (name, action, on) in [
        ("upload", "PutObject", &objects),
        ("download", "GetObject", &objects),
        ("delete_objects", "DeleteObject", &objects),
        ("delete_bucket", "DeleteBucket", &bucket),
        ("read_policy", "GetBucketPolicy", &bucket),
        ("write_policy", "PutBucketPolicy", &bucket),
        ("list_uploads", "ListBucketMultipartUploads", &bucket),
    ] {
        can.insert(name.into(), c.may(Some(&b), action, on).await?.into());
    }
    let durability = |p: DurabilityPolicy| match p.redundancy {
        Redundancy::Replicated { copies, .. } => json!({"kind": "replicated", "copies": copies}),
        Redundancy::ErasureCoded { data, parity, .. } => {
            json!({"kind": "erasure-coded", "data": data, "parity": parity})
        }
    };
    let large = objects::policy_for(&state, rec.default_policy, u64::MAX);
    let mut settings = serde_json::Map::new();
    crate::bucket_settings_api::describe(&c, &b, rec.versioning, &mut settings, &mut can).await?;
    let mut out = json!({
        "name": b.as_str(),
        "created_at": ts(rec.created_at),
        "objects": usage.objects,
        "bytes": usage.bytes,
        "has_policy": policy,
        "uploads": uploads,
        "public": public.filter(|_| state.config.s3.sharing),
        "sharing": state.config.s3.sharing,
        "durability": durability(rec.default_policy),
        "durability_large": durability(large),
        "region": state.config.s3.region,
        "can": can,
    });
    if let Value::Object(o) = &mut out {
        o.append(&mut settings);
    }
    ok(out)
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "DeleteBucket").await?;
    s3::delete_bucket(&state, &c.who.user.name, &b).await?;
    ok(json!({}))
}

async fn get_policy(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "GetBucketPolicy").await?;
    let doc = state.meta.read(move |v| v.bucket_policy(&b)).await?;
    ok(json!({ "document": doc }))
}

#[derive(Deserialize)]
struct PolicyBody {
    document: String,
}

async fn put_policy(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "PutBucketPolicy").await?;
    let body: PolicyBody = body_json(req).await?;
    s3::set_policy(&state, &c.who.user.name, &b, Some(body.document)).await?;
    ok(json!({}))
}

async fn delete_policy(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "DeleteBucketPolicy").await?;
    s3::set_policy(&state, &c.who.user.name, &b, None).await?;
    ok(json!({}))
}

// --------------------------------------------------------------- objects

async fn list_objects(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let mut c = Call::new(&state, &req).await?;
    let prefix = c.query.get("prefix").unwrap_or("").to_string();
    // Same condition keys as an S3 listing, so prefix rules apply here too.
    c.context = c
        .context
        .clone()
        .with("s3:prefix", prefix.clone())
        .with("s3:delimiter", "/")
        .with("s3:max-keys", "200");
    let b = c.bucket(&name, "ListBucket").await?;
    let after = c.arg("after");
    let sharing = state.config.s3.sharing;
    let (page, public) = state
        .meta
        .read(move |v| {
            let page = v.list_page(&b, &prefix, Some("/"), after.as_deref(), 200)?;
            let mut public = std::collections::HashSet::new();
            if sharing && s3::sharing::exposure(v, &b)?.is_some() {
                for name in page.entries.iter().map(ListEntry::name) {
                    if s3::sharing::public_by(v, &b, name)?.is_some() {
                        public.insert(name.to_string());
                    }
                }
            }
            Ok((page, public))
        })
        .await?;
    let next = page
        .entries
        .last()
        .filter(|_| page.truncated)
        .map(|e| e.name().to_string());
    let now = state.clock.now();
    let entries: Vec<_> = page
        .entries
        .iter()
        .filter_map(|e| match e {
            ListEntry::Prefix(p) => {
                Some(json!({"prefix": p, "public": public.contains(p.as_str())}))
            }
            ListEntry::Object(o) => match &o.version.body {
                VersionBody::Data(d) if d.has_expired(now) => None,
                VersionBody::Data(d) => Some(json!({
                    "key": o.key.as_str(),
                    "size": d.size(),
                    "modified": ts(o.version.created_at),
                    "expires_at": d.expires_at().map(ts),
                    "preview": preview::of(o.key.as_str(), d).map(|p| p.kind),
                    "public": public.contains(o.key.as_str()),
                })),
                VersionBody::DeleteMarker => None,
            },
        })
        .collect();
    ok(json!({"entries": entries, "next": next}))
}

async fn head(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let (b, k) = c.object(&name, "GetObject").await?;
    let (at, d) = s3::current(&state, &b, &k)
        .await?
        .ok_or(S3Error::from(Code::NoSuchKey))?;
    let sums: Vec<_> = d
        .checksums
        .iter()
        .map(|s| json!({"algorithm": s.algorithm, "value": noglobe_s3::checksum::to_base64(s)}))
        .collect();
    let hidden = [
        SEALED_KEY,
        CUSTOMER_KEY,
        EXPIRES_AT,
        noglobe_core::bucket::TAGGING,
    ];
    let shown = |k: &str| !hidden.contains(&k);
    // Without the key there is nothing to show or to download.
    let locked = d.needs_customer_key();
    let headers: std::collections::BTreeMap<_, _> =
        d.headers.iter().filter(|(k, _)| shown(k)).collect();
    let mine = format!("{}/{}", arn(&b), k.as_str());
    let tags = c
        .may(Some(&b), "GetObjectTagging", &mine)
        .await?
        .then(|| noglobe_s3::tagging::of(&d));
    let may_tag = c.may(Some(&b), "PutObjectTagging", &mine).await?;
    let (bucket, key) = (b.clone(), k.clone());
    let public = state
        .meta
        .read(move |v| s3::sharing::public_by(v, &bucket, key.as_str()))
        .await?
        .filter(|_| state.config.s3.sharing);
    let may_publish = crate::sharing_api::may_publish(&c, &b, k.as_str()).await?;
    ok(json!({
        "key": k.as_str(),
        "size": d.size(),
        "modified": ts(at),
        "expires_at": d.expires_at().map(ts),
        "etag": d.etag.trim_matches('"'),
        "content_type": d.content_type,
        "preview": preview::of(k.as_str(), &d).filter(|_| !locked).map(|p| p.kind),
        "encrypted": d.is_encrypted(),
        "customer_key": locked,
        "headers": headers,
        "metadata": d.user_metadata,
        "tags": tags,
        "may_tag": may_tag,
        // The path that makes it public: its own, a folder's, or the empty
        // one of the bucket.
        "public_by": public,
        "may_publish": may_publish,
        "address": s3::sharing::address(&b, k.as_str()),
        "checksums": sums,
        "parts": d.manifest.parts.len(),
        "chunks": d.manifest.parts.iter().map(|p| p.chunks.len()).sum::<usize>(),
    }))
}

async fn upload(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    // Scoped: nothing may borrow the request across an await.
    let (len, attributes) = {
        let h = |n: header::HeaderName| req.headers().get(n).and_then(|v| v.to_str().ok());
        let attributes = Attributes {
            content_type: h(header::CONTENT_TYPE).map(str::to_string),
            ..Attributes::default()
        };
        let len = h(header::CONTENT_LENGTH).and_then(|v| v.parse::<u64>().ok());
        (len, attributes)
    };
    let c = Call::new(&state, &req).await?;
    let (b, k) = c.object(&name, "PutObject").await?;
    let len = len.ok_or(S3Error::from(Code::MissingContentLength))?;
    let rec = s3::bucket(&state, &b).await?;
    if len > MAX_PUT {
        return Err(S3Error::new(
            Code::EntityTooLarge,
            "more than 5 GiB must be sent in parts",
        )
        .into());
    }
    // Overwriting has to be asked for.
    let condition = (c.query.get("overwrite") != Some("true"))
        .then_some(noglobe_meta::WriteCondition::IfNoneMatch);
    if condition.is_some() && s3::current(&state, &b, &k).await?.is_some() {
        return Err(exists());
    }
    let headers = match c.query.get("expires_in") {
        Some(v) => kept_for(&state, v.parse().ok())?,
        None => BTreeMap::new(),
    };
    let verifier = Verifier::new(None, None, None, None);
    let source = Source::Client(Box::new(Payload::new(req.into_body(), None, len, verifier)));
    let attributes = Attributes {
        headers,
        encrypt: s3::versions::encryption(&state, &b).await?,
        ..attributes
    };
    let w = objects::put(state.clone(), rec, k, attributes, condition, source)
        .await
        .map_err(|e| match e.code {
            Code::PreconditionFailed => exists(),
            _ => e.into(),
        })?;
    ok(json!({"etag": w.etag.trim_matches('"')}))
}

/// The headers of an object that ends after so many seconds.
fn kept_for(state: &AppState, seconds: Option<i64>) -> ApiResult<BTreeMap<String, String>> {
    let at = s3::expiry(state, seconds)?;
    Ok(BTreeMap::from([(EXPIRES_AT.to_string(), at)]))
}

fn exists() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "ObjectExists",
        "an object with this name already exists",
    )
}

async fn download(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let which = c.arg("version");
    let action = if which.is_some() {
        "GetObjectVersion"
    } else {
        "GetObject"
    };
    let (b, k) = c.object(&name, action).await?;
    let found = match which {
        None => s3::current(&state, &b, &k).await?,
        Some(id) => {
            let id = s3::versions::parse_version(&id)?;
            let v = s3::versions::load_version(&state, &b, &k, Some(id), false).await?;
            v.and_then(|(v, _)| match v.body {
                VersionBody::Data(d) => Some((v.created_at, *d)),
                VersionBody::DeleteMarker => None,
            })
        }
    };
    let (at, d) = found.ok_or(S3Error::from(Code::NoSuchKey))?;
    let size = d.size();
    let body = ObjectReader::new(state.clone(), &d, None, 0, size)?
        .into_body()
        .await?;
    let mut r = Response::new(body);
    let h = r.headers_mut();
    s3::object_headers(h, at, &d);
    // Always a download, never a page of the console's origin.
    let file = k
        .as_str()
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("object");
    let file = uri::encode(file.as_bytes(), false);
    s3::put_header(
        h,
        "content-disposition",
        &format!("attachment; filename*=UTF-8''{file}"),
    );
    s3::put_header(h, "content-length", &size.to_string());
    Ok(r)
}

/// Show an object inside the console. Supports ranges, so video can seek and
/// long texts are read only in part.
async fn preview(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let c = Call::new(&state, &req).await?;
    let (b, k) = c.object(&name, "GetObject").await?;
    let (at, d) = s3::current(&state, &b, &k)
        .await?
        .ok_or(S3Error::from(Code::NoSuchKey))?;
    let p = preview::of(k.as_str(), &d).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "NoPreview",
            "this kind of file cannot be previewed",
        )
    })?;
    let size = d.size();
    let range = match range {
        Some(r) => parse_range(&r, size)?,
        None => None,
    };
    let mut r = Response::new(axum::body::Body::empty());
    let ByteRange { start, len } = s3::apply_range(&mut r, range, size);
    let h = r.headers_mut();
    s3::put_header(h, "content-type", p.mime);
    s3::put_header(h, "accept-ranges", "bytes");
    s3::put_header(
        h,
        "last-modified",
        &httpdate::fmt_http_date(at.as_system_time()),
    );
    s3::put_header(h, "content-disposition", "inline");
    s3::put_header(h, "cross-origin-resource-policy", "same-origin");
    // The browser's PDF viewer refuses to run in a sandbox; it is isolated
    // from the page by the browser itself. Everything else gets no origin.
    let csp = if p.kind == "pdf" {
        s3::put_header(h, "x-frame-options", "SAMEORIGIN");
        "script-src 'none'; frame-ancestors 'self'"
    } else {
        "sandbox; default-src 'none'; style-src 'unsafe-inline'"
    };
    s3::put_header(h, "content-security-policy", csp);
    *r.body_mut() = ObjectReader::new(state.clone(), &d, None, start, len)?
        .into_body()
        .await?;
    Ok(r)
}

#[derive(Deserialize)]
struct DeleteBody {
    #[serde(default)]
    keys: Vec<String>,
    /// Delete everything below this prefix, one batch per request.
    prefix: Option<String>,
}

async fn delete_objects(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let body: DeleteBody = body_json(req).await?;
    let b = bucket_name(&name)?;
    let (keys, more) = match (body.prefix, body.keys) {
        (Some(p), keys) if keys.is_empty() && p.ends_with('/') => {
            let b = c.bucket(&name, "ListBucket").await?;
            let page = state
                .meta
                .read(move |v| v.list_page(&b, &p, None, None, DELETE_BATCH))
                .await?;
            let keys = page.entries.iter().map(|e| e.name().to_string()).collect();
            (keys, page.truncated)
        }
        (None, keys) if (1..=1000).contains(&keys.len()) => (keys, false),
        _ => {
            return Err(ApiError::bad_request(
                "give 1 to 1000 keys, or a prefix ending in /",
            ));
        }
    };
    // Check everything first: either all of it is allowed or nothing happens.
    let mut parsed = Vec::with_capacity(keys.len());
    for k in &keys {
        c.require(Some(&b), "DeleteObject", &format!("{}/{k}", arn(&b)))
            .await?;
        parsed.push(uri::object_key(k)?);
    }
    s3::bucket(&state, &b).await?;
    for k in &parsed {
        s3::delete_object(&state, &c.who.user.name, (&b, k), false).await?;
    }
    ok(json!({"deleted": parsed.len(), "more": more}))
}

async fn list_uploads(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "ListBucketMultipartUploads").await?;
    let list = state
        .meta
        .read(move |v| {
            v.uploads(&b, "", None, 200)?
                .into_iter()
                .map(|u| {
                    let parts = v.upload_parts(&u.bucket, &u.key, u.upload_id, 0, 10_000)?;
                    let bytes: u64 = parts.iter().map(|p| p.manifest.size).sum();
                    Ok(json!({
                        "id": u.upload_id.to_string(),
                        "key": u.key.as_str(),
                        "started_at": ts(u.initiated_at),
                        "parts": parts.len(),
                        "bytes": bytes,
                    }))
                })
                .collect::<std::io::Result<Vec<_>>>()
        })
        .await?;
    ok(json!({ "uploads": list }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewUpload {
    key: String,
    content_type: Option<String>,
    /// Without it, an existing object is an error.
    #[serde(default)]
    overwrite: bool,
    /// Seconds to keep the object; without it, until somebody deletes it.
    expires_in: Option<i64>,
}

/// Begin to send a large object in parts.
async fn begin_upload(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let n: NewUpload = body_json(req).await?;
    let (b, k) = c.object_named(&name, &n.key, "PutObject").await?;
    let rec = s3::bucket(&state, &b).await?;
    if !n.overwrite && s3::current(&state, &b, &k).await?.is_some() {
        return Err(exists());
    }
    let headers = match n.expires_in {
        Some(s) => kept_for(&state, Some(s))?,
        None => BTreeMap::new(),
    };
    let a = Attributes {
        headers,
        content_type: n.content_type,
        ..Attributes::default()
    };
    let (id, _) = s3::begin_upload(&state, &rec, (b, k), a).await?;
    ok(json!({"id": id.to_string()}))
}

async fn upload_part(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let len = req.headers().get(header::CONTENT_LENGTH);
    let len = len.and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let c = Call::new(&state, &req).await?;
    let (b, k) = c.object(&name, "PutObject").await?;
    let len = len.ok_or(S3Error::from(Code::MissingContentLength))?;
    if len > MAX_PUT {
        return Err(S3Error::from(Code::EntityTooLarge).into());
    }
    let part = c.query.get("part").and_then(|v| v.parse::<u32>().ok());
    let part = part
        .filter(|n| (1..=10_000).contains(n))
        .ok_or_else(|| ApiError::bad_request("part must be between 1 and 10000"))?;
    let up = objects::upload(&state, &b, &k, c.upload_id()?).await?;
    let verifier = Verifier::new(None, None, None, None);
    let source = Source::Client(Box::new(Payload::new(req.into_body(), None, len, verifier)));
    let w = objects::put_part(state.clone(), up, part, None, source).await?;
    ok(json!({"etag": w.etag.trim_matches('"')}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SentPart {
    part: u32,
    etag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishedUpload {
    key: String,
    id: String,
    parts: Vec<SentPart>,
    #[serde(default)]
    overwrite: bool,
}

async fn complete_upload(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let f: FinishedUpload = body_json(req).await?;
    let (b, k) = c.object_named(&name, &f.key, "PutObject").await?;
    let id = parse_upload_id(Some(&f.id))?;
    let md5 = |p: &SentPart| {
        let d = data_encoding::HEXLOWER.decode(p.etag.as_bytes()).ok()?;
        let sum = Checksum::new(ChecksumAlgorithm::Md5, d).ok()?;
        Some((p.part, sum))
    };
    let parts: Option<Vec<_>> = f.parts.iter().map(md5).collect();
    let parts = parts.ok_or_else(|| ApiError::bad_request("invalid etag of a part"))?;
    let condition = (!f.overwrite).then_some(noglobe_meta::WriteCondition::IfNoneMatch);
    let (etag, _) = s3::finish_upload(&state, (&b, &k, id), parts, condition)
        .await
        .map_err(|e| match e.code {
            Code::PreconditionFailed => exists(),
            _ => e.into(),
        })?;
    ok(json!({"etag": etag.trim_matches('"')}))
}

fn parse_upload_id(id: Option<&str>) -> ApiResult<UploadId> {
    id.and_then(|v| v.parse().ok())
        .ok_or_else(|| ApiError::bad_request("invalid upload id"))
}

async fn abort_upload(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let (b, k) = c.object(&name, "AbortMultipartUpload").await?;
    let id = c.upload_id()?;
    s3::abort_upload(&state, b, k, id).await?;
    ok(json!({}))
}
