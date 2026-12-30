//! Console authentication API (console-and-iam.md §4–5), mounted under
//! `/_noglobe/v1/` on the S3 port.
//!
//! * Sessions: 256-bit token in `__Host-noglobe_session` (Secure, HttpOnly,
//!   SameSite=Strict); only its SHA-256 is stored (Raft). Rotated after login,
//!   MFA and password change. Idle and absolute expiry.
//! * CSRF: every POST must carry a same-origin `Origin` header; every POST
//!   made with a session must also carry `X-CSRF-Token`, an HMAC of the
//!   session under the master key.
//! * Brute force: generic "invalid credentials" errors, a dummy Argon2
//!   verification for unknown users, per-account lockout (Raft), per-IP
//!   throttling (memory), and a cap on concurrent Argon2 verifications.
//! * Until TLS exists (M4e) the API is served only on a loopback listener.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, OriginalUri, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use noglobe_core::time::Timestamp;
use noglobe_iam::model::{
    MfaDevice, MfaKind, SESSION_TOUCH_INTERVAL_NANOS, SessionRecord, TOTP_PURPOSE, UserRecord,
    UserStatus,
};
use noglobe_iam::policy::{
    self, Context, Effect, Named, Policy, PolicyKind, PolicySet, Principal,
    Request as PolicyRequest, Spec,
};
use noglobe_iam::totp::{self, TotpSecret};
use noglobe_iam::{password, secret, token};
use noglobe_meta::iam::IamCommand;
use noglobe_meta::{Command, CommandError, Outcome};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{OnceCell, Semaphore};

use crate::metrics::{Service, SignIn};
use crate::state::AppState;

pub const SESSION_COOKIE: &str = "__Host-noglobe_session";
pub const CSRF_HEADER: &str = "x-csrf-token";
/// Lifetime of a session that still has to pass MFA.
const PENDING_LIFETIME_SECS: i64 = 5 * 60;
/// Age up to which a sign-in counts as recent.
const FRESH_SECS: i64 = 5 * 60;
const ENROLL_PURPOSE: &str = "totp-enroll";
const ENROLL_LIFETIME_SECS: u64 = 10 * 60;
const NANOS: i64 = 1_000_000_000;

/// In-memory authentication state of this node.
#[derive(Debug)]
pub struct AuthRuntime {
    hash_slots: Semaphore,
    dummy_hash: OnceCell<String>,
    ip_failures: Mutex<HashMap<IpAddr, IpFailures>>,
    policies: Mutex<HashMap<(PolicyKind, String), Arc<Policy>>>,
}

#[derive(Debug, Clone, Copy)]
struct IpFailures {
    count: u32,
    window_start: i64,
    blocked_until: i64,
}

impl AuthRuntime {
    #[must_use]
    pub fn new(max_hashes: usize) -> Self {
        Self {
            hash_slots: Semaphore::new(max_hashes),
            dummy_hash: OnceCell::new(),
            ip_failures: Mutex::default(),
            policies: Mutex::default(),
        }
    }

    /// Parse a stored policy. Most requests need the same few documents, so
    /// the results are kept, keyed by the document itself: a changed policy
    /// is a different key and takes effect at once.
    fn policy(
        &self,
        kind: PolicyKind,
        document: String,
    ) -> Result<Arc<Policy>, policy::PolicyError> {
        const KEPT: usize = 512;
        let key = (kind, document);
        let mut kept = self.policies.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(p) = kept.get(&key) {
            return Ok(p.clone());
        }
        let p = Arc::new(Policy::parse(&key.1, kind)?);
        if kept.len() >= KEPT {
            kept.clear();
        }
        kept.insert(key, p.clone());
        Ok(p)
    }
}

// ---------------------------------------------------------------- errors

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    retry_after: Option<u64>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after: None,
        }
    }
    fn unauthenticated() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "Unauthenticated",
            "sign in required",
        )
    }
    pub(crate) fn invalid_credentials() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "InvalidCredentials",
            "invalid credentials",
        )
    }
    pub(crate) fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "AccessDenied", message)
    }
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "BadRequest", message)
    }
    pub(crate) fn internal(e: impl std::fmt::Display) -> Self {
        tracing::error!(error = %e, "internal error in auth API");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            "internal error",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut r = (
            self.status,
            axum::Json(json!({"error": self.code, "message": self.message})),
        )
            .into_response();
        if let Some(s) = self.retry_after
            && let Ok(v) = HeaderValue::from_str(&s.to_string())
        {
            r.headers_mut().insert(header::RETRY_AFTER, v);
        }
        r
    }
}

impl From<noglobe_s3::S3Error> for ApiError {
    fn from(e: noglobe_s3::S3Error) -> Self {
        let status =
            StatusCode::from_u16(e.code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        Self::new(status, e.code.as_str(), e.message)
    }
}

impl From<ApiError> for noglobe_s3::S3Error {
    fn from(e: ApiError) -> Self {
        let code = if e.status == StatusCode::SERVICE_UNAVAILABLE {
            noglobe_s3::Code::SlowDown
        } else {
            noglobe_s3::Code::InternalError
        };
        code.into()
    }
}

impl From<noglobe_meta::MetaError> for ApiError {
    fn from(e: noglobe_meta::MetaError) -> Self {
        match e {
            noglobe_meta::MetaError::NotLeader { .. } | noglobe_meta::MetaError::Unavailable(_) => {
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Unavailable",
                    "metadata temporarily unavailable; retry",
                )
            }
            other => Self::internal(other),
        }
    }
}

pub(crate) type ApiResult<T = Response> = Result<T, ApiError>;

// ---------------------------------------------------------------- router

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/auth/login", post(login))
        .route("/v1/auth/mfa", post(mfa))
        .route("/v1/auth/mfa/enroll/start", post(enroll_start))
        .route("/v1/auth/mfa/enroll/finish", post(enroll_finish))
        .route("/v1/auth/logout", post(logout))
        .route("/v1/auth/session", get(session_info))
        .route("/v1/auth/password", post(change_password))
        .route("/v1/iam/simulate", post(simulate))
        .route("/v1/system/info", get(system_info))
        .merge(crate::iam_api::routes())
        .merge(crate::sso::routes())
        .merge(crate::targets::routes())
        .merge(crate::buckets_api::routes())
        .merge(crate::security_api::routes())
        .merge(crate::cluster_api::routes())
        .layer(middleware::from_fn(security_headers))
}

