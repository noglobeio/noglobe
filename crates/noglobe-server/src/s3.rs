//! The S3 API: authentication, authorization and one handler per operation.
//!
//! Every request must be signed (Signature V4, header or presigned URL),
//! except for reading what was made public or is opened with a link
//! ([`sharing`]). Operations and request headers that are
//! not implemented are answered with `NotImplemented` instead of being
//! ignored, because silently dropping, say, an encryption header would
//! mislead the client. See docs/architecture/s3-compatibility.md.
//!
//! The S3 port also hosts Noglobe's own endpoints under the reserved prefix
//! [`RESERVED_PREFIX`] (ADR-013): one port per node serves S3, the console
//! API and the web console. S3 bucket names cannot contain `_`, so path-style
//! requests can never collide with it.
//!
//! Objects are served from the same origin as the console. Every object
//! response therefore carries `Content-Security-Policy: sandbox`, so an HTML
//! file somebody uploaded cannot act with the console session of whoever
//! opens it.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use noglobe_core::bucket::{Lock, TAGGING};
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::{UploadId, VersionId};
use noglobe_core::manifest::{
    BucketRecord, CUSTOMER_KEY, EXPIRES_AT, MultipartUpload, ObjectData, SEALED_KEY, VersionBody,
    VersioningState, plain_len,
};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;
use noglobe_iam::model::{ACCESS_KEY_PURPOSE, AccessKeyRecord, KeyStatus, UserRecord, UserStatus};
use noglobe_iam::policy::Context;
use noglobe_iam::secret;
use noglobe_meta::events::{COPIED, REPLICA};
use noglobe_meta::read::ListEntry;
use noglobe_meta::{Command, Setting, WriteCondition};
use noglobe_s3::chunked::Decoder;
use noglobe_s3::semantics::{ByteRange, Conditions, etag_matches, parse_range};
use noglobe_s3::sigv4::{Auth, ChunkSigner, Payload as Signed, Request as SignedRequest};
use noglobe_s3::uri::{self, Query, Target};
use noglobe_s3::xml::{self, Writer, escape as xml_escape};
use noglobe_s3::{Code, checksum, tagging};
use tower::ServiceExt;

use crate::admin;
use crate::objects::{
    self, Attributes, MAX_PUT, ObjectReader, Payload, Source, Verifier, command_error, commit,
    internal, meta_error,
};
use crate::sealing::{CustomerKey, DataKey};
use crate::state::AppState;
use zeroize::Zeroizing;

pub(crate) mod forward;
pub(crate) mod hosts;
mod post_upload;
pub(crate) mod sharing;
pub(crate) mod tags;
mod trace;
pub(crate) mod versions;

use sharing::By;
use trace::Trace;
use versions::{load_version, parse_version, version_name};

type Failure = noglobe_s3::S3Error;
type Outcome<T = Response> = Result<T, Failure>;

/// Largest XML or JSON request document.
const MAX_DOCUMENT: u64 = 4 * 1024 * 1024;
const MAX_USER_METADATA: usize = 2 * 1024;

/// Path prefix reserved for Noglobe's own endpoints on the S3 port.
pub const RESERVED_PREFIX: &str = "/_noglobe";

pub fn router(state: Arc<AppState>) -> Router {
    let api = crate::auth::router().layer(axum::middleware::from_fn_with_state(
        state.clone(),
        crate::auth::gate,
    ));
    let reserved = Router::new()
        .route("/health/live", get(admin::live))
        .route("/health/ready", get(admin::ready))
        .merge(api)
        .route("/console", get(crate::console::redirect))
        .route("/console/", get(crate::console::serve_root))
        .route("/console/{*path}", get(crate::console::serve))
        .fallback(|| async { (StatusCode::NOT_FOUND, "not found\n") });
    let domains = state.config.s3.domains.clone();
    let all = Router::new()
        .nest(RESERVED_PREFIX, reserved)
        .fallback(entry)
        .with_state(state);
    if domains.is_empty() {
        return all;
    }
    // Before routing, because the path decides where a request goes.
    let domains: Arc<[String]> = domains.into();
    Router::new().fallback(move |req: Request| {
        let req = hosts::to_path_style(&domains, req);
        all.clone().oneshot(req)
    })
}

/// Is this a person opening the server's address in a browser? S3 clients
/// never ask for HTML, and signed requests are always left to S3.
fn is_browser_visit(method: &Method, uri: &Uri, headers: &HeaderMap) -> bool {
    method == Method::GET
        && uri.path() == "/"
        && uri.query().is_none()
        && !headers.contains_key(header::AUTHORIZATION)
        && headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("text/html"))
}

async fn entry(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let begun = std::time::Instant::now();
    let (method, uri) = (req.method().clone(), req.uri().clone());
    if is_browser_visit(&method, &uri, req.headers()) {
        // Temporary: a cached permanent redirect would outlive this server on
        // the same address.
        return axum::response::Redirect::temporary(noglobe_console::BASE_PATH).into_response();
    }
    let trace = Trace::new(&state, &req);
    let request_id = &trace.id;
    let req = req.map(|body| trace.request(body));
    let origin = req.headers().get(header::ORIGIN).cloned();
    let visitor = is_visitor(&method, req.headers());
    let work = async {
        if req.method() != Method::OPTIONS {
            return dispatch(&state, req, &trace).await;
        }
        let (parts, _) = req.into_parts();
        tags::preflight(&state, &parts.uri, &parts.headers).await
    };
    let mut resp = match noglobe_meta::one_request(work).await {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!(%method, path = uri.path(), %request_id, code = e.code.as_str(), "S3 request failed");
            let headers = e.headers.clone();
            let shared = uri
                .query()
                .is_some_and(|q| q.contains("share=") || q.contains(PRESIGNED));
            let page = Some(()).filter(|()| visitor);
            let page = page.and_then(|()| visitor_page(&e, shared));
            let mut r = page.unwrap_or_else(|| {
                S3Error {
                    status: status(&e),
                    code: e.code.as_str(),
                    message: e.message,
                    resource: uri.path().to_owned(),
                    request_id: request_id.clone(),
                }
                .into_response_for(&method)
            });
            for (k, v) in headers {
                put_header(r.headers_mut(), k, &v);
            }
            r
        }
    };
    if method != Method::OPTIONS
        && let Some(o) = origin.as_ref().and_then(|o| o.to_str().ok())
    {
        tags::answer_page(&state, (method.as_str(), &uri, o), &mut resp).await;
    }
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(request_id) {
        h.insert("x-amz-request-id", v);
    }
    h.insert(header::SERVER, HeaderValue::from_static("Noglobe"));
    state
        .metrics
        .s3_requests
        .get_or_create(&vec![("status".into(), resp.status().as_u16().to_string())])
        .inc();
    // Only methods S3 uses: a label must not take arbitrary client input.
    let verb = ["GET", "HEAD", "PUT", "POST", "DELETE"]
        .into_iter()
        .find(|m| *m == method.as_str())
        .unwrap_or("other");
    state
        .metrics
        .s3_duration
        .get_or_create(&vec![("method".into(), verb.into())])
        .observe(begun.elapsed().as_secs_f64());
    trace.answered(resp.status());
    resp.map(|body| trace.response(body))
}