/// Gate for the whole `/v1` API: protected transport, bootstrapped,
/// same-origin POSTs. Applied with state in [`crate::s3::router`].
pub async fn gate(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if !state.console_allowed() {
        return with_headers(
            ApiError::new(
                StatusCode::FORBIDDEN,
                "TlsRequired",
                "the console needs TLS on a network address: set tls_cert_file and tls_key_file in [s3]",
            )
            .into_response(),
        );
    }
    if !state.identity.bootstrapped {
        return with_headers(
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "NotBootstrapped",
                "run `noglobe admin bootstrap` first",
            )
            .into_response(),
        );
    }
    // A signature cannot come from a page of another site, as a cookie can.
    let req = match signed_request(&state, req).await {
        Ok(r) => r,
        Err(e) => return with_headers(e.into_response()),
    };
    if req.method() != Method::GET
        && req.method() != Method::HEAD
        && req.extensions().get::<KeyCaller>().is_none()
        && !same_origin(req.headers())
    {
        return with_headers(ApiError::forbidden("cross-origin request refused").into_response());
    }
    noglobe_meta::one_request(next.run(req)).await
}

/// Who signed a request to this API with an access key, instead of signing in.
/// Set by [`gate`] only.
#[derive(Clone)]
pub(crate) struct KeyCaller {
    user: UserRecord,
    policy: Option<String>,
}

/// Bodies of signed requests are read before their digest is compared.
const MAX_SIGNED_BODY: usize = 1024 * 1024;

/// Checks the signature, if there is one, the same way as for S3.
async fn signed_request(state: &AppState, req: Request) -> ApiResult<Request> {
    if !req.headers().contains_key(header::AUTHORIZATION) {
        return Ok(req);
    }
    let (mut parts, body) = req.into_parts();
    // Routing has cut the path, and what was signed is the whole one.
    let uri = parts.extensions.get::<OriginalUri>().map(|u| u.0.clone());
    let uri = uri.unwrap_or_else(|| parts.uri.clone());
    let query = noglobe_s3::uri::Query::parse(uri.query().unwrap_or(""))?;
    let by = crate::s3::signer(state, &parts.method, &uri, &parts.headers, &query).await?;
    let by = by
        .filter(|b| !b.presigned)
        .ok_or_else(ApiError::unauthenticated)?;
    let noglobe_s3::sigv4::Payload::Sha256(want) = by.payload else {
        return Err(ApiError::bad_request(
            "x-amz-content-sha256 must be the SHA-256 of the body",
        ));
    };
    let body = axum::body::to_bytes(body, MAX_SIGNED_BODY)
        .await
        .map_err(|_| {
            ApiError::bad_request("request body too large; objects belong to the S3 API")
        })?;
    if <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(&body)) != want {
        return Err(ApiError::bad_request(
            "x-amz-content-sha256 is not the SHA-256 of the body",
        ));
    }
    parts.extensions.insert(KeyCaller {
        user: by.user,
        policy: by.key.session_policy,
    });
    Ok(Request::from_parts(parts, axum::body::Body::from(body)))
}

/// The session of the browser, or the access key that signed the request.
pub(crate) async fn identify(
    state: &AppState,
    h: &HeaderMap,
    key: Option<KeyCaller>,
    csrf: bool,
) -> ApiResult<Authed> {
    let Some(k) = key else {
        return authenticate(state, h, true, csrf).await;
    };
    let now = state.clock.now();
    Ok(Authed {
        // Stands for no stored session, and never counts as a second factor.
        session: SessionRecord {
            digest: [0; 32],
            csrf_digest: [0; 32],
            user: k.user.name.clone(),
            created_at: now,
            last_seen: now,
            expires_at: now,
            mfa_satisfied: false,
            source_ip: String::new(),
            user_agent: String::new(),
        },
        user: k.user,
        csrf: String::new(),
        key: Some(ByKey { policy: k.policy }),
    })
}

/// `Origin` must be present and match `Host`; `Sec-Fetch-Site`, if sent,
/// must be `same-origin`.
fn same_origin(h: &HeaderMap) -> bool {
    let get = |n: header::HeaderName| h.get(n).and_then(|v| v.to_str().ok());
    if let Some(site) = h.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && site != "same-origin"
    {
        return false;
    }
    match (get(header::ORIGIN), get(header::HOST)) {
        (Some(origin), Some(host)) => {
            origin == format!("http://{host}") || origin == format!("https://{host}")
        }
        _ => false,
    }
}

async fn security_headers(req: Request, next: Next) -> Response {
    with_headers(next.run(req).await)
}

/// Security headers for every API (and console) response.
pub fn with_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(
            header::HeaderName::from_static(k),
            HeaderValue::from_static(v),
        );
    };
    set(h, "cache-control", "no-store");
    set(h, "x-content-type-options", "nosniff");
    set(h, "referrer-policy", "no-referrer");
    h.entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    set(
        h,
        "permissions-policy",
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
    );
    // Object downloads bring their own, stricter policy (`sandbox`).
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ));
    r
}

// ---------------------------------------------------------------- helpers

pub(crate) fn client_ip(state: &AppState, req: &Request) -> Option<IpAddr> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    resolve_client_ip(peer, req.headers(), &state.config.s3.trusted_proxies)
}

/// The real client address. If the immediate peer is a configured reverse
/// proxy, it is the rightmost `X-Forwarded-For` address that is not itself a
/// trusted proxy, or else `X-Real-IP`; otherwise the socket address, which a
/// client cannot forge. With no trusted proxies (the default) the forwarded
/// headers are ignored.
fn resolve_client_ip(peer: Option<IpAddr>, h: &HeaderMap, trusted: &[String]) -> Option<IpAddr> {
    let peer = peer?;
    let nets: Vec<ipnet::IpNet> = trusted.iter().filter_map(|s| s.parse().ok()).collect();
    let is_trusted = |ip: &IpAddr| nets.iter().any(|n| n.contains(ip));
    if !is_trusted(&peer) {
        return Some(peer);
    }
    if let Some(xff) = h.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        for part in xff.split(',').rev() {
            if let Ok(ip) = part.trim().parse::<IpAddr>()
                && !is_trusted(&ip)
            {
                return Some(ip);
            }
        }
    }
    if let Some(ip) = h
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return Some(ip);
    }
    Some(peer)
}

pub(crate) fn parse<T: for<'de> Deserialize<'de>>(body: &Bytes) -> ApiResult<T> {
    serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request(format!("invalid request body: {e}")))
}

pub(crate) fn master(state: &AppState) -> ApiResult<&secret::MasterKey> {
    state
        .identity
        .active_key()
        .ok_or_else(|| ApiError::internal("master key not loaded"))
}

fn cookie_token(h: &HeaderMap) -> Option<String> {
    cookie_value(h, SESSION_COOKIE)
}

pub(crate) fn cookie_value(h: &HeaderMap, name: &str) -> Option<String> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == name && !v.is_empty()).then(|| v.to_string())
        })
}

fn session_cookie(token: &str, max_age_secs: i64) -> HeaderValue {
    #[allow(clippy::expect_used)]
    HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age_secs}"
    ))
    .expect("token is URL-safe base64")
}

fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-noglobe_session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0",
    )
}

pub(crate) async fn iam(
    state: &AppState,
    cmd: IamCommand,
) -> ApiResult<Result<Outcome, CommandError>> {
    Ok(state.meta.write(Command::Iam(cmd)).await?)
}

/// Throttle state for an IP: `Err` with seconds to wait if blocked.
pub(crate) fn ip_check(state: &AppState, ip: Option<IpAddr>, now: i64) -> ApiResult<()> {
    let Some(ip) = ip else { return Ok(()) };
    let map = state
        .auth
        .ip_failures
        .lock()
        .map_err(|_| ApiError::internal("ip map poisoned"))?;
    if let Some(f) = map.get(&ip)
        && f.blocked_until > now
    {
        let mut e = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "TooManyAttempts",
            "too many failed attempts; retry later",
        );
        e.retry_after = Some(
            u64::try_from((f.blocked_until - now) / NANOS)
                .unwrap_or(1)
                .max(1),
        );
        return Err(e);
    }
    Ok(())
}

pub(crate) fn ip_failure(state: &AppState, ip: Option<IpAddr>, now: i64) {
    let Some(ip) = ip else { return };
    let cfg = &state.config.auth;
    let window = i64::try_from(cfg.lockout_window_secs).unwrap_or(i64::MAX / NANOS) * NANOS;
    if let Ok(mut map) = state.auth.ip_failures.lock() {
        if map.len() > 100_000 {
            map.retain(|_, f| f.blocked_until > now || now - f.window_start < window);
        }
        let f = map.entry(ip).or_insert(IpFailures {
            count: 0,
            window_start: now,
            blocked_until: 0,
        });
        if now - f.window_start > window {
            *f = IpFailures {
                count: 0,
                window_start: now,
                blocked_until: 0,
            };
        }
        f.count += 1;
        if f.count >= cfg.ip_threshold {
            // Exponential backoff: 2^(excess) seconds, capped at the lockout duration.
            let excess = (f.count - cfg.ip_threshold).min(20);
            let secs =
                (1i64 << excess).min(i64::try_from(cfg.lockout_duration_secs).unwrap_or(900));
            f.blocked_until = now + secs * NANOS;
        }
    }
}

/// A validated session from the cookie.
pub(crate) struct Authed {
    pub(crate) session: SessionRecord,
    pub(crate) user: UserRecord,
    pub(crate) csrf: String,
    /// The caller has no session, but an access key.
    pub(crate) key: Option<ByKey>,
}

pub(crate) struct ByKey {
    /// The key's own policy, which narrows what its owner may do.
    pub(crate) policy: Option<String>,
}

impl Authed {
    pub(crate) fn key_policy(&self) -> Option<&str> {
        self.key.as_ref()?.policy.as_deref()
    }
}

/// Did this session really pass a second factor? `mfa_satisfied` only says
/// that no further sign-in step is pending; it is also true for users
/// without a device. Enrollment and MFA reset revoke all earlier sessions,
/// so a device at least as old as the session means the factor was used.
pub(crate) fn session_has_mfa(session: &SessionRecord, user: &UserRecord) -> bool {
    session.mfa_satisfied
        && user
            .mfa_devices
            .iter()
            .any(|d| d.created_at <= session.created_at)
}

/// Require an administrative permission (`iam:*` / `admin:*`).
///
/// Besides the policy decision this demands a session with a real second
/// factor. Sign-in already forces enrollment for administrators, but a user
/// can be promoted while holding a password-only session.
///
/// An access key has no second factor. It may do this only if it was made for
/// it: with a policy of its own that allows the action. Making such a key takes
/// a session with a second factor, and keys for S3 stay without these rights.
pub(crate) async fn authorize_admin(
    state: &AppState,
    a: &Authed,
    ip: Option<IpAddr>,
    action: &str,
    resource: &str,
) -> ApiResult<()> {
    let mfa = session_has_mfa(&a.session, &a.user);
    let ctx = request_context(state, &a.user.name, ip, mfa);
    if a.key.is_some() && a.key_policy().is_none() {
        state.metrics.denied(Service::Iam);
        tracing::info!(target: "audit", event = "iam.denied", reason = "key", user = %a.user.name, action, resource);
        return Err(ApiError::forbidden(
            "this access key is for files; administration needs one with a policy that names iam: or admin: actions",
        ));
    }
    if !allowed(state, &a.user, a.key_policy(), action, resource, &ctx).await? {
        state.metrics.denied(Service::Iam);
        tracing::info!(target: "audit", event = "iam.denied", user = %a.user.name, action, resource);
        return Err(ApiError::forbidden(format!(
            "{action} is not allowed on {resource}"
        )));
    }
    if !mfa && a.key.is_none() && !state.config.auth.trial {
        state.metrics.denied(Service::Iam);
        tracing::info!(target: "audit", event = "iam.denied", reason = "mfa", user = %a.user.name, action, resource);
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "MfaEnrollmentRequired",
            "administrative actions require two-factor authentication; set it up under My account",
        ));
    }
    Ok(())
}

/// Check the caller's own password again before a sensitive change.
/// Failures count towards the account lockout, and a locked account is
/// refused, so a stolen session cannot be used to guess the password.
async fn reauthenticate(state: &AppState, a: &Authed, given: String) -> ApiResult<()> {
    let now = state.clock.now();
    let phc = a
        .user
        .password_hash
        .clone()
        .filter(|_| a.user.locked_until.is_none_or(|t| t <= now))
        .ok_or_else(ApiError::invalid_credentials)?;
    let ok = {
        let _slot = hash_slot(state).await?;
        verify_password(given, phc).await
    };
    if !ok {
        record_failure(state, &a.user.name, now).await?;
        return Err(ApiError::invalid_credentials());
    }
    Ok(())
}

/// Resolve the session cookie. `full`: require MFA to be satisfied.
/// `csrf`: require a matching `X-CSRF-Token` header.
pub(crate) async fn authenticate(
    state: &AppState,
    h: &HeaderMap,
    full: bool,
    csrf: bool,
) -> ApiResult<Authed> {
    let token = cookie_token(h).ok_or_else(ApiError::unauthenticated)?;
    let digest = token::digest(&token);
    let session = state
        .meta
        .read(|v| v.session(&digest))
        .await?
        .ok_or_else(ApiError::unauthenticated)?;
    let now = state.clock.now();
    let idle =
        i64::try_from(state.config.auth.idle_timeout_secs).unwrap_or(i64::MAX / NANOS) * NANOS;
    if session.expires_at <= now || (session.mfa_satisfied && now.0 - session.last_seen.0 > idle) {
        iam(state, IamCommand::RevokeSession { digest }).await?.ok();
        return Err(ApiError::unauthenticated());
    }
    let user = state
        .meta
        .read(|v| v.user(&session.user))
        .await?
        .filter(|u| u.status == UserStatus::Active)
        .ok_or_else(ApiError::unauthenticated)?;
    if full && !session.mfa_satisfied {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "MfaRequired",
            "multi-factor authentication required",
        ));
    }
    let expected = token::csrf_token(master(state)?.as_bytes(), &digest);
    if csrf {
        let given = h
            .get(CSRF_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !token::str_eq(given, &expected) {
            return Err(ApiError::forbidden("missing or invalid CSRF token"));
        }
    }
    if session.mfa_satisfied && now.0 - session.last_seen.0 > SESSION_TOUCH_INTERVAL_NANOS {
        iam(state, IamCommand::TouchSession { digest, at: now })
            .await?
            .ok();
    }
    Ok(Authed {
        session,
        user,
        csrf: expected,
        key: None,
    })
}