fn status(e: &Failure) -> StatusCode {
    StatusCode::from_u16(e.code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn unsupported(what: impl Into<String>) -> Failure {
    Failure::new(Code::NotImplemented, what)
}

// -------------------------------------------------------- authentication

/// An authenticated request, minus its body.
struct Call {
    state: Arc<AppState>,
    user: UserRecord,
    session_policy: Option<String>,
    context: Context,
    headers: HeaderMap,
    query: Query,
    signed: Signed,
    /// None if there is no signature.
    signer: Option<ChunkSigner>,
    by: By,
    /// Is the connection encrypted, or does it stay on this machine?
    private: bool,
    trace: Arc<Trace>,
}

/// An object to be read.
struct Loaded {
    at: Timestamp,
    data: ObjectData,
    /// Its version id, in a bucket with versioning.
    version: Option<String>,
    lock: Lock,
}

/// Verify the signature and load the identity behind it.
/// Whoever signed a request with an access key, which is checked.
pub(crate) struct Signer {
    pub key: AccessKeyRecord,
    pub user: UserRecord,
    pub payload: Signed,
    pub presigned: bool,
    chunks: ChunkSigner,
}

/// `None` if the request has no signature.
pub(crate) async fn signer(
    state: &AppState,
    method: &Method,
    target: &Uri,
    headers: &HeaderMap,
    query: &Query,
) -> Outcome<Option<Signer>> {
    let mut list: Vec<(String, String)> = Vec::with_capacity(headers.len() + 1);
    for (k, v) in headers {
        let v = std::str::from_utf8(v.as_bytes())
            .map_err(|_| Failure::new(Code::InvalidArgument, format!("header {k} is not UTF-8")))?;
        list.push((k.as_str().to_string(), v.to_string()));
    }
    // HTTP/2 carries the host in the request target.
    if !headers.contains_key(header::HOST)
        && let Some(a) = target.authority()
    {
        list.push(("host".into(), a.to_string()));
    }
    let signed = SignedRequest {
        method: method.as_str(),
        raw_path: hosts::sent_path(&state.config.s3.domains, headers, target),
        query,
        headers: &list,
    };
    let now = state.clock.now();
    let Some(auth) = Auth::parse(
        &signed,
        &state.config.s3.region,
        now.0.div_euclid(1_000_000_000),
    )?
    else {
        return Ok(None);
    };
    let id = auth.access_key.clone();
    let found = state
        .meta
        .read(move |v| {
            let Some(k) = v.access_key(&id)? else {
                return Ok(None);
            };
            Ok(v.user(&k.owner)?.map(|u| (k, u)))
        })
        .await
        .map_err(meta_error)?;
    let (key, user): (AccessKeyRecord, UserRecord) = found.ok_or(Code::InvalidAccessKeyId)?;
    let plain = secret::open(
        &state.identity.master_keys,
        ACCESS_KEY_PURPOSE,
        key.access_key_id.as_bytes(),
        &key.sealed_secret,
    )
    .map_err(internal)?;
    let chunks = auth.verify(&signed, &plain)?;
    // Reported only to holders of the secret.
    if key.expires_at.is_some_and(|t| t <= now) {
        return Err(Code::ExpiredToken.into());
    }
    if key.status != KeyStatus::Active || user.status != UserStatus::Active {
        return Err(Failure::new(
            Code::AccessDenied,
            "the access key or its owner is disabled",
        ));
    }
    Ok(Some(Signer {
        key,
        user,
        payload: auth.payload,
        presigned: auth.presigned,
        chunks,
    }))
}

async fn authenticate(
    state: &Arc<AppState>,
    method: &Method,
    target: &Uri,
    headers: HeaderMap,
    ip: Option<IpAddr>,
    trace: &Arc<Trace>,
) -> Outcome<Call> {
    let query = Query::parse(target.query().unwrap_or(""))?;
    let Some(by) = signer(state, method, target, &headers, &query).await? else {
        return sharing::visitor(state, method, target, headers, query, (ip, trace)).await;
    };
    let user = by.user;
    trace.signed_by(&user.name, &by.key.access_key_id);
    let mut context = describe_client(state, &user.name, ip, &headers);
    if let Some(t) = headers.get(TAGGING).and_then(|t| t.to_str().ok()) {
        context = tags::with_tags(context, &tagging::from_query(t)?);
    }
    Ok(Call {
        state: state.clone(),
        session_policy: by.key.session_policy,
        user,
        context,
        headers,
        query,
        signed: by.payload,
        signer: Some(by.chunks),
        by: By::Signature,
        private: is_private(state, ip),
        trace: trace.clone(),
    })
}

/// What policies can ask about a request.
fn describe_client(
    state: &AppState,
    user: &str,
    ip: Option<IpAddr>,
    headers: &HeaderMap,
) -> Context {
    let mut context = crate::auth::request_context(state, user, ip, false);
    for (name, key) in [
        ("user-agent", "aws:UserAgent"),
        ("referer", "aws:Referer"),
        (ENCRYPTED, "s3:x-amz-server-side-encryption"),
    ] {
        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
            context = context.with(key, v);
        }
    }
    context
}

fn is_private(state: &AppState, ip: Option<IpAddr>) -> bool {
    state.config.s3.tls_cert_file.is_some() || ip.is_some_and(|i| i.is_loopback())
}

fn bucket_arn(b: &BucketName) -> String {
    format!("arn:noglobe:s3:::{b}")
}

fn object_arn(b: &BucketName, k: &str) -> String {
    format!("arn:noglobe:s3:::{b}/{k}")
}

impl Call {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    async fn may(&self, bucket: Option<&BucketName>, action: &str, arn: &str) -> Outcome<bool> {
        if self.by == By::Everybody {
            // That the path is public has been checked.
            let Some(b) = bucket.filter(|_| action == "GetObject") else {
                return Ok(false);
            };
            let denied = crate::auth::denied_to_everybody(&self.state, b, arn, &self.context);
            return Ok(!denied.await?);
        }
        Ok(crate::auth::allowed_s3(
            &self.state,
            &self.user,
            self.session_policy.as_deref(),
            bucket,
            &format!("s3:{action}"),
            arn,
            &self.context,
        )
        .await?)
    }

    async fn require(&self, bucket: Option<&BucketName>, action: &str, arn: &str) -> Outcome<()> {
        if self.may(bucket, action, arn).await? {
            return Ok(());
        }
        self.state.metrics.denied(crate::metrics::Service::S3);
        tracing::info!(target: "audit", event = "s3.denied", user = %self.user.name, action, resource = arn, ip = ?self.trace.ip, request_id = self.trace.id);
        Err(Code::AccessDenied.into())
    }

    async fn on_bucket(&self, b: &BucketName, action: &str) -> Outcome<BucketRecord> {
        self.require(Some(b), action, &bucket_arn(b)).await?;
        bucket(&self.state, b).await
    }

    async fn on_object(
        &self,
        b: &BucketName,
        k: &ObjectKey,
        action: &str,
    ) -> Outcome<BucketRecord> {
        self.require(Some(b), action, &object_arn(b, k.as_str()))
            .await?;
        bucket(&self.state, b).await
    }

    /// Hide whether a key exists from callers who may not list the bucket.
    async fn missing_key(&self, b: &BucketName) -> Failure {
        if self.by != By::Signature {
            return Code::NoSuchKey.into();
        }
        match self.may(Some(b), "ListBucket", &bucket_arn(b)).await {
            Ok(true) => Code::NoSuchKey.into(),
            Ok(false) => Code::AccessDenied.into(),
            Err(e) => e,
        }
    }

    /// The object a read addresses, or the right error. `which`: a version
    /// the caller named.
    async fn load(
        &self,
        b: &BucketName,
        k: &ObjectKey,
        which: Option<Option<VersionId>>,
    ) -> Outcome<Loaded> {
        let rec = match which {
            None => self.on_object(b, k, "GetObject").await?,
            Some(id) => {
                let c = self.about_version(id);
                c.on_object(b, k, "GetObjectVersion").await?
            }
        };
        let versioned = rec.versioning != VersioningState::Unversioned;
        let Some((v, lock)) = load_version(&self.state, b, k, which, versioned).await? else {
            return Err(match which {
                Some(Some(_)) => Code::NoSuchVersion.into(),
                _ => self.missing_key(b).await,
            });
        };
        let version = versioned.then(|| version_name(v.version_id));
        let now = self.state.clock.now();
        match v.body {
            // Its time has come, and it is only not deleted yet. A version
            // that a lock keeps can still be read by its id.
            VersionBody::Data(d)
                if d.has_expired(now) && (which.is_none() || lock.permits_deletion(now, false)) =>
            {
                Err(self.missing_key(b).await)
            }
            VersionBody::Data(d) => Ok(Loaded {
                at: v.created_at,
                data: *d,
                version,
                lock,
            }),
            VersionBody::DeleteMarker => {
                let e = match which {
                    None => self.missing_key(b).await,
                    Some(_) => Code::MethodNotAllowed.into(),
                };
                if e.code == Code::AccessDenied {
                    return Err(e);
                }
                Err(e
                    .with("x-amz-delete-marker", "true")
                    .with("x-amz-version-id", version.unwrap_or_default()))
            }
        }
    }

    /// This request with other values for the conditions of policies.
    fn with_context(&self, context: Context) -> Call {
        Call {
            state: self.state.clone(),
            user: self.user.clone(),
            session_policy: self.session_policy.clone(),
            context,
            headers: HeaderMap::new(),
            query: Query::default(),
            signed: Signed::Unsigned,
            signer: self.signer.clone(),
            by: self.by,
            private: false,
            trace: self.trace.clone(),
        }
    }

    fn about_version(&self, id: Option<VersionId>) -> Call {
        let context = self.context.clone();
        self.with_context(context.with("s3:VersionId", version_name(id)))
    }

    fn listing(&self, prefix: &str, delimiter: Option<&str>, limit: usize) -> Call {
        let context = self.context.clone();
        let context = context
            .with("s3:prefix", prefix)
            .with("s3:delimiter", delimiter.unwrap_or_default())
            .with("s3:max-keys", limit.to_string());
        self.with_context(context)
    }

    /// Turn the body into a checked payload of at most `max` bytes.
    fn payload(&self, body: Body, max: u64) -> Outcome<Payload> {
        let num = |name: &str| {
            self.header(name)
                .map(|v| v.parse::<u64>().map_err(|_| Code::InvalidArgument))
                .transpose()
        };
        let mut chunked = None;
        let mut sha256 = None;
        match &self.signed {
            Signed::Sha256(d) => sha256 = Some(*d),
            Signed::Unsigned => {}
            Signed::SignedChunks { trailer } => {
                chunked = Some((self.signer.clone(), *trailer));
            }
            Signed::UnsignedChunksTrailer => chunked = Some((None, true)),
        }
        let len = match chunked {
            Some(_) => num("x-amz-decoded-content-length")?,
            None => num("content-length")?,
        }
        .ok_or(Code::MissingContentLength)?;
        if len > max {
            return Err(Code::EntityTooLarge.into());
        }
        let md5 = self
            .header("content-md5")
            .map(|v| checksum::parse_base64(ChecksumAlgorithm::Md5, v))
            .transpose()?;
        let mut want: Option<Checksum> = None;
        for a in checksum::S3_ALGORITHMS {
            if let Some(v) = checksum::header_name(a).and_then(|n| self.header(n)) {
                if want.is_some() {
                    return Err(Failure::new(
                        Code::InvalidRequest,
                        "expecting a single x-amz-checksum- header",
                    ));
                }
                want = Some(checksum::parse_base64(a, v)?);
            }
        }
        let mut algorithm = want.as_ref().map(|c| c.algorithm);
        if let Some(name) = self.header("x-amz-trailer") {
            let a = checksum::from_header_name(name.trim())
                .ok_or_else(|| unsupported(format!("trailer {name:?} is not supported")))?;
            if algorithm.is_some() || !matches!(chunked, Some((_, true))) {
                return Err(Code::InvalidRequest.into());
            }
            algorithm = Some(a);
        }
        let decoder = chunked.map(|(signer, trailer)| Decoder::new(signer, trailer, len));
        let verifier = Verifier::new(sha256, md5, algorithm, want);
        Ok(Payload::new(body, decoder, len, verifier))
    }

    /// Refuse headers whose effect is not implemented.
    fn refuse_unsupported_headers(&self) -> Outcome<()> {
        for name in self.headers.keys().map(HeaderName::as_str) {
            let refused = [
                "x-amz-server-side-encryption-",
                "x-amz-copy-source-server-side-encryption",
                "x-amz-grant-",
                "x-amz-website-redirect-location",
                "x-amz-write-offset-bytes",
            ]
            .iter()
            .any(|p| name.starts_with(p));
            let known = name.starts_with(CUSTOMER) || name.starts_with(COPY_CUSTOMER);
            if refused && !known {
                return Err(unsupported(format!("{name} is not implemented")));
            }
        }
        for (name, only) in [
            ("x-amz-server-side-encryption", "AES256"),
            ("x-amz-acl", "private"),
            ("x-amz-storage-class", "STANDARD"),
        ] {
            if self.header(name).is_some_and(|v| v != only) {
                return Err(unsupported(format!(
                    "{name} other than {only} is not implemented"
                )));
            }
        }
        Ok(())
    }

    /// The key the client sends for an object, checked for typing mistakes.
    fn customer_key(&self, prefix: &str) -> Outcome<Option<CustomerKey>> {
        let get = |n: &str| self.header(&format!("{prefix}{n}"));
        let (algorithm, key, md5) = (get("algorithm"), get("key"), get("key-md5"));
        if algorithm.or(key).or(md5).is_none() {
            return Ok(None);
        }
        let bad = |m: &str| Err(Failure::new(Code::InvalidArgument, m));
        if algorithm != Some("AES256") {
            return bad("the algorithm for a key of the client must be AES256");
        }
        let (Some(key), Some(md5)) = (key, md5) else {
            return bad("a key of the client needs its MD5 and the algorithm");
        };
        if !self.private {
            return Err(Failure::new(
                Code::InvalidRequest,
                "a key may only be sent over HTTPS",
            ));
        }
        let key = data_encoding::BASE64
            .decode(key.as_bytes())
            .map(Zeroizing::new);
        let key = key
            .ok()
            .and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok());
        let Some(key) = key.map(Zeroizing::new) else {
            return bad("a key of the client must have 256 bits, in base64");
        };
        let mut sum = checksum::Hasher::md5();
        sum.update(&*key);
        if checksum::to_base64(&sum.finish()) != md5 {
            return bad("the MD5 of the key does not match");
        }
        let md5 = md5.to_string();
        Ok(Some(CustomerKey { key, md5 }))
    }

    /// Content type, stored headers and user metadata of a new object.
    fn attributes(&self) -> Outcome<Attributes> {
        let mut a = Attributes {
            content_type: self.header("content-type").map(str::to_string),
            encrypt: self.headers.contains_key(ENCRYPTED),
            customer: self.customer_key(CUSTOMER)?,
            ..Attributes::default()
        };
        if a.customer.is_some() {
            if a.encrypt {
                return Err(Failure::new(
                    Code::InvalidArgument,
                    "an object has either a key of the server or one of the client",
                ));
            }
            a.encrypt = true;
        }
        for name in STORED_HEADERS {
            let Some(v) = self.header(name) else { continue };
            // aws-chunked describes the transfer, not the object.
            let v = v
                .split(',')
                .map(str::trim)
                .filter(|p| *name != "content-encoding" || *p != "aws-chunked")
                .collect::<Vec<_>>()
                .join(if *name == "content-encoding" {
                    ","
                } else {
                    ", "
                });
            if !v.is_empty() {
                a.headers.insert((*name).to_string(), v);
            }
        }
        if let Some(at) = self.expiry()? {
            a.headers.insert(EXPIRES_AT.into(), at);
        }
        let mut size = 0;
        for (k, v) in &self.headers {
            let Some(name) = k.as_str().strip_prefix("x-amz-meta-") else {
                continue;
            };
            let v = String::from_utf8(v.as_bytes().to_vec()).map_err(|_| Code::InvalidArgument)?;
            size += name.len() + v.len();
            a.user_metadata
                .entry(name.to_string())
                .and_modify(|old| {
                    old.push(',');
                    old.push_str(&v);
                })
                .or_insert(v);
        }
        if size > MAX_USER_METADATA {
            return Err(Code::MetadataTooLarge.into());
        }
        Ok(a)
    }

    /// When the object is to end, if the client says how long to keep it.
    fn expiry(&self) -> Outcome<Option<String>> {
        self.header(EXPIRES_IN)
            .map(|v| expiry(&self.state, v.parse().ok()))
            .transpose()
    }

    fn write_condition(&self) -> Outcome<Option<WriteCondition>> {
        match (self.header("if-none-match"), self.header("if-match")) {
            (None, None) => Ok(None),
            (Some("*"), None) => Ok(Some(WriteCondition::IfNoneMatch)),
            (None, Some(e)) if e != "*" => Ok(Some(WriteCondition::IfMatch(format!(
                "\"{}\"",
                e.trim().trim_matches('"')
            )))),
            _ => Err(unsupported(
                "only If-None-Match: * or If-Match: <etag> is supported on writes",
            )),
        }
    }

    /// Fail a doomed conditional write before its body is transferred. The
    /// commit checks the condition again, atomically.
    async fn check_early(
        &self,
        b: &BucketName,
        k: &ObjectKey,
        c: Option<&WriteCondition>,
    ) -> Outcome<()> {
        let Some(c) = c else { return Ok(()) };
        let etag = current(&self.state, b, k).await?.map(|(_, d)| d.etag);
        let holds = match c {
            WriteCondition::IfNoneMatch => etag.is_none(),
            WriteCondition::IfMatch(want) => etag.as_ref() == Some(want),
        };
        if holds {
            Ok(())
        } else {
            Err(Code::PreconditionFailed.into())
        }
    }

    fn upload_id(&self) -> Outcome<UploadId> {
        self.query
            .get("uploadId")
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Code::NoSuchUpload.into())
    }

    fn part_number(&self) -> Outcome<u32> {
        self.query
            .get("partNumber")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|n| (1..=10_000).contains(n))
            .ok_or_else(|| {
                Failure::new(
                    Code::InvalidArgument,
                    "partNumber must be between 1 and 10000",
                )
            })
    }

    /// `max-keys`, `max-parts`, `max-uploads`: capped at 1000.
    fn limit(&self, name: &str) -> Outcome<usize> {
        match self.query.get(name) {
            None | Some("") => Ok(1000),
            Some(v) => v.parse::<u32>().map(|n| n.min(1000) as usize).map_err(|_| {
                Failure::new(Code::InvalidArgument, format!("{name} must be a number"))
            }),
        }
    }

    /// Key encoder requested by `encoding-type`.
    fn encoder(&self) -> Outcome<fn(&str) -> String> {
        match self.query.get("encoding-type") {
            None | Some("") => Ok(str::to_string),
            Some("url") => Ok(|s| uri::encode(s.as_bytes(), true)),
            _ => Err(Failure::new(Code::InvalidArgument, "invalid encoding-type")),
        }
    }
}