/// Create a session (full or pending MFA) and the response carrying it.
async fn issue_session(
    state: &AppState,
    user: &UserRecord,
    mfa_satisfied: bool,
    ip: Option<IpAddr>,
    h: &HeaderMap,
    body: serde_json::Value,
) -> ApiResult {
    let now = state.clock.now();
    let lifetime = if mfa_satisfied {
        i64::try_from(state.config.auth.session_lifetime_secs).unwrap_or(43_200)
    } else {
        PENDING_LIFETIME_SECS
    };
    let tok = token::new_token();
    let digest = token::digest(&tok);
    let ua: String = h
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(256)
        .collect();
    let rec = SessionRecord {
        digest,
        csrf_digest: [0; 32],
        user: user.name.clone(),
        created_at: now,
        last_seen: now,
        expires_at: Timestamp(now.0 + lifetime * NANOS),
        mfa_satisfied,
        source_ip: ip.map(|i| i.to_string()).unwrap_or_default(),
        user_agent: ua,
    };
    iam(
        state,
        IamCommand::CreateSession {
            session: Box::new(rec),
        },
    )
    .await?
    .map_err(|_| ApiError::invalid_credentials())?;
    let csrf = token::csrf_token(master(state)?.as_bytes(), &digest);
    let mut body = body;
    body["csrf_token"] = json!(csrf);
    body["user"] = json!(user.name);
    let mut r = axum::Json(body).into_response();
    r.headers_mut()
        .insert(header::SET_COOKIE, session_cookie(&tok, lifetime));
    Ok(r)
}

/// Collect the user's identity policies (attached, group, inline).
async fn identity_policies(
    state: &AppState,
    user: &UserRecord,
) -> ApiResult<Vec<(String, Arc<Policy>)>> {
    let user = user.clone();
    let docs = state
        .meta
        .read(move |v| {
            let mut docs: Vec<(String, String)> = Vec::new();
            let add_managed =
                |name: &str, docs: &mut Vec<(String, String)>| -> std::io::Result<()> {
                    if let Some(p) = v.policy(name)?
                        && let Some(d) = p.current()
                    {
                        docs.push((name.to_string(), d.to_string()));
                    }
                    Ok(())
                };
            for p in &user.policies {
                add_managed(p, &mut docs)?;
            }
            for (n, d) in &user.inline_policies {
                docs.push((format!("{}/inline/{n}", user.name), d.clone()));
            }
            for g in &user.groups {
                if let Some(gr) = v.group(g)? {
                    for p in &gr.policies {
                        add_managed(p, &mut docs)?;
                    }
                    for (n, d) in &gr.inline_policies {
                        docs.push((format!("group/{g}/inline/{n}"), d.clone()));
                    }
                }
            }
            Ok(docs)
        })
        .await?;
    // Stored documents were validated on write; skip (and log) any that no
    // longer parse instead of granting anything.
    Ok(docs
        .into_iter()
        .filter_map(|(n, d)| match state.auth.policy(PolicyKind::Identity, d) {
            Ok(p) => Some((n, p)),
            Err(e) => {
                tracing::error!(policy = %n, error = %e, "stored policy no longer parses; ignored");
                None
            }
        })
        .collect())
}

pub(crate) fn request_context(
    state: &AppState,
    user: &str,
    ip: Option<IpAddr>,
    mfa: bool,
) -> Context {
    let now = state.clock.now();
    let mut c = Context::new()
        .with(
            "aws:SecureTransport",
            state.config.s3.tls_cert_file.is_some().to_string(),
        )
        .with("aws:username", user)
        .with("aws:EpochTime", (now.0 / NANOS).to_string())
        .with("aws:CurrentTime", rfc3339(now.0 / NANOS))
        .with("aws:MultiFactorAuthPresent", mfa.to_string());
    if let Some(ip) = ip {
        c = c.with("aws:SourceIp", ip.to_string());
    }
    c
}

/// Seconds since epoch → `YYYY-MM-DDTHH:MM:SSZ`.
fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Evaluate an action for a user (root is allowed everything).
/// Decide an S3 request. On top of the identity's policies this applies a
/// service account's session policy, which can only narrow them, and the
/// bucket's own policy.
pub(crate) async fn allowed_s3(
    state: &AppState,
    user: &UserRecord,
    session_policy: Option<&str>,
    bucket: Option<&noglobe_core::name::BucketName>,
    action: &str,
    resource: &str,
    ctx: &Context,
) -> ApiResult<bool> {
    // Root cannot be locked out, not even by a bucket policy; a service
    // account of root is still limited by its session policy.
    if user.is_root && session_policy.is_none() {
        return Ok(true);
    }
    let (pols, session) = policies_of(state, user, session_policy).await?;
    let bucket_policy = match bucket.filter(|_| !user.is_root) {
        Some(b) => {
            let b = b.clone();
            state.meta.read(move |v| v.bucket_policy(&b)).await?
        }
        None => None,
    }
    .map(|d| state.auth.policy(PolicyKind::Bucket, d))
    .transpose()
    .map_err(ApiError::internal)?;
    let named = |name, policy| Named { name, policy };
    let set = PolicySet {
        identity: pols.iter().map(|(n, p)| named(n, p)).collect(),
        session: session.as_ref().map(|p| named("session", p)),
        bucket: bucket_policy.as_ref().map(|p| named("bucket", p)),
    };
    let tagged = match bucket {
        Some(b) if set.asks_for(EXISTING_TAG) => existing_tags(state, b, resource, ctx).await?,
        _ => None,
    };
    let ctx = tagged.as_ref().unwrap_or(ctx);
    let principal = Principal {
        user_name: user.name.clone(),
    };
    Ok(policy::evaluate(
        &set,
        &PolicyRequest {
            principal: Some(&principal),
            action,
            resource,
            context: ctx,
        },
    )
    .allowed)
}

type Parsed = Arc<Policy>;

/// What the policy of an access key says about people and the deployment. It
/// has to name `iam:` or `admin:`: many keys for files allow `*`, and nobody
/// who made one wanted it to administer anything.
pub(crate) fn administrative_part(p: &Policy) -> Policy {
    let names = |a: &&String| {
        ADMINISTRATIVE
            .iter()
            .any(|s| a.strip_prefix(s).is_some_and(|r| r.starts_with(':')))
    };
    let mut p = p.clone();
    p.statements.retain_mut(|st| {
        if st.effect == Effect::Deny {
            return true;
        }
        let Spec::Is(actions) = &st.actions else {
            return false;
        };
        let named: Vec<_> = actions.iter().filter(names).cloned().collect();
        let any = !named.is_empty();
        st.actions = Spec::Is(named);
        any
    });
    p
}

/// The policies of a user, and that of the access key in use. Root, who needs
/// none, gets one that allows everything, for its keys to narrow.
async fn policies_of(
    state: &AppState,
    user: &UserRecord,
    session_policy: Option<&str>,
) -> ApiResult<(Vec<(String, Parsed)>, Option<Parsed>)> {
    let mut pols = identity_policies(state, user).await?;
    if user.is_root {
        let all = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"*","Resource":"*"}]}"#;
        let p = state.auth.policy(PolicyKind::Identity, all.into());
        let p = p.map_err(ApiError::internal)?;
        pols.push(("root".into(), p));
    }
    // A stored policy that no longer parses must not grant anything.
    let session = session_policy
        .map(|d| state.auth.policy(PolicyKind::Identity, d.into()))
        .transpose()
        .map_err(ApiError::internal)?;
    Ok((pols, session))
}

/// Conditions about the tags of the object that a request is for.
const EXISTING_TAG: &str = "s3:existingobjecttag/";

/// `ctx` with the tags of the object, or version, that `resource` names.
/// Does the bucket policy forbid reading an object to everybody? What it
/// allows to `"*"` is for people who are signed in only.
pub(crate) async fn denied_to_everybody(
    state: &AppState,
    bucket: &noglobe_core::name::BucketName,
    resource: &str,
    ctx: &Context,
) -> ApiResult<bool> {
    let b = bucket.clone();
    let doc = state.meta.read(move |v| v.bucket_policy(&b)).await?;
    let Some(doc) = doc else { return Ok(false) };
    let policy = state.auth.policy(PolicyKind::Bucket, doc);
    let policy = policy.map_err(ApiError::internal)?;
    let set = PolicySet {
        bucket: Some(Named {
            name: "bucket",
            policy: &policy,
        }),
        ..PolicySet::default()
    };
    let tagged = if set.asks_for(EXISTING_TAG) {
        existing_tags(state, bucket, resource, ctx).await?
    } else {
        None
    };
    let request = PolicyRequest {
        principal: None,
        action: "s3:GetObject",
        resource,
        context: tagged.as_ref().unwrap_or(ctx),
    };
    Ok(policy::evaluate(&set, &request).reason == policy::Reason::ExplicitDeny)
}

async fn existing_tags(
    state: &AppState,
    b: &noglobe_core::name::BucketName,
    resource: &str,
    ctx: &Context,
) -> ApiResult<Option<Context>> {
    use noglobe_core::manifest::VersionBody;
    let key = resource.strip_prefix(&format!("arn:noglobe:s3:::{b}/"));
    let Some(Ok(key)) = key.map(noglobe_core::name::ObjectKey::new) else {
        return Ok(None);
    };
    let which = match ctx.get("s3:versionid").and_then(|v| v.first()) {
        Some(v) => Some(crate::s3::versions::parse_version(v)?),
        None => None,
    };
    let b = b.clone();
    let found = state
        .meta
        .read(move |v| match which {
            None => v.object(&b, &key),
            Some(id) => v.object_version(&b, &key, id),
        })
        .await?;
    let Some(VersionBody::Data(d)) = found.map(|v| v.body) else {
        return Ok(None);
    };
    let mut ctx = ctx.clone();
    for (k, v) in noglobe_s3::tagging::of(&d) {
        ctx = ctx.with(&format!("{EXISTING_TAG}{k}"), v);
    }
    Ok(Some(ctx))
}

pub(crate) async fn allowed(
    state: &AppState,
    user: &UserRecord,
    session_policy: Option<&str>,
    action: &str,
    resource: &str,
    ctx: &Context,
) -> ApiResult<bool> {
    if user.is_root && session_policy.is_none() {
        return Ok(true);
    }
    let (pols, session) = policies_of(state, user, session_policy).await?;
    let session = session.map(|p| administrative_part(&p));
    let set = PolicySet {
        identity: pols
            .iter()
            .map(|(n, p)| Named { name: n, policy: p })
            .collect(),
        session: session.as_ref().map(|p| Named {
            name: "session",
            policy: p,
        }),
        ..Default::default()
    };
    let principal = Principal {
        user_name: user.name.clone(),
    };
    Ok(policy::evaluate(
        &set,
        &PolicyRequest {
            principal: Some(&principal),
            action,
            resource,
            context: ctx,
        },
    )
    .allowed)
}

/// The first right in `wanted` that the user does not have, if any.
pub(crate) async fn missing_right(
    state: &AppState,
    a: &Authed,
    wanted: &policy::Rights,
    ctx: &Context,
) -> ApiResult<Option<String>> {
    if (a.user.is_root && a.key.is_none()) || wanted.is_empty() {
        return Ok(None);
    }
    let held = held(state, &a.user, a.key_policy(), wanted, ctx).await?;
    Ok(wanted
        .iter()
        .zip(held)
        .find(|(_, held)| !held)
        .map(|((action, _), _)| action.clone()))
}

/// For each right, whether the user has it.
async fn held(
    state: &AppState,
    user: &UserRecord,
    session_policy: Option<&str>,
    wanted: &policy::Rights,
    ctx: &Context,
) -> ApiResult<Vec<bool>> {
    let (pols, session) = policies_of(state, user, session_policy).await?;
    let session = session.map(|p| administrative_part(&p));
    let set = PolicySet {
        identity: pols
            .iter()
            .map(|(n, p)| Named { name: n, policy: p })
            .collect(),
        session: session.as_ref().map(|p| Named {
            name: "session",
            policy: p,
        }),
        ..Default::default()
    };
    let me = Principal {
        user_name: user.name.clone(),
    };
    Ok(wanted
        .iter()
        .map(|(action, resource)| policy::holds(&set, &me, ctx, action, resource))
        .collect())
}

/// The rights over people and the deployment that a user has through policies.
pub(crate) async fn administrative_rights(
    state: &AppState,
    user: &UserRecord,
) -> ApiResult<policy::Rights> {
    Ok(identity_policies(state, user)
        .await?
        .iter()
        .flat_map(|(_, p)| policy::rights(p, ADMINISTRATIVE, false))
        .collect())
}

/// Services whose actions change who may do what, or the deployment.
pub(crate) const ADMINISTRATIVE: &[&str] = &["iam", "admin"];

/// The actions a user may use on at least some resource, for the console: it
/// shows only what will work. Every call is checked again when it is made.
async fn permissions(state: &AppState, user: &UserRecord, ctx: &Context) -> ApiResult<Vec<String>> {
    if user.is_root {
        return Ok(policy::action::all()
            .filter(|a| !a.starts_with("s3:"))
            .collect());
    }
    // Their own user is named by a variable in policies for self-service.
    let wanted = administrative_rights(state, user)
        .await?
        .into_iter()
        .map(|(a, r)| (a, r.replace("${aws:username}", &user.name)))
        .collect();
    let held = held(state, user, None, &wanted, ctx).await?;
    let mut list: Vec<String> = wanted
        .into_iter()
        .zip(held)
        .filter(|(_, held)| *held)
        .map(|((action, _), _)| action)
        .collect();
    list.dedup();
    Ok(list)
}