const ENCRYPTED: &str = "x-amz-server-side-encryption";
const CUSTOMER: &str = "x-amz-server-side-encryption-customer-";
const COPY_CUSTOMER: &str = "x-amz-copy-source-server-side-encryption-customer-";

/// Standard headers stored with an object.
pub(crate) const STORED_HEADERS: &[&str] = &[
    "cache-control",
    "content-disposition",
    "content-encoding",
    "content-language",
    "expires",
];

pub(crate) async fn bucket(state: &AppState, b: &BucketName) -> Outcome<BucketRecord> {
    let name = b.clone();
    state
        .meta
        .read(move |v| v.bucket(&name))
        .await
        .map_err(meta_error)?
        .ok_or_else(|| Code::NoSuchBucket.into())
}

/// Request header: seconds to keep the object.
pub(crate) const EXPIRES_IN: &str = "x-noglobe-expires-in";
const MAX_KEEP: i64 = 3650 * 86_400;

/// The value of [`EXPIRES_AT`] for an object to be kept for `seconds`.
pub(crate) fn expiry(state: &AppState, seconds: Option<i64>) -> Outcome<String> {
    let seconds = seconds
        .filter(|s| (60..=MAX_KEEP).contains(s))
        .ok_or_else(|| {
            Failure::new(
                Code::InvalidArgument,
                "an object can be kept for 60 seconds at least and 3650 days at most",
            )
        })?;
    versions::require_same_version(state)?;
    let now = state.clock.now().0.div_euclid(1_000_000_000);
    Ok((now + seconds).to_string())
}

/// Current data of an object.
pub(crate) async fn current(
    state: &AppState,
    b: &BucketName,
    k: &ObjectKey,
) -> Outcome<Option<(Timestamp, ObjectData)>> {
    let (b, k, now) = (b.clone(), k.clone(), state.clock.now());
    let v = state
        .meta
        .read(move |v| v.object(&b, &k))
        .await
        .map_err(meta_error)?;
    Ok(v.and_then(|v| match v.body {
        VersionBody::Data(d) if d.has_expired(now) => None,
        VersionBody::Data(d) => Some((v.created_at, *d)),
        VersionBody::DeleteMarker => None,
    }))
}

// -------------------------------------------------------------- dispatch

/// Sub-resources this server knows but does not implement.
const UNSUPPORTED: &[&str] = &[
    "accelerate",
    "acl",
    "analytics",
    "intelligent-tiering",
    "inventory",
    "logging",
    "metrics",
    "ownershipControls",
    "requestPayment",
    "restore",
    "select",
    "torrent",
    "website",
];