/// MFA is mandatory for root and for anyone with an `iam:*` or `admin:*`
/// permission, on whatever resource, because [`authorize_admin`] demands it
/// for all of them. Rights that a policy itself ties to a second factor do
/// not count: without one they are simply absent.
async fn mfa_mandatory(state: &AppState, user: &UserRecord, ctx: &Context) -> ApiResult<bool> {
    if state.config.auth.trial {
        return Ok(false);
    }
    Ok(user.is_root || !permissions(state, user, ctx).await?.is_empty())
}

pub(crate) async fn hash_slot(state: &AppState) -> ApiResult<tokio::sync::SemaphorePermit<'_>> {
    state
        .auth
        .hash_slots
        .acquire()
        .await
        .map_err(ApiError::internal)
}

async fn verify_password(password: String, phc: String) -> bool {
    tokio::task::spawn_blocking(move || password::verify(&password, &phc))
        .await
        .unwrap_or(false)
}

async fn dummy_hash(state: &AppState) -> ApiResult<String> {
    state
        .auth
        .dummy_hash
        .get_or_try_init(|| async {
            tokio::task::spawn_blocking(|| password::dummy_hash(password::HashParams::default()))
                .await
                .map_err(ApiError::internal)?
                .map_err(ApiError::internal)
        })
        .await
        .cloned()
}

// ---------------------------------------------------------------- handlers

#[derive(Deserialize)]
struct LoginBody {
    user: String,
    password: String,
}

async fn login(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let ip = client_ip(&state, &req);
    let headers = req.headers().clone();
    let body = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("body too large"))?;
    let now = state.clock.now();
    ip_check(&state, ip, now.0)?;
    let mut b: LoginBody = parse(&body)?;
    if b.user.len() > 1024 {
        return Err(ApiError::invalid_credentials());
    }
    b.user = noglobe_iam::model::normalize_name(&b.user);
    if b.user.chars().count() > 64 || b.password.len() > password::MAX_LEN * 4 {
        return Err(ApiError::invalid_credentials());
    }
    let user = state.meta.read(|v| v.user(&b.user)).await?;
    let phc = match user.as_ref().and_then(|u| u.password_hash.clone()) {
        Some(p) => p,
        None => dummy_hash(&state).await?,
    };
    let ok = {
        let _slot = hash_slot(&state).await?;
        verify_password(b.password, phc).await
    };
    let exists = user.is_some();
    let Some(user) =
        user.filter(|u| ok && u.status == UserStatus::Active && u.password_hash.is_some())
    else {
        ip_failure(&state, ip, now.0);
        if exists {
            record_failure(&state, &b.user, now).await?;
        }
        state.metrics.sign_in(SignIn::Failure);
        tracing::info!(target: "audit", event = "auth.login.failure", user = %b.user, ip = ?ip);
        return Err(ApiError::invalid_credentials());
    };
    if user.locked_until.is_some_and(|t| t > now) {
        ip_failure(&state, ip, now.0);
        state.metrics.sign_in(SignIn::Locked);
        tracing::warn!(target: "audit", event = "auth.login.locked", user = %user.name, ip = ?ip);
        return Err(ApiError::invalid_credentials());
    }
    let ctx = request_context(&state, &user.name, ip, false);
    if !allowed(
        &state,
        &user,
        None,
        "console:Login",
        policy::action::CONSOLE_RESOURCE,
        &ctx,
    )
    .await?
    {
        state.metrics.sign_in(SignIn::Failure);
        tracing::info!(target: "audit", event = "auth.login.denied", user = %user.name, ip = ?ip);
        return Err(ApiError::forbidden(
            "console access is not allowed for this user",
        ));
    }
    iam(
        &state,
        IamCommand::ClearLoginFailures {
            user: user.name.clone(),
        },
    )
    .await?
    .ok();
    tracing::info!(target: "audit", event = "auth.login.password_ok", user = %user.name, ip = ?ip);
    begin_session(&state, &user, ip, &headers, &ctx).await
}

/// After the first factor (password or single sign-on): a full session, or
/// a pending one if a second factor or its enrollment is due.
pub(crate) async fn begin_session(
    state: &AppState,
    user: &UserRecord,
    ip: Option<IpAddr>,
    headers: &HeaderMap,
    ctx: &Context,
) -> ApiResult {
    let status = if !user.mfa_devices.is_empty() {
        "mfa_required"
    } else if mfa_mandatory(state, user, ctx).await? {
        "mfa_enrollment_required"
    } else {
        "ok"
    };
    if status == "ok" {
        state.metrics.sign_in(SignIn::Success);
    }
    let body = json!({ "status": status });
    issue_session(state, user, status == "ok", ip, headers, body).await
}

async fn record_failure(state: &AppState, user: &str, now: Timestamp) -> ApiResult<()> {
    let c = &state.config.auth;
    let secs = |s: u64| i64::try_from(s).unwrap_or(i64::MAX / NANOS) * NANOS;
    let out = iam(
        state,
        IamCommand::RecordLoginFailure {
            user: user.to_string(),
            at: now,
            window_nanos: secs(c.lockout_window_secs),
            threshold: c.lockout_threshold,
            lockout_nanos: secs(c.lockout_duration_secs),
        },
    )
    .await?;
    if let Ok(Outcome::LoginFailure {
        locked_until: Some(_),
    }) = out
    {
        state.metrics.accounts_locked.inc();
        tracing::warn!(target: "audit", event = "auth.account.locked", user = %user);
    }
    Ok(())
}

#[derive(Deserialize)]
struct MfaBody {
    code: Option<String>,
    recovery_code: Option<String>,
}

async fn mfa(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let ip = client_ip(&state, &req);
    let headers = req.headers().clone();
    let body = axum::body::to_bytes(req.into_body(), 16 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("body too large"))?;
    let now = state.clock.now();
    ip_check(&state, ip, now.0)?;
    let a = authenticate(&state, &headers, false, true).await?;
    if a.session.mfa_satisfied {
        return Err(ApiError::bad_request(
            "multi-factor authentication already completed",
        ));
    }
    let b: MfaBody = parse(&body)?;
    let ok = match (&b.code, &b.recovery_code) {
        (Some(code), None) => {
            let mut accepted = false;
            for d in &a.user.mfa_devices {
                let raw = secret::open(
                    &state.identity.master_keys,
                    TOTP_PURPOSE,
                    a.user.name.as_bytes(),
                    &d.sealed_secret,
                )
                .map_err(ApiError::internal)?;
                let unix = u64::try_from(now.0 / NANOS).unwrap_or(0);
                if let Some(step) =
                    totp::verify(&TotpSecret::from_bytes(raw), code, unix, d.last_step)
                {
                    let r = iam(
                        &state,
                        IamCommand::UseTotpStep {
                            user: a.user.name.clone(),
                            device_id: d.id.clone(),
                            step,
                        },
                    )
                    .await?;
                    accepted = r.is_ok();
                    break;
                }
            }
            accepted
        }
        (None, Some(rc)) => {
            let digest = token::digest(&token::normalize_code(rc));
            iam(
                &state,
                IamCommand::UseRecoveryCode {
                    user: a.user.name.clone(),
                    digest,
                },
            )
            .await?
            .is_ok()
        }
        _ => {
            return Err(ApiError::bad_request(
                "provide exactly one of code or recovery_code",
            ));
        }
    };
    if !ok {
        ip_failure(&state, ip, now.0);
        record_failure(&state, &a.user.name, now).await?;
        state.metrics.sign_in(SignIn::Failure);
        tracing::info!(target: "audit", event = "auth.mfa.failure", user = %a.user.name, ip = ?ip);
        return Err(ApiError::invalid_credentials());
    }
    // Rotate: drop the pending session, issue a full one.
    iam(
        &state,
        IamCommand::RevokeSession {
            digest: a.session.digest,
        },
    )
    .await?
    .ok();
    state.metrics.sign_in(SignIn::Success);
    tracing::info!(target: "audit", event = "auth.login.success", user = %a.user.name, ip = ?ip, recovery = b.recovery_code.is_some());
    issue_session(&state, &a.user, true, ip, &headers, json!({"status": "ok"})).await
}

#[derive(Serialize, Deserialize)]
struct EnrollPayload {
    secret: Vec<u8>,
    expires_unix: u64,
}

#[derive(Default, Deserialize)]
struct EnrollStartBody {
    current_password: Option<String>,
}

async fn enroll_start(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let headers = req.headers().clone();
    let body = axum::body::to_bytes(req.into_body(), 16 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("body too large"))?;
    let a = authenticate(&state, &headers, false, true).await?;
    if !a.user.mfa_devices.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "MfaAlreadyEnrolled",
            "an MFA device is already enrolled",
        ));
    }
    // Forced enrollment follows the password check directly. From an open
    // session (My account) the password is asked again: otherwise a stolen
    // session could bind an attacker's device and lock the owner out.
    // Someone who signs in through a provider has no password here; for them
    // the sign-in itself must be recent.
    if a.session.mfa_satisfied && a.user.password_hash.is_none() {
        if state.clock.now().0 - a.session.created_at.0 > FRESH_SECS * NANOS {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "RecentSignInRequired",
                "sign out, sign in again and set up two-factor authentication within 5 minutes",
            ));
        }
    } else if a.session.mfa_satisfied {
        let b: EnrollStartBody = parse(&body)?;
        let pw = b
            .current_password
            .ok_or_else(|| ApiError::bad_request("current_password is required"))?;
        reauthenticate(&state, &a, pw).await?;
    }
    let s = TotpSecret::generate();
    let now = u64::try_from(state.clock.now().0 / NANOS).unwrap_or(0);
    let payload = serde_json::to_vec(&EnrollPayload {
        secret: s.as_bytes().to_vec(),
        expires_unix: now + ENROLL_LIFETIME_SECS,
    })
    .map_err(ApiError::internal)?;
    let sealed = secret::seal(
        master(&state)?,
        ENROLL_PURPOSE,
        a.user.name.as_bytes(),
        &payload,
    );
    Ok(axum::Json(json!({
        "secret": s.to_base32(),
        "otpauth_uri": s.provisioning_uri("noglobe", &a.user.name),
        "enrollment_token": data_encoding::BASE64URL_NOPAD.encode(&sealed),
    }))
    .into_response())
}

#[derive(Deserialize)]
struct EnrollFinishBody {
    enrollment_token: String,
    code: String,
}

async fn enroll_finish(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let ip = client_ip(&state, &req);
    let headers = req.headers().clone();
    let body = axum::body::to_bytes(req.into_body(), 16 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("body too large"))?;
    let a = authenticate(&state, &headers, false, true).await?;
    let b: EnrollFinishBody = parse(&body)?;
    let sealed = data_encoding::BASE64URL_NOPAD
        .decode(b.enrollment_token.as_bytes())
        .map_err(|_| ApiError::bad_request("invalid enrollment token"))?;
    let raw = secret::open(
        &state.identity.master_keys,
        ENROLL_PURPOSE,
        a.user.name.as_bytes(),
        &sealed,
    )
    .map_err(|_| ApiError::bad_request("invalid enrollment token"))?;
    let p: EnrollPayload = serde_json::from_slice(&raw)
        .map_err(|_| ApiError::bad_request("invalid enrollment token"))?;
    let now = state.clock.now();
    let unix = u64::try_from(now.0 / NANOS).unwrap_or(0);
    if unix > p.expires_unix {
        return Err(ApiError::bad_request("enrollment expired; start again"));
    }
    let s = TotpSecret::from_bytes(p.secret);
    let Some(step) = totp::verify(&s, &b.code, unix, None) else {
        ip_failure(&state, ip, now.0);
        return Err(ApiError::invalid_credentials());
    };
    let codes = token::recovery_codes();
    let device = MfaDevice {
        id: format!("totp-{}", now.0),
        kind: MfaKind::Totp,
        sealed_secret: secret::seal(
            master(&state)?,
            TOTP_PURPOSE,
            a.user.name.as_bytes(),
            s.as_bytes(),
        ),
        created_at: now,
        last_step: Some(step),
    };
    let digests = codes
        .iter()
        .map(|c| token::digest(&token::normalize_code(c)))
        .collect();
    iam(
        &state,
        IamCommand::AddMfaDevice {
            user: a.user.name.clone(),
            device: Box::new(device),
            recovery_codes: digests,
        },
    )
    .await?
    .map_err(|e| ApiError::new(StatusCode::CONFLICT, "MfaAlreadyEnrolled", e.to_string()))?;
    if !a.session.mfa_satisfied {
        // The second factor was the last step of a sign-in.
        state.metrics.sign_in(SignIn::Success);
    }
    tracing::info!(target: "audit", event = "auth.mfa.enrolled", user = %a.user.name, ip = ?ip);
    // Every earlier session was opened without the second factor.
    iam(
        &state,
        IamCommand::RevokeUserSessions {
            user: a.user.name.clone(),
        },
    )
    .await?
    .map_err(ApiError::internal)?;
    issue_session(
        &state,
        &a.user,
        true,
        ip,
        &headers,
        json!({"status": "ok", "recovery_codes": codes}),
    )
    .await
}

async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult {
    let a = authenticate(&state, &headers, false, true).await?;
    iam(
        &state,
        IamCommand::RevokeSession {
            digest: a.session.digest,
        },
    )
    .await?
    .ok();
    tracing::info!(target: "audit", event = "auth.logout", user = %a.user.name);
    let mut r = axum::Json(json!({"status": "ok"})).into_response();
    r.headers_mut().insert(header::SET_COOKIE, clear_cookie());
    Ok(r)
}