async fn dispatch(state: &Arc<AppState>, req: Request, trace: &Arc<Trace>) -> Outcome {
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    let (parts, body) = req.into_parts();
    // A browser POST upload authorises itself with a signed policy in the form,
    // not a request signature, so it is handled before the usual auth. A bad
    // path falls through so the error order stays the same as before.
    if parts.method == Method::POST
        && parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.starts_with("multipart/form-data"))
        && let Ok(Target::Bucket(b)) = Target::parse(parts.uri.path())
    {
        return post_upload::handle(state, b, parts.headers, body, ip, trace).await;
    }
    let c = authenticate(state, &parts.method, &parts.uri, parts.headers, ip, trace).await?;
    let target = Target::parse(parts.uri.path())?;
    if let Some(q) = UNSUPPORTED.iter().find(|q| c.query.has(q)) {
        return Err(unsupported(format!(
            "the {q} sub-resource is not implemented"
        )));
    }
    c.refuse_unsupported_headers()?;
    let q = |name: &str| c.query.has(name);
    let method = parts.method.as_str();
    match (method, target) {
        ("GET", Target::Service) => list_buckets(&c).await,
        ("PUT", Target::Bucket(b)) if q("policy") => put_policy(&c, &b, body).await,
        ("PUT", Target::Bucket(b)) if q("versioning") => {
            versions::put_versioning(&c, &b, body).await
        }
        ("PUT", Target::Bucket(b)) if q("object-lock") => {
            versions::put_object_lock(&c, &b, body).await
        }
        ("PUT", Target::Bucket(b)) if q("encryption") => {
            versions::put_encryption(&c, &b, body).await
        }
        ("PUT", Target::Bucket(b)) if q("lifecycle") => versions::put_lifecycle(&c, &b, body).await,
        ("PUT", Target::Bucket(b)) if q("tagging") => tags::put_bucket_tags(&c, &b, body).await,
        ("GET", Target::Bucket(b)) if q("tagging") => tags::get_bucket_tags(&c, &b).await,
        ("DELETE", Target::Bucket(b)) if q("tagging") => {
            let (action, event) = ("PutBucketTagging", "s3.bucket.tags.delete");
            tags::remove(&c, &b, Setting::Tags, action, event).await
        }
        ("PUT", Target::Bucket(b)) if q("notification") => {
            forward::put_notification(&c, &b, body).await
        }
        ("GET", Target::Bucket(b)) if q("notification") => forward::get_notification(&c, &b).await,
        ("PUT", Target::Bucket(b)) if q("replication") => {
            forward::put_replication(&c, &b, body).await
        }
        ("GET", Target::Bucket(b)) if q("replication") => forward::get_replication(&c, &b).await,
        ("DELETE", Target::Bucket(b)) if q("replication") => {
            let (action, event) = (
                "PutReplicationConfiguration",
                "s3.bucket.replication.delete",
            );
            tags::remove(&c, &b, Setting::Replication, action, event).await
        }
        ("PUT", Target::Bucket(b)) if q("cors") => tags::put_cors(&c, &b, body).await,
        ("GET", Target::Bucket(b)) if q("cors") => tags::get_cors(&c, &b).await,
        ("DELETE", Target::Bucket(b)) if q("cors") => {
            let (action, event) = ("PutBucketCors", "s3.bucket.cors.delete");
            tags::remove(&c, &b, Setting::Cors, action, event).await
        }
        ("PUT", Target::Bucket(b)) if q("publicAccessBlock") => {
            tags::put_public_access_block(&c, &b, body).await
        }
        ("GET", Target::Bucket(b)) if q("publicAccessBlock") => {
            tags::get_public_access_block(&c, &b).await
        }
        ("DELETE", Target::Bucket(b)) if q("publicAccessBlock") => {
            let (action, event) = (
                "PutBucketPublicAccessBlock",
                "s3.bucket.public-access-block.delete",
            );
            tags::remove(&c, &b, Setting::PublicAccessBlock, action, event).await
        }
        ("GET", Target::Bucket(b)) if q("policyStatus") => tags::policy_status(&c, &b).await,
        ("PUT", Target::Bucket(b)) => create_bucket(&c, b, body).await,
        ("HEAD", Target::Bucket(b)) => {
            c.on_bucket(&b, "ListBucket").await?;
            Ok(([("x-amz-bucket-region", region(&c))], ()).into_response())
        }
        ("GET", Target::Bucket(b)) if q("location") => location(&c, &b).await,
        ("GET", Target::Bucket(b)) if q("versioning") => versions::get_versioning(&c, &b).await,
        ("GET", Target::Bucket(b)) if q("versions") => versions::list(&c, &b).await,
        ("GET", Target::Bucket(b)) if q("object-lock") => versions::get_object_lock(&c, &b).await,
        ("GET", Target::Bucket(b)) if q("lifecycle") => versions::get_lifecycle(&c, &b).await,
        ("GET", Target::Bucket(b)) if q("encryption") => versions::get_encryption(&c, &b).await,
        ("DELETE", Target::Bucket(b)) if q("encryption") => {
            versions::delete_encryption(&c, &b).await
        }
        ("DELETE", Target::Bucket(b)) if q("lifecycle") => versions::delete_lifecycle(&c, &b).await,
        ("GET", Target::Bucket(b)) if q("policy") => get_policy(&c, &b).await,
        ("GET", Target::Bucket(b)) if q("uploads") => list_uploads(&c, &b).await,
        ("GET", Target::Bucket(b)) => list_objects(&c, &b).await,
        ("DELETE", Target::Bucket(b)) if q("policy") => {
            c.on_bucket(&b, "DeleteBucketPolicy").await?;
            set_policy(state, &c.user.name, &b, None).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("DELETE", Target::Bucket(b)) => {
            c.on_bucket(&b, "DeleteBucket").await?;
            delete_bucket(state, &c.user.name, &b).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("POST", Target::Bucket(b)) if q("delete") => delete_objects(&c, &b, body).await,
        ("GET", Target::Object(b, k)) if q("tagging") => tags::get_object_tags(&c, &b, &k).await,
        ("PUT", Target::Object(b, k)) if q("tagging") => {
            tags::put_object_tags(&c, &b, &k, body).await
        }
        ("DELETE", Target::Object(b, k)) if q("tagging") => {
            tags::delete_object_tags(&c, &b, &k).await
        }
        ("GET", Target::Object(b, k)) if q("retention") => {
            versions::get_retention(&c, &b, &k).await
        }
        ("GET", Target::Object(b, k)) if q("legal-hold") => {
            versions::get_legal_hold(&c, &b, &k).await
        }
        ("PUT", Target::Object(b, k)) if q("retention") => {
            versions::put_retention(&c, &b, &k, body).await
        }
        ("PUT", Target::Object(b, k)) if q("legal-hold") => {
            versions::put_legal_hold(&c, &b, &k, body).await
        }
        ("GET" | "HEAD", Target::Object(b, k)) if q("uploadId") => list_parts(&c, &b, &k).await,
        ("GET", Target::Object(b, k)) if q("attributes") => get_object_attributes(&c, &b, &k).await,
        ("GET", Target::Object(b, k)) => get_object(&c, &b, &k, true).await,
        ("HEAD", Target::Object(b, k)) => get_object(&c, &b, &k, false).await,
        ("PUT", Target::Object(b, k)) if q("partNumber") || q("uploadId") => {
            upload_part(&c, &b, &k, body).await
        }
        ("PUT", Target::Object(b, k)) if c.headers.contains_key("x-amz-copy-source") => {
            copy_object(&c, &b, &k).await
        }
        ("PUT", Target::Object(b, k)) => put_object(&c, &b, &k, body).await,
        ("POST", Target::Object(b, k)) if q("uploads") => create_upload(&c, b, k).await,
        ("POST", Target::Object(b, k)) if q("uploadId") => complete_upload(&c, &b, &k, body).await,
        ("DELETE", Target::Object(b, k)) if q("uploadId") => {
            c.on_object(&b, &k, "AbortMultipartUpload").await?;
            abort_upload(state, b, k, c.upload_id()?).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("DELETE", Target::Object(b, k)) => {
            let done = delete_one(&c, &b, &k, c.version_id()?).await?;
            let mut r = StatusCode::NO_CONTENT.into_response();
            if let Some(v) = &done.version {
                put_header(r.headers_mut(), "x-amz-version-id", v);
            }
            if done.marker {
                put_header(r.headers_mut(), "x-amz-delete-marker", "true");
            }
            Ok(r)
        }
        ("POST", Target::Bucket(_)) => Err(unsupported("browser form uploads are not implemented")),
        _ => Err(Code::MethodNotAllowed.into()),
    }
}

fn xml_response(body: String) -> Response {
    ([(header::CONTENT_TYPE, "application/xml")], body).into_response()
}

fn region(c: &Call) -> String {
    c.state.config.s3.region.clone()
}

// --------------------------------------------------------------- buckets

async fn list_buckets(c: &Call) -> Outcome {
    let all = c
        .state
        .meta
        .read(|v| v.buckets())
        .await
        .map_err(meta_error)?;
    let mut shown = Vec::new();
    if c.may(None, "ListAllMyBuckets", "arn:noglobe:s3:::*")
        .await?
    {
        shown = all;
    } else {
        // Without the global permission, show what the caller can open.
        for b in all {
            if c.may(Some(&b.name), "ListBucket", &bucket_arn(&b.name))
                .await?
            {
                shown.push(b);
            }
        }
        if shown.is_empty() {
            return Err(Code::AccessDenied.into());
        }
    }
    let mut w = Writer::new("ListAllMyBucketsResult");
    owner(&mut w, "Owner");
    w.node("Buckets", |w| {
        for b in &shown {
            w.node("Bucket", |w| {
                w.leaf("Name", &b.name)
                    .leaf("CreationDate", xml::timestamp(b.created_at.0));
            });
        }
    });
    Ok(xml_response(w.finish()))
}

fn owner(w: &mut Writer, name: &'static str) {
    w.node(name, |w| {
        w.leaf("ID", "noglobe").leaf("DisplayName", "noglobe");
    });
}

async fn create_bucket(c: &Call, b: BucketName, body: Body) -> Outcome {
    c.require(None, "CreateBucket", &bucket_arn(&b)).await?;
    let locked = c
        .header("x-amz-bucket-object-lock-enabled")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let mut wanted = xml::NewBucket::default();
    // Clients may omit the length of an empty body.
    if c.header("content-length").is_some_and(|l| l != "0") {
        let doc = c.payload(body, 64 * 1024)?.collect(64 * 1024).await?;
        wanted = xml::create_bucket(&doc)?;
        if wanted.region.is_some_and(|l| l != region(c)) {
            return Err(Code::InvalidLocationConstraint.into());
        }
    }
    let tagged = !wanted.tags.is_empty();
    if tagged {
        c.require(None, "PutBucketTagging", &bucket_arn(&b)).await?;
        versions::require_same_version(&c.state)?;
    }
    let location = hosts::address(&c.state.config.s3.domains, &c.headers, &b, "");
    new_bucket(&c.state, &c.user.name, b.clone(), locked).await?;
    if tagged {
        tags::set_bucket_tags(c, &b, &wanted.tags).await?;
    }
    Ok(([(header::LOCATION, location)], ()).into_response())
}

/// `locked`: with object lock, and therefore versioning.
pub(crate) async fn new_bucket(
    state: &AppState,
    user: &str,
    name: BucketName,
    locked: bool,
) -> Outcome<()> {
    if locked {
        versions::create_locked(state, name.clone()).await?;
    } else {
        let cmd = Command::CreateBucket {
            name: name.clone(),
            created_at: state.clock.now(),
            default_policy: objects::default_policy(state),
        };
        commit(state, cmd).await?;
    }
    tracing::info!(target: "audit", event = "s3.bucket.create", user, bucket = %name, locked);
    Ok(())
}

pub(crate) async fn delete_bucket(state: &AppState, user: &str, name: &BucketName) -> Outcome<()> {
    commit(state, Command::DeleteBucket { name: name.clone() }).await?;
    tracing::info!(target: "audit", event = "s3.bucket.delete", user, bucket = %name);
    Ok(())
}

async fn location(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketLocation").await?;
    // S3 reports us-east-1 as an empty constraint.
    let r = region(c);
    let r = if r == "us-east-1" { String::new() } else { r };
    Ok(xml_response(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<LocationConstraint xmlns=\"{}\">{}</LocationConstraint>",
        xml::NAMESPACE,
        xml_escape(&r)
    )))
}

async fn get_policy(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketPolicy").await?;
    let name = b.clone();
    let doc = c
        .state
        .meta
        .read(move |v| v.bucket_policy(&name))
        .await
        .map_err(meta_error)?
        .ok_or(Code::NoSuchBucketPolicy)?;
    Ok(([(header::CONTENT_TYPE, "application/json")], doc).into_response())
}

async fn put_policy(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutBucketPolicy").await?;
    let doc = c.payload(body, 64 * 1024)?.collect(64 * 1024).await?;
    let doc = String::from_utf8(doc).map_err(|_| Code::MalformedPolicy)?;
    set_policy(&c.state, &c.user.name, b, Some(doc)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(crate) async fn set_policy(
    state: &AppState,
    user: &str,
    b: &BucketName,
    document: Option<String>,
) -> Outcome<()> {
    let event = if document.is_some() {
        "s3.bucket.policy.put"
    } else {
        "s3.bucket.policy.delete"
    };
    let cmd = Command::SetBucketPolicy {
        bucket: b.clone(),
        document,
    };
    commit(state, cmd).await?;
    tracing::info!(target: "audit", event, user, bucket = %b);
    Ok(())
}

async fn list_objects(c: &Call, b: &BucketName) -> Outcome {
    let v2 = c.query.get("list-type") == Some("2");
    let arg = |n: &str| c.query.get(n).filter(|v| !v.is_empty()).map(str::to_string);
    let prefix = c.query.get("prefix").unwrap_or("").to_string();
    let delimiter = arg("delimiter");
    let limit = c.limit("max-keys")?;
    let encode = c.encoder()?;
    c.listing(&prefix, delimiter.as_deref(), limit)
        .on_bucket(b, "ListBucket")
        .await?;
    let token = arg("continuation-token");
    let after = if v2 {
        match &token {
            Some(t) => Some(
                data_encoding::BASE64URL
                    .decode(t.as_bytes())
                    .ok()
                    .and_then(|t| String::from_utf8(t).ok())
                    .ok_or_else(|| {
                        Failure::new(Code::InvalidArgument, "the continuation token is not valid")
                    })?,
            ),
            None => arg("start-after"),
        }
    } else {
        arg("marker")
    };
    let page = {
        let (b, p, d, a) = (b.clone(), prefix.clone(), delimiter.clone(), after.clone());
        c.state
            .meta
            .read(move |v| {
                if limit == 0 {
                    return Ok(Default::default());
                }
                v.list_page(&b, &p, d.as_deref(), a.as_deref(), limit)
            })
            .await
            .map_err(meta_error)?
    };
    let next = page
        .entries
        .last()
        .filter(|_| page.truncated)
        .map(|e| e.name().to_string());
    let with_owner = !v2 || c.query.get("fetch-owner") == Some("true");

    let mut w = Writer::new("ListBucketResult");
    w.leaf("Name", b).leaf("Prefix", encode(&prefix));
    if let Some(d) = &delimiter {
        w.leaf("Delimiter", encode(d));
    }
    if c.query.get("encoding-type") == Some("url") {
        w.leaf("EncodingType", "url");
    }
    w.leaf("MaxKeys", limit).leaf("IsTruncated", page.truncated);
    if v2 {
        w.leaf("KeyCount", page.entries.len());
        if let Some(t) = &token {
            w.leaf("ContinuationToken", t);
        }
        if let Some(s) = arg("start-after") {
            w.leaf("StartAfter", encode(&s));
        }
        if let Some(n) = &next {
            w.leaf(
                "NextContinuationToken",
                data_encoding::BASE64URL.encode(n.as_bytes()),
            );
        }
    } else {
        w.leaf("Marker", encode(after.as_deref().unwrap_or("")));
        if let Some(n) = next.as_ref().filter(|_| delimiter.is_some()) {
            w.leaf("NextMarker", encode(n));
        }
    }
    for e in &page.entries {
        match e {
            ListEntry::Prefix(p) => {
                w.node("CommonPrefixes", |w| {
                    w.leaf("Prefix", encode(p));
                });
            }
            ListEntry::Object(o) => {
                let VersionBody::Data(d) = &o.version.body else {
                    continue;
                };
                w.node("Contents", |w| {
                    w.leaf("Key", encode(o.key.as_str()))
                        .leaf("LastModified", xml::timestamp(o.version.created_at.0))
                        .leaf("ETag", &d.etag)
                        .leaf("Size", d.size())
                        .leaf("StorageClass", "STANDARD");
                    if with_owner {
                        owner(w, "Owner");
                    }
                });
            }
        }
    }
    Ok(xml_response(w.finish()))
}

async fn delete_objects(c: &Call, b: &BucketName, body: Body) -> Outcome {
    let payload = c.payload(body, MAX_DOCUMENT)?;
    let doc = payload.collect(MAX_DOCUMENT).await?;
    let req = xml::delete_objects(&doc)?;
    let mut results = Vec::with_capacity(req.objects.len());
    for (key, version) in req.objects {
        let r = async {
            let k = uri::object_key(&key)?;
            let which = version.as_deref().map(parse_version).transpose()?;
            delete_one(c, b, &k, which).await
        }
        .await;
        // A missing bucket or a failing server is about the whole request.
        if let Err(e) = &r
            && matches!(e.code, Code::NoSuchBucket | Code::SlowDown)
        {
            return Err(e.clone());
        }
        results.push((key, version, r));
    }
    let mut w = Writer::new("DeleteResult");
    for (key, version, r) in &results {
        match r {
            Ok(_) if req.quiet => {}
            Ok(done) => {
                w.node("Deleted", |w| {
                    w.leaf("Key", key);
                    if let Some(v) = version {
                        w.leaf("VersionId", v);
                    }
                    if let Some(v) = done.version.as_ref().filter(|_| done.marker) {
                        w.leaf("DeleteMarker", true)
                            .leaf("DeleteMarkerVersionId", v);
                    }
                });
            }
            Err(e) => {
                w.node("Error", |w| {
                    w.leaf("Key", key);
                    if let Some(v) = version {
                        w.leaf("VersionId", v);
                    }
                    w.leaf("Code", e.code.as_str()).leaf("Message", &e.message);
                });
            }
        }
    }
    Ok(xml_response(w.finish()))
}

// --------------------------------------------------------------- objects

/// What a deletion did, in a bucket with versioning.
#[derive(Debug, Default)]
pub(crate) struct Deleted {
    /// The delete marker that was added, or the version that was removed.
    pub version: Option<String>,
    /// Is `version` a delete marker?
    pub marker: bool,
}

/// Delete a key (`which` is `None`), or one version of it for good.
async fn delete_one(
    c: &Call,
    b: &BucketName,
    k: &ObjectKey,
    which: Option<Option<VersionId>>,
) -> Outcome<Deleted> {
    let Some(id) = which else {
        c.on_object(b, k, "DeleteObject").await?;
        if c.is_replica() {
            let arn = object_arn(b, k.as_str());
            c.require(Some(b), "ReplicateDelete", &arn).await?;
        }
        return delete_object(&c.state, &c.user.name, (b, k), c.is_replica()).await;
    };
    c.about_version(id)
        .on_object(b, k, "DeleteObjectVersion")
        .await?;
    let bypass = c.bypass(b, k.as_str()).await?;
    delete_version(&c.state, &c.user.name, (b, k, id), bypass).await
}

pub(crate) async fn delete_object(
    state: &AppState,
    user: &str,
    (b, k): (&BucketName, &ObjectKey),
    replica: bool,
) -> Outcome<Deleted> {
    let mut cmd = Command::DeleteObject {
        bucket: b.clone(),
        key: k.clone(),
        at: state.clock.now(),
    };
    if replica {
        versions::require_same_version(state)?;
        cmd = Command::Quiet(Box::new(cmd));
    }
    let done = commit(state, cmd).await?;
    tracing::info!(target: "audit", event = "s3.object.delete", user, bucket = %b, key = k.as_str());
    Ok(match done {
        noglobe_meta::Outcome::MarkerCreated { version } => Deleted {
            version: Some(version_name(version)),
            marker: true,
        },
        _ => Deleted::default(),
    })
}

/// Make a copy of an old version, which becomes the current one.
pub(crate) async fn restore_version(
    state: &Arc<AppState>,
    user: &str,
    b: &BucketName,
    k: &ObjectKey,
    id: Option<VersionId>,
) -> Outcome<()> {
    let rec = bucket(state, b).await?;
    let found = load_version(state, b, k, Some(id), false).await?;
    let Some(VersionBody::Data(d)) = found.map(|(v, _)| v.body) else {
        return Err(Code::NoSuchVersion.into());
    };
    if d.size() > MAX_PUT {
        return Err(Failure::new(
            Code::InvalidRequest,
            "versions over 5 GiB must be copied with an S3 client",
        ));
    }
    let mut headers = d.headers.clone();
    headers.remove(SEALED_KEY);
    headers.remove(REPLICA);
    // Restored to stay.
    headers.remove(EXPIRES_AT);
    mark_copy(state, &mut headers);
    let attributes = Attributes {
        content_type: d.content_type.clone(),
        user_metadata: d.user_metadata.clone(),
        headers,
        encrypt: d.is_encrypted() || versions::encryption(state, b).await?,
        customer: None,
    };
    let reader = ObjectReader::new(state.clone(), &d, None, 0, d.size())?;
    let source = Source::Copy(Box::new(reader));
    objects::put(state.clone(), rec, k.clone(), attributes, None, source).await?;
    let version = version_name(id);
    tracing::info!(target: "audit", event = "s3.object.version.restore", user, bucket = %b, key = k.as_str(), version);
    Ok(())
}

pub(crate) async fn delete_version(
    state: &AppState,
    user: &str,
    (b, k, id): (&BucketName, &ObjectKey, Option<VersionId>),
    bypass: bool,
) -> Outcome<Deleted> {
    let cmd = Command::DeleteVersion {
        bucket: b.clone(),
        key: k.clone(),
        version: id,
        bypass,
        at: state.clock.now(),
    };
    let done = commit(state, cmd).await?;
    let version = version_name(id);
    tracing::info!(target: "audit", event = "s3.object.version.delete", user, bucket = %b, key = k.as_str(), version, bypass);
    let marker = matches!(
        done,
        noglobe_meta::Outcome::DeletedVersion { marker: true, .. }
    );
    Ok(Deleted {
        version: Some(version),
        marker,
    })
}

/// `customer` is the MD5 of a key of the client.
fn encryption_header(h: &mut HeaderMap, encrypted: bool, customer: Option<&str>) {
    if let Some(md5) = customer {
        put_header(h, &format!("{CUSTOMER}algorithm"), "AES256");
        put_header(h, &format!("{CUSTOMER}key-md5"), md5);
    } else if encrypted {
        put_header(h, ENCRYPTED, "AES256");
    }
}

fn version_header(r: &mut Response, version: Option<Option<VersionId>>) {
    if let Some(v) = version {
        put_header(r.headers_mut(), "x-amz-version-id", &version_name(v));
    }
}

fn etag_response(w: &objects::Written) -> Response {
    let mut r = StatusCode::OK.into_response();
    put_header(r.headers_mut(), "etag", &w.etag);
    version_header(&mut r, w.version);
    encryption_header(r.headers_mut(), w.encrypted, w.customer.as_deref());
    if let Some(c) = &w.checksum
        && let Some(n) = checksum::header_name(c.algorithm)
    {
        put_header(r.headers_mut(), n, &checksum::to_base64(c));
    }
    r
}

pub(crate) fn put_header(h: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(n), Ok(v)) = (
        HeaderName::try_from(name),
        HeaderValue::from_bytes(value.as_bytes()),
    ) {
        h.insert(n, v);
    }
}

async fn put_object(c: &Call, b: &BucketName, k: &ObjectKey, body: Body) -> Outcome {
    let rec = c.on_object(b, k, "PutObject").await?;
    let condition = c.write_condition()?;
    let mut attributes = c.attributes()?;
    c.lock_settings(b, k, &mut attributes.headers).await?;
    attributes.encrypt |= versions::encryption(&c.state, b).await?;
    let payload = c.payload(body, MAX_PUT)?;
    c.check_early(b, k, condition.as_ref()).await?;
    let source = Source::Client(Box::new(payload));
    let ends = attributes.headers.get(EXPIRES_AT).cloned();
    let w = objects::put(
        c.state.clone(),
        rec,
        k.clone(),
        attributes,
        condition,
        source,
    )
    .await?;
    let mut r = etag_response(&w);
    if let Some(at) = ends {
        expiry_headers(r.headers_mut(), &at);
    }
    Ok(r)
}

/// When the object ends: in seconds, and as S3 says it.
fn expiry_headers(h: &mut HeaderMap, at: &str) {
    put_header(h, EXPIRES_AT, at);
    let seconds = at.parse::<i64>().unwrap_or(0);
    let date = Timestamp(seconds.saturating_mul(1_000_000_000)).as_system_time();
    let date = httpdate::fmt_http_date(date);
    let value = format!("expiry-date=\"{date}\", rule-id=\"object\"");
    put_header(h, "x-amz-expiration", &value);
}

/// Descriptive headers of an object, shared by S3 and console downloads.
pub(crate) fn object_headers(h: &mut HeaderMap, at: Timestamp, d: &ObjectData) {
    let ct = d.content_type.as_deref().unwrap_or("binary/octet-stream");
    put_header(h, "content-type", ct);
    for (k, v) in &d.headers {
        match k.as_str() {
            SEALED_KEY | CUSTOMER_KEY => {}
            EXPIRES_AT => expiry_headers(h, v),
            // Has a permission of its own.
            TAGGING => {}
            _ => put_header(h, k, v),
        }
    }
    let customer = d.headers.get(CUSTOMER_KEY).map(String::as_str);
    encryption_header(h, d.is_encrypted(), customer);
    for (k, v) in &d.user_metadata {
        put_header(h, &format!("x-amz-meta-{k}"), v);
    }
    put_header(h, "etag", &d.etag);
    put_header(
        h,
        "last-modified",
        &httpdate::fmt_http_date(at.as_system_time()),
    );
    put_header(h, "accept-ranges", "bytes");
    // See the module documentation: uploaded content is never trusted.
    put_header(h, "content-security-policy", "sandbox");
    put_header(h, "x-content-type-options", "nosniff");
}

/// GetObjectAttributes: the metadata named in `x-amz-object-attributes`, as
/// XML and without the body. Needs the same `s3:GetObject` as a read.
async fn get_object_attributes(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome {
    let want = c
        .header("x-amz-object-attributes")
        .map(str::to_string)
        .unwrap_or_default();
    if want.trim().is_empty() {
        return Err(Failure::new(
            Code::InvalidRequest,
            "the x-amz-object-attributes header is required",
        ));
    }
    let wants = |a: &str| want.split(',').any(|w| w.trim().eq_ignore_ascii_case(a));
    let Loaded {
        at,
        data: d,
        version,
        ..
    } = c.load(b, k, c.version_id()?).await?;
    let mut w = Writer::new("GetObjectAttributes");
    if wants("ETag") {
        w.leaf("ETag", d.etag.trim_matches('"'));
    }
    if wants("Checksum") && !d.checksums.is_empty() {
        w.node("Checksum", |w| {
            for sum in &d.checksums {
                if let Some(name) = checksum::xml_name(sum.algorithm) {
                    w.leaf(name, checksum::to_base64(sum));
                }
            }
        });
    }
    if wants("ObjectParts") {
        let parts = d.manifest.parts.len();
        w.node("ObjectParts", |w| {
            w.leaf("TotalPartsCount", parts);
        });
    }
    if wants("StorageClass") {
        w.leaf("StorageClass", "STANDARD");
    }
    if wants("ObjectSize") {
        w.leaf("ObjectSize", d.size());
    }
    let mut resp = xml_response(w.finish());
    let h = resp.headers_mut();
    put_header(
        h,
        "last-modified",
        &httpdate::fmt_http_date(at.as_system_time()),
    );
    if let Some(v) = &version {
        put_header(h, "x-amz-version-id", v);
    }
    Ok(resp)
}

async fn get_object(c: &Call, b: &BucketName, k: &ObjectKey, with_body: bool) -> Outcome {
    if c.query.has("partNumber") {
        return Err(unsupported("reading a single part is not implemented"));
    }
    let Loaded {
        at,
        data: d,
        version,
        lock,
    } = c.load(b, k, c.version_id()?).await?;
    let customer = c.customer_key(CUSTOMER)?;
    let keys = &c.state.identity.master_keys;
    DataKey::of(keys, customer.as_ref(), d.manifest.object_id, &d.headers)?;
    let conditions = Conditions {
        if_match: c.header("if-match"),
        if_none_match: c.header("if-none-match"),
        if_modified_since: c.header("if-modified-since"),
        if_unmodified_since: c.header("if-unmodified-since"),
    };
    let size = d.size();
    let mut resp = StatusCode::OK.into_response();
    object_headers(resp.headers_mut(), at, &d);
    if let Some(v) = &version {
        put_header(resp.headers_mut(), "x-amz-version-id", v);
    }
    versions::lock_headers(c, b, k, &lock, &mut resp).await?;
    c.tag_count(b, k, &d, resp.headers_mut()).await?;
    if let Err(e) = conditions.check(&d.etag, at.as_system_time()) {
        if e.code != Code::NotModified {
            return Err(e);
        }
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        resp.headers_mut().remove(header::CONTENT_TYPE);
        return Ok(resp);
    }
    // If-Range: a changed object is sent whole instead of a stale range.
    let current = c
        .header("if-range")
        .is_none_or(|v| v == d.etag || etag_matches(v, &d.etag));
    let range = match c.header("range").filter(|_| current) {
        Some(r) => parse_range(r, size)?,
        None => None,
    };
    let h = resp.headers_mut();
    if range.is_none() && c.header("x-amz-checksum-mode") == Some("ENABLED") {
        for sum in &d.checksums {
            if let Some(n) = checksum::header_name(sum.algorithm) {
                put_header(h, n, &checksum::to_base64(sum));
            }
        }
    }
    for (q, name) in [
        ("response-content-type", "content-type"),
        ("response-content-language", "content-language"),
        ("response-expires", "expires"),
        ("response-cache-control", "cache-control"),
        ("response-content-disposition", "content-disposition"),
        ("response-content-encoding", "content-encoding"),
    ] {
        if let Some(v) = c.query.get(q) {
            put_header(h, name, v);
        }
    }
    if c.by != By::Signature || c.query.has(PRESIGNED) {
        for_visitors(c.by, k, &d, h);
    }
    let ByteRange { start, len } = apply_range(&mut resp, range, size);
    if with_body {
        let reader = ObjectReader::new(c.state.clone(), &d, customer.as_ref(), start, len)?;
        *resp.body_mut() = reader.into_body().await?;
    }
    Ok(resp)
}

/// People open these in a browser.
fn for_visitors(by: By, k: &ObjectKey, d: &ObjectData, h: &mut HeaderMap) {
    if by != By::Everybody {
        // The end of a link should be the end, also for caches and searches.
        if by == By::Link || !h.contains_key(header::CACHE_CONTROL) {
            put_header(h, "cache-control", "private, no-cache");
        }
        put_header(h, "x-robots-tag", "noindex");
        put_header(h, "referrer-policy", "no-referrer");
    }
    let unknown = matches!(
        d.content_type.as_deref(),
        None | Some("" | "application/octet-stream" | "binary/octet-stream")
    );
    if unknown && let Some(p) = crate::preview::of(k.as_str(), d) {
        put_header(h, "content-type", p.mime);
    }
    if h.get(header::CONTENT_TYPE)
        .is_some_and(|t| t == "application/pdf")
    {
        // The browser's viewer refuses to run in a sandbox and isolates the
        // document itself.
        let csp = "script-src 'none'; frame-ancestors 'none'";
        put_header(h, "content-security-policy", csp);
    }
}

/// The query parameter that makes an address a presigned one.
const PRESIGNED: &str = "X-Amz-Signature";

/// Is this an address, with or without a signature, opened in a browser?
fn is_visitor(method: &Method, headers: &HeaderMap) -> bool {
    method == Method::GET
        && !headers.contains_key(header::AUTHORIZATION)
        && headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("text/html"))
}

/// Why a visitor sees nothing, as a page instead of XML.
fn visitor_page(e: &Failure, shared: bool) -> Option<Response> {
    let (title, text) = match e.code {
        Code::NoSuchKey => (
            "There is nothing here",
            "The file was deleted or renamed, or its time is over.",
        ),
        Code::AccessDenied
        | Code::AuthorizationQueryParametersError
        | Code::ExpiredToken
        | Code::InvalidAccessKeyId
        | Code::SignatureDoesNotMatch
            if shared =>
        {
            (
                "This link does not work any more",
                "It has ended, or a part of it is missing. Ask whoever sent it for a new one.",
            )
        }
        Code::AccessDenied => (
            "This file is not public",
            "Ask its owner for a link that lets you open it.",
        ),
        _ => return None,
    };
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\"><meta name=\"robots\" content=\"noindex\">\
         <title>{title}</title><style>:root{{color-scheme:light dark}}\
         body{{font:16px/1.5 system-ui,sans-serif;margin:0;min-height:100vh;display:grid;place-content:center;\
         text-align:center;padding:24px;background:light-dark(#F4F6F9,#0A0C0F);color:light-dark(#11161F,#EAEFF5)}}\
         h1{{font-size:22px;margin:0 0 8px}}p{{margin:0;opacity:.75}}</style><h1>{title}</h1><p>{text}</p></html>"
    );
    let mut r = (status(e), axum::response::Html(page)).into_response();
    let csp = "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'";
    put_header(r.headers_mut(), "content-security-policy", csp);
    put_header(r.headers_mut(), "x-content-type-options", "nosniff");
    put_header(r.headers_mut(), "cache-control", "no-store");
    Some(r)
}

/// Length, status and `Content-Range` of a full or partial answer.
pub(crate) fn apply_range(resp: &mut Response, range: Option<ByteRange>, size: u64) -> ByteRange {
    let r = range.unwrap_or(ByteRange {
        start: 0,
        len: size,
    });
    put_header(resp.headers_mut(), "content-length", &r.len.to_string());
    if range.is_some() {
        let v = format!("bytes {}-{}/{size}", r.start, r.start + r.len - 1);
        put_header(resp.headers_mut(), "content-range", &v);
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    r
}

struct CopySource {
    bucket: BucketName,
    key: ObjectKey,
    /// Did the client name a version?
    by_version: bool,
    version: Option<String>,
    data: ObjectData,
    customer: Option<CustomerKey>,
}

/// The object named by `x-amz-copy-source`, its conditions checked.
async fn copy_source(c: &Call) -> Outcome<CopySource> {
    let v = c.header("x-amz-copy-source").ok_or(Code::InvalidArgument)?;
    let (bucket, key, id) = uri::copy_source(v)?;
    let which = id.as_deref().map(parse_version).transpose()?;
    let o = c.load(&bucket, &key, which).await?;
    let conditions = Conditions {
        if_match: c.header("x-amz-copy-source-if-match"),
        if_none_match: c.header("x-amz-copy-source-if-none-match"),
        if_modified_since: c.header("x-amz-copy-source-if-modified-since"),
        if_unmodified_since: c.header("x-amz-copy-source-if-unmodified-since"),
    };
    conditions
        .check(&o.data.etag, o.at.as_system_time())
        .map_err(|_| Failure::from(Code::PreconditionFailed))?;
    Ok(CopySource {
        bucket,
        key,
        by_version: which.is_some(),
        version: o.version,
        data: o.data,
        customer: c.customer_key(COPY_CUSTOMER)?,
    })
}

async fn copy_object(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome {
    let rec = c.on_object(b, k, "PutObject").await?;
    let condition = c.write_condition()?;
    let replace = match c.header("x-amz-metadata-directive") {
        None | Some("COPY") => false,
        Some("REPLACE") => true,
        Some(_) => {
            return Err(Failure::new(
                Code::InvalidArgument,
                "unknown metadata directive",
            ));
        }
    };
    let new_tags = match c.header("x-amz-tagging-directive") {
        None | Some("COPY") => false,
        Some("REPLACE") => true,
        Some(_) => {
            return Err(Failure::new(
                Code::InvalidArgument,
                "unknown tagging directive",
            ));
        }
    };
    let from = copy_source(c).await?;
    let d = from.data;
    // Copying an old version onto its key is how it is restored.
    if (&from.bucket, &from.key) == (b, k) && !replace && !new_tags && !from.by_version {
        return Err(Failure::new(
            Code::InvalidRequest,
            "copying an object onto itself requires x-amz-metadata-directive: REPLACE",
        ));
    }
    if d.size() > MAX_PUT {
        return Err(Failure::new(
            Code::InvalidRequest,
            "objects over 5 GiB must be copied with a multipart upload",
        ));
    }
    c.check_early(b, k, condition.as_ref()).await?;
    let mut attributes = if replace {
        c.attributes()?
    } else {
        Attributes {
            content_type: d.content_type.clone(),
            user_metadata: d.user_metadata.clone(),
            headers: d.headers.clone(),
            encrypt: c.headers.contains_key(ENCRYPTED),
            customer: None,
        }
    };
    attributes.customer = c.customer_key(CUSTOMER)?;
    attributes.encrypt |= attributes.customer.is_some();
    attributes.headers.remove(CUSTOMER_KEY);
    // The copy gets a key of its own, and is not less protected.
    attributes.headers.remove(SEALED_KEY);
    attributes.encrypt |= d.is_encrypted() || versions::encryption(&c.state, b).await?;
    attributes.headers.remove(REPLICA);
    attributes.headers.remove(TAGGING);
    // How long the copy stays is said for the copy.
    attributes.headers.remove(EXPIRES_AT);
    if let Some(at) = c.expiry()? {
        attributes.headers.insert(EXPIRES_AT.into(), at);
    }
    c.lock_settings(b, k, &mut attributes.headers).await?;
    if !new_tags {
        attributes.headers.remove(TAGGING);
        if let Some(t) = d.headers.get(TAGGING) {
            let arn = object_arn(&from.bucket, from.key.as_str());
            c.require(Some(&from.bucket), "GetObjectTagging", &arn)
                .await?;
            let arn = object_arn(b, k.as_str());
            c.require(Some(b), "PutObjectTagging", &arn).await?;
            attributes.headers.insert(TAGGING.into(), t.clone());
        }
    }
    mark_copy(&c.state, &mut attributes.headers);
    let reader = ObjectReader::new(c.state.clone(), &d, from.customer.as_ref(), 0, d.size())?;
    let source = Source::Copy(Box::new(reader));
    let w = objects::put(
        c.state.clone(),
        rec,
        k.clone(),
        attributes,
        condition,
        source,
    )
    .await?;
    Ok(copy_result("CopyObjectResult", &w, from.version))
}

/// Say in events that the object is a copy.
pub(crate) fn mark_copy(state: &AppState, headers: &mut BTreeMap<String, String>) {
    // Nodes of an older version would store the mark.
    if versions::require_same_version(state).is_ok() {
        headers.insert(COPIED.into(), "1".into());
    }
}

fn copy_result(root: &'static str, written: &objects::Written, from: Option<String>) -> Response {
    let mut w = Writer::new(root);
    w.leaf("LastModified", xml::timestamp(written.at.0))
        .leaf("ETag", &written.etag);
    let mut r = xml_response(w.finish());
    version_header(&mut r, written.version);
    encryption_header(
        r.headers_mut(),
        written.encrypted,
        written.customer.as_deref(),
    );
    if let Some(v) = from {
        put_header(r.headers_mut(), "x-amz-copy-source-version-id", &v);
    }
    r
}

// ------------------------------------------------------------- multipart

async fn create_upload(c: &Call, b: BucketName, k: ObjectKey) -> Outcome {
    let rec = c.on_object(&b, &k, "PutObject").await?;
    if c.header("x-amz-checksum-type") == Some("FULL_OBJECT") {
        return Err(unsupported(
            "full-object checksums of multipart uploads are not implemented",
        ));
    }
    let mut a = c.attributes()?;
    c.lock_settings(&b, &k, &mut a.headers).await?;
    let customer = a.customer.clone();
    let (upload_id, encrypt) = begin_upload(&c.state, &rec, (b.clone(), k.clone()), a).await?;
    let mut w = Writer::new("InitiateMultipartUploadResult");
    w.leaf("Bucket", &b)
        .leaf("Key", k.as_str())
        .leaf("UploadId", upload_id);
    let mut r = xml_response(w.finish());
    let md5 = customer.as_ref().map(|c| &*c.md5);
    encryption_header(r.headers_mut(), encrypt, md5);
    Ok(r)
}

/// Returns the id, and whether the object will be encrypted.
pub(crate) async fn begin_upload(
    state: &AppState,
    rec: &BucketRecord,
    (b, k): (BucketName, ObjectKey),
    mut a: Attributes,
) -> Outcome<(UploadId, bool)> {
    let upload_id = UploadId::generate();
    let customer = a.customer.take();
    let encrypt = a.encrypt || versions::encryption(state, &b).await?;
    if encrypt {
        let object_id = MultipartUpload::object_id(upload_id);
        objects::create_key(state, customer.as_ref(), object_id, &mut a.headers)?;
    }
    let upload = MultipartUpload {
        upload_id,
        bucket: b,
        key: k,
        initiated_at: state.clock.now(),
        // Parts are large, all but the last at least 5 MiB.
        policy: objects::policy_for(state, rec.default_policy, u64::MAX),
        content_type: a.content_type,
        user_metadata: a.user_metadata,
        headers: a.headers,
    };
    let upload = Box::new(upload);
    commit(state, Command::CreateUpload { upload }).await?;
    Ok((upload_id, encrypt))
}

async fn upload_part(c: &Call, b: &BucketName, k: &ObjectKey, body: Body) -> Outcome {
    c.on_object(b, k, "PutObject").await?;
    let n = c.part_number()?;
    let up = objects::upload(&c.state, b, k, c.upload_id()?).await?;
    let own = c.customer_key(CUSTOMER)?;
    if !c.headers.contains_key("x-amz-copy-source") {
        let source = Source::Client(Box::new(c.payload(body, MAX_PUT)?));
        let w = objects::put_part(c.state.clone(), up, n, own, source).await?;
        return Ok(etag_response(&w));
    }
    let from = copy_source(c).await?;
    let d = from.data;
    let size = d.size();
    let r = match c.header("x-amz-copy-source-range") {
        Some(r) => parse_range(r, size)?.ok_or(Code::InvalidArgument)?,
        None => ByteRange {
            start: 0,
            len: size,
        },
    };
    if r.len > MAX_PUT {
        return Err(Code::EntityTooLarge.into());
    }
    let reader = ObjectReader::new(c.state.clone(), &d, from.customer.as_ref(), r.start, r.len)?;
    let source = Source::Copy(Box::new(reader));
    let w = objects::put_part(c.state.clone(), up, n, own, source).await?;
    Ok(copy_result("CopyPartResult", &w, from.version))
}

async fn complete_upload(c: &Call, b: &BucketName, k: &ObjectKey, body: Body) -> Outcome {
    c.on_object(b, k, "PutObject").await?;
    let upload_id = c.upload_id()?;
    let condition = c.write_condition()?;
    // The headers describe the finished object here, not this document.
    if let Some(n) = checksum::S3_ALGORITHMS
        .iter()
        .filter_map(|a| checksum::header_name(*a))
        .find(|n| c.headers.contains_key(*n))
    {
        return Err(unsupported(format!(
            "{n} on CompleteMultipartUpload is not implemented"
        )));
    }
    let doc = c.payload(body, MAX_DOCUMENT)?.collect(MAX_DOCUMENT).await?;
    let listed = xml::complete_multipart(&doc)?;
    if listed.iter().any(|p| p.checksum.is_some()) {
        let (kb, kk) = (b.clone(), k.clone());
        let have: BTreeMap<u32, Option<Checksum>> = c
            .state
            .meta
            .read(move |v| v.upload_parts(&kb, &kk, upload_id, 0, 10_000))
            .await
            .map_err(meta_error)?
            .into_iter()
            .map(|p| (p.manifest.part_number, p.checksum))
            .collect();
        // Parts that are gone are judged by the commit below (the request
        // may be a repetition of a completed one).
        let differs = |p: &xml::ListedPart| match (&p.checksum, have.get(&p.number)) {
            (Some(want), Some(Some(got))) => want != got,
            _ => false,
        };
        if listed.iter().any(differs) {
            return Err(Code::InvalidPart.into());
        }
    }
    let parts = listed.into_iter().map(|p| (p.number, p.md5)).collect();
    let (etag, done) = finish_upload(&c.state, (b, k, upload_id), parts, condition).await?;
    let mut w = Writer::new("CompleteMultipartUploadResult");
    let key = uri::encode(k.as_str().as_bytes(), true);
    w.leaf(
        "Location",
        hosts::address(&c.state.config.s3.domains, &c.headers, b, &key),
    )
    .leaf("Bucket", b)
    .leaf("Key", k.as_str())
    .leaf("ETag", &etag);
    let mut r = xml_response(w.finish());
    version_header(&mut r, objects::new_version(&done));
    Ok(r)
}

/// Largest object that versions before 0.4 accept.
const MAX_BEFORE: u64 = 5 * 1024 * 1024 * 1024 * 1024;

/// Make an object of the parts. Returns its `ETag`.
pub(crate) async fn finish_upload(
    state: &AppState,
    (b, k, upload_id): (&BucketName, &ObjectKey, UploadId),
    parts: Vec<(u32, Checksum)>,
    condition: Option<WriteCondition>,
) -> Outcome<(String, noglobe_meta::Outcome)> {
    // All nodes must decide alike, whatever their version.
    if parts.len() as u64 > MAX_BEFORE / MAX_PUT {
        let (kb, kk) = (b.clone(), k.clone());
        let have = state
            .meta
            .read(move |v| v.upload_parts(&kb, &kk, upload_id, 0, 10_000))
            .await
            .map_err(meta_error)?;
        if have.iter().map(|p| p.manifest.size).sum::<u64>() > MAX_BEFORE {
            versions::require_same_version(state)?;
        }
    }
    let etag = checksum::multipart_etag(parts.iter().map(|(_, md5)| md5));
    let cmd = Command::CompleteUpload {
        bucket: b.clone(),
        key: k.clone(),
        upload_id,
        parts,
        etag: etag.clone(),
        condition,
        at: state.clock.now(),
    };
    let done = commit(state, cmd).await?;
    Ok((etag, done))
}

pub(crate) async fn abort_upload(
    state: &AppState,
    bucket: BucketName,
    key: ObjectKey,
    upload_id: UploadId,
) -> Outcome<()> {
    let at = state.clock.now();
    let cmd = Command::AbortUpload {
        bucket,
        key,
        upload_id,
        at,
    };
    state
        .meta
        .write(cmd)
        .await
        .map_err(meta_error)?
        .map_err(command_error)?;
    Ok(())
}

async fn list_parts(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome {
    c.on_object(b, k, "ListMultipartUploadParts").await?;
    let id = c.upload_id()?;
    let upload = objects::upload(&c.state, b, k, id).await?;
    let encrypted = upload.headers.contains_key(SEALED_KEY);
    let limit = c.limit("max-parts")?;
    let encode = c.encoder()?;
    let after = match c.query.get("part-number-marker") {
        None | Some("") => 0,
        Some(v) => v.parse::<u32>().map_err(|_| Code::InvalidArgument)?,
    };
    let (kb, kk) = (b.clone(), k.clone());
    let mut parts = c
        .state
        .meta
        .read(move |v| v.upload_parts(&kb, &kk, id, after, limit + 1))
        .await
        .map_err(meta_error)?;
    let truncated = parts.len() > limit;
    parts.truncate(limit);
    let mut w = Writer::new("ListPartsResult");
    w.leaf("Bucket", b)
        .leaf("Key", encode(k.as_str()))
        .leaf("UploadId", id)
        .leaf("PartNumberMarker", after)
        .leaf("MaxParts", limit)
        .leaf("IsTruncated", truncated)
        .leaf("StorageClass", "STANDARD");
    if let Some(p) = parts.last().filter(|_| truncated) {
        w.leaf("NextPartNumberMarker", p.manifest.part_number);
    }
    owner(&mut w, "Initiator");
    owner(&mut w, "Owner");
    for p in &parts {
        w.node("Part", |w| {
            let md5 = data_encoding::HEXLOWER.encode(&p.manifest.md5.digest);
            w.leaf("PartNumber", p.manifest.part_number)
                .leaf("LastModified", xml::timestamp(p.uploaded_at.0))
                .leaf("ETag", format!("\"{md5}\""))
                .leaf(
                    "Size",
                    if encrypted {
                        plain_len(p.manifest.size)
                    } else {
                        p.manifest.size
                    },
                );
            if let Some(s) = &p.checksum
                && let Some(n) = checksum::xml_name(s.algorithm)
            {
                w.leaf(n, checksum::to_base64(s));
            }
        });
    }
    Ok(xml_response(w.finish()))
}

async fn list_uploads(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "ListBucketMultipartUploads").await?;
    if c.query.get("delimiter").is_some_and(|d| !d.is_empty()) {
        return Err(unsupported(
            "delimiter is not implemented for ListMultipartUploads",
        ));
    }
    let limit = c.limit("max-uploads")?;
    let encode = c.encoder()?;
    let prefix = c.query.get("prefix").unwrap_or("").to_string();
    let key_marker = c.query.get("key-marker").unwrap_or("").to_string();
    let id_marker = c
        .query
        .get("upload-id-marker")
        .filter(|v| !v.is_empty() && !key_marker.is_empty())
        .map(|v| v.parse::<UploadId>().map_err(|_| Code::InvalidArgument))
        .transpose()?;
    let (kb, p, m) = (b.clone(), prefix.clone(), key_marker.clone());
    let mut list = c
        .state
        .meta
        .read(move |v| {
            let after = (!m.is_empty()).then_some((m.as_str(), id_marker));
            v.uploads(&kb, &p, after, limit + 1)
        })
        .await
        .map_err(meta_error)?;
    let truncated = list.len() > limit;
    list.truncate(limit);
    let mut w = Writer::new("ListMultipartUploadsResult");
    w.leaf("Bucket", b)
        .leaf("KeyMarker", encode(&key_marker))
        .leaf(
            "UploadIdMarker",
            id_marker.map(|i| i.to_string()).unwrap_or_default(),
        )
        .leaf("Prefix", encode(&prefix))
        .leaf("MaxUploads", limit)
        .leaf("IsTruncated", truncated);
    if let Some(u) = list.last().filter(|_| truncated) {
        w.leaf("NextKeyMarker", encode(u.key.as_str()))
            .leaf("NextUploadIdMarker", u.upload_id);
    }
    for u in &list {
        w.node("Upload", |w| {
            w.leaf("Key", encode(u.key.as_str()))
                .leaf("UploadId", u.upload_id);
            owner(w, "Initiator");
            owner(w, "Owner");
            w.leaf("StorageClass", "STANDARD")
                .leaf("Initiated", xml::timestamp(u.initiated_at.0));
        });
    }
    Ok(xml_response(w.finish()))
}

/// An S3 error response (`<Error>` document).
#[derive(Debug)]
pub struct S3Error {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub resource: String,
    pub request_id: String,
}

impl S3Error {
    #[must_use]
    pub fn to_xml(&self) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{}</Code><Message>{}</Message><Resource>{}</Resource><RequestId>{}</RequestId></Error>",
            xml_escape(self.code),
            xml_escape(&self.message),
            xml_escape(&self.resource),
            xml_escape(&self.request_id),
        )
    }

    /// HEAD responses carry no body (RFC 9110), matching S3 behaviour.
    pub fn into_response_for(self, method: &Method) -> Response {
        let rid = HeaderValue::from_str(&self.request_id)
            .unwrap_or_else(|_| HeaderValue::from_static("invalid"));
        let body = if method == Method::HEAD {
            String::new()
        } else {
            self.to_xml()
        };
        let mut resp = (self.status, body).into_response();
        let h = resp.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/xml"),
        );
        h.insert("x-amz-request-id", rid);
        h.insert(header::SERVER, HeaderValue::from_static("Noglobe"));
        resp
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn only_browsers_are_sent_to_the_console() {
        let visit = |method: Method, uri: &str, headers: &[(&str, &str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in headers {
                h.insert(
                    k.parse::<axum::http::HeaderName>().unwrap(),
                    v.parse().unwrap(),
                );
            }
            is_browser_visit(&method, &uri.parse().unwrap(), &h)
        };
        let html = ("accept", "text/html,application/xhtml+xml,*/*;q=0.8");
        assert!(visit(Method::GET, "/", &[html]));
        assert!(!visit(Method::GET, "/", &[]));
        assert!(!visit(Method::GET, "/", &[("accept", "*/*")]));
        assert!(!visit(Method::GET, "/bucket", &[html]));
        assert!(!visit(Method::GET, "/?X-Amz-Signature=1", &[html]));
        assert!(!visit(Method::PUT, "/", &[html]));
        let signed = ("authorization", "AWS4-HMAC-SHA256 x");
        assert!(!visit(Method::GET, "/", &[html, signed]));
    }
}