async fn session_info(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let ip = client_ip(&state, &req);
    let a = authenticate(&state, req.headers(), false, false).await?;
    let stage = if a.session.mfa_satisfied {
        "ok"
    } else if a.user.mfa_devices.is_empty() {
        "mfa_enrollment_required"
    } else {
        "mfa_required"
    };
    let permissions = if stage == "ok" {
        let mfa = session_has_mfa(&a.session, &a.user);
        let ctx = request_context(&state, &a.user.name, ip, mfa);
        permissions(&state, &a.user, &ctx).await?
    } else {
        Vec::new()
    };
    Ok(axum::Json(json!({
        "user": a.user.name,
        "is_root": a.user.is_root,
        "permissions": permissions,
        "status": stage,
        "mfa_enrolled": !a.user.mfa_devices.is_empty(),
        "has_password": a.user.password_hash.is_some(),
        "csrf_token": a.csrf,
        "expires_at_unix": a.session.expires_at.0 / NANOS,
        "idle_timeout_secs": state.config.auth.idle_timeout_secs,
        "trial": state.config.auth.trial,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct PasswordBody {
    current_password: String,
    new_password: String,
}

async fn change_password(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let ip = client_ip(&state, &req);
    let headers = req.headers().clone();
    let body = axum::body::to_bytes(req.into_body(), 16 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("body too large"))?;
    let a = authenticate(&state, &headers, true, true).await?;
    let b: PasswordBody = parse(&body)?;
    reauthenticate(&state, &a, b.current_password).await?;
    password::check_policy(&b.new_password, &a.user.name)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "WeakPassword", e.to_string()))?;
    let hash = {
        let _slot = hash_slot(&state).await?;
        let pw = b.new_password;
        tokio::task::spawn_blocking(move || password::hash(&pw, password::HashParams::default()))
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::internal)?
    };
    // Revokes every session of the user, including this one…
    iam(
        &state,
        IamCommand::SetPassword {
            name: a.user.name.clone(),
            password_hash: Some(hash),
            at: state.clock.now(),
        },
    )
    .await?
    .map_err(ApiError::internal)?;
    tracing::info!(target: "audit", event = "auth.password.changed", user = %a.user.name, ip = ?ip);
    // …then issue a fresh one for the caller (rotation).
    issue_session(&state, &a.user, true, ip, &headers, json!({"status": "ok"})).await
}

#[derive(Deserialize)]
struct SimulateBody {
    user: String,
    action: String,
    resource: String,
    #[serde(default)]
    context: HashMap<String, Vec<String>>,
}

async fn simulate(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let ip = client_ip(&state, &req);
    let key = req.extensions().get::<KeyCaller>().cloned();
    let headers = req.headers().clone();
    let body = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("body too large"))?;
    let a = identify(&state, &headers, key, true).await?;
    authorize_admin(&state, &a, ip, "iam:SimulatePolicy", "arn:noglobe:iam:::*").await?;
    let b: SimulateBody = parse(&body)?;
    if !policy::action::is_known(&b.action) {
        return Err(ApiError::bad_request(format!(
            "unknown action {:?}",
            b.action
        )));
    }
    let resource =
        policy::document::request_resource(&b.resource).map_err(ApiError::bad_request)?;
    let target = state
        .meta
        .read(|v| v.user(&b.user))
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "NoSuchUser", "no such user"))?;
    let mut sctx = Context::new().with("aws:username", target.name.clone());
    for (k, vals) in b.context {
        for v in vals {
            sctx = sctx.with(&k, v);
        }
    }
    if target.is_root {
        return Ok(
            axum::Json(json!({"allowed": true, "reason": "Root", "matched": []})).into_response(),
        );
    }
    let pols = identity_policies(&state, &target).await?;
    let set = PolicySet {
        identity: pols
            .iter()
            .map(|(n, p)| Named { name: n, policy: p })
            .collect(),
        ..Default::default()
    };
    let principal = Principal {
        user_name: target.name.clone(),
    };
    let d = policy::evaluate(
        &set,
        &PolicyRequest {
            principal: Some(&principal),
            action: &b.action,
            resource: &resource,
            context: &sctx,
        },
    );
    let matched: Vec<_> = d
        .matched
        .iter()
        .map(|m| json!({"policy": m.policy, "sid": m.sid, "statement": m.index, "effect": format!("{:?}", m.effect)}))
        .collect();
    Ok(axum::Json(
        json!({"allowed": d.allowed, "reason": format!("{:?}", d.reason), "matched": matched}),
    )
    .into_response())
}

async fn system_info(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let ip = client_ip(&state, &req);
    let key = req.extensions().get::<KeyCaller>().cloned();
    let a = identify(&state, req.headers(), key, false).await?;
    authorize_admin(
        &state,
        &a,
        ip,
        "admin:ServerInfo",
        policy::action::ADMIN_RESOURCE,
    )
    .await?;
    Ok(axum::Json(crate::admin::build_info(&state)).into_response())
}

#[cfg(test)]
mod ip_tests {
    use super::resolve_client_ip;
    use axum::http::{HeaderMap, HeaderName, HeaderValue};

    fn hm(name: &'static str, value: &str) -> HeaderMap {
        let mut m = HeaderMap::new();
        m.insert(
            HeaderName::from_static(name),
            HeaderValue::from_str(value).unwrap(),
        );
        m
    }

    #[test]
    fn forwarded_headers_are_trusted_only_from_a_trusted_proxy() {
        let proxy = Some("10.0.0.1".parse().unwrap());
        let client = Some("203.0.113.9".parse().unwrap());
        let trusted = vec!["10.0.0.0/8".to_string()];
        let none: Vec<String> = Vec::new();
        // No trusted proxies configured: always the socket address.
        assert_eq!(
            resolve_client_ip(proxy, &hm("x-forwarded-for", "203.0.113.9"), &none),
            proxy
        );
        // The peer is a trusted proxy: take the forwarded client.
        assert_eq!(
            resolve_client_ip(proxy, &hm("x-forwarded-for", "203.0.113.9"), &trusted),
            client
        );
        // The peer is not a trusted proxy: ignore the header (no spoofing).
        assert_eq!(
            resolve_client_ip(client, &hm("x-forwarded-for", "10.9.9.9"), &trusted),
            client
        );
        // A chain: skip trusted proxies, take the rightmost untrusted address.
        assert_eq!(
            resolve_client_ip(
                proxy,
                &hm("x-forwarded-for", "203.0.113.9, 10.0.0.2"),
                &trusted
            ),
            client
        );
        // X-Real-IP is the fallback.
        assert_eq!(
            resolve_client_ip(proxy, &hm("x-real-ip", "203.0.113.9"), &trusted),
            client
        );
    }
}
