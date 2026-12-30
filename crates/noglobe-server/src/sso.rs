//! Single sign-on (ADR-015): the public sign-in routes and the
//! administration of identity providers.
//!
//! Sign-in: the console POSTs `/v1/auth/sso/{id}/start` and sends the browser
//! to the returned URL; the provider sends it back to
//! `/v1/auth/sso/{id}/callback`, which always answers with a redirect to the
//! console, with a session or with `?sso_error=<code>`.
//!
//! The state of a sign-in in progress (state, nonce, PKCE verifier) travels
//! sealed in a short-lived cookie, so an unfinished sign-in costs the server
//! nothing. That cookie is `SameSite=Lax`: the way back from the provider is
//! a cross-site navigation, on which a Strict cookie is not sent.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use noglobe_iam::model::{
    IdentityProviderRecord, OIDC_SECRET_PURPOSE, validate_name, validate_provider_id,
};
use noglobe_iam::policy::action::{ADMIN_RESOURCE, CONSOLE_RESOURCE};
use noglobe_iam::{secret, token};
use noglobe_meta::iam::IamCommand;
use noglobe_meta::{CommandError, Outcome};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::{
    ApiError, ApiResult, Authed, allowed, authorize_admin, begin_session, client_ip, cookie_value,
    iam, ip_check, ip_failure, master, parse, request_context,
};
use crate::iam_api::{Call, authn, group_arn, guard_group, ok, run, split, ts, user_arn};
use crate::oidc::{self, Exchange, OidcError};
use crate::state::AppState;

pub const FLOW_COOKIE: &str = "__Host-noglobe_sso";
const FLOW_PURPOSE: &str = "oidc-flow";
const FLOW_SECS: i64 = 10 * 60;
const NANOS: i64 = 1_000_000_000;
const CONFIGURE: &str = "admin:ConfigureIdentity";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/auth/providers", get(public_providers))
        .route("/v1/auth/sso/{id}/start", post(start))
        .route("/v1/auth/sso/{id}/callback", get(callback))
        .route("/v1/iam/identity-providers", get(list).post(create))
        .route(
            "/v1/iam/identity-providers/{id}",
            get(get_one).put(update).delete(remove),
        )
        .route("/v1/iam/identity-provider-test", post(test))
}

async fn provider(state: &AppState, id: &str) -> ApiResult<IdentityProviderRecord> {
    let not_found = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchEntity",
            format!("identity provider {id} does not exist"),
        )
    };
    validate_provider_id(id).map_err(|_| not_found())?;
    let key = id.to_string();
    state
        .meta
        .read(move |v| v.identity_provider(&key))
        .await?
        .ok_or_else(not_found)
}

// ---------------------------------------------------------------- sign-in

/// Buttons for the sign-in page: id and name only.
async fn public_providers(State(state): State<Arc<AppState>>) -> ApiResult {
    let all = state.meta.read(|v| v.identity_providers()).await?;
    let list: Vec<_> = all
        .iter()
        .filter(|p| p.enabled)
        .map(|p| json!({"id": p.id, "name": p.display_name}))
        .collect();
    Ok(axum::Json(json!({ "providers": list })).into_response())
}

/// Sealed into the flow cookie.
#[derive(Serialize, Deserialize)]
struct Flow {
    state: String,
    nonce: String,
    verifier: String,
    issuer: String,
    redirect_uri: String,
    expires: i64,
}

fn flow_cookie(value: &str, max_age: i64) -> ApiResult<HeaderValue> {
    HeaderValue::from_str(&format!(
        "{FLOW_COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age}"
    ))
    .map_err(ApiError::internal)
}

/// Origin the browser uses: configured, or a loopback `Host`.
fn public_origin(state: &AppState, h: &HeaderMap) -> ApiResult<String> {
    if let Some(u) = &state.config.auth.public_url {
        return oidc::check_origin(u).map_err(ApiError::internal);
    }
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    oidc::check_origin(&format!("http://{host}")).map_err(|_| {
        ApiError::new(
            StatusCode::CONFLICT,
            "PublicUrlRequired",
            "set auth.public_url in the server configuration to use single sign-on at this address",
        )
    })
}

fn callback_url(origin: &str, id: &str) -> String {
    format!("{origin}/_noglobe/v1/auth/sso/{id}/callback")
}

async fn start(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult {
    let ip = client_ip(&state, &req);
    let now = state.clock.now().0;
    ip_check(&state, ip, now)?;
    let p = provider(&state, &id).await?;
    if !p.enabled {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchEntity",
            format!("identity provider {id} does not exist"),
        ));
    }
    let redirect_uri = callback_url(&public_origin(&state, req.headers())?, &id);
    let meta = match state.oidc.metadata(&p.issuer, now / NANOS).await {
        Ok(m) => m,
        Err(e) => {
            ip_failure(&state, ip, now);
            tracing::warn!(target: "audit", event = "auth.sso.unavailable", provider = %id, error = %e);
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "ProviderUnavailable",
                "the identity provider cannot be reached; try again later",
            ));
        }
    };
    let flow = Flow {
        state: token::new_token(),
        nonce: token::new_token(),
        verifier: token::new_token(),
        issuer: p.issuer.clone(),
        redirect_uri,
        expires: now / NANOS + FLOW_SECS,
    };
    let challenge = data_encoding::BASE64URL_NOPAD.encode(&token::digest(&flow.verifier));
    let mut scope = String::from("openid");
    for s in &p.scopes {
        scope.push(' ');
        scope.push_str(s);
    }
    let mut url = meta.discovery.authorization_endpoint.clone();
    let mut sep = if url.contains('?') { '&' } else { '?' };
    for (k, v) in [
        ("response_type", "code"),
        ("client_id", &p.client_id),
        ("redirect_uri", &flow.redirect_uri),
        ("scope", &scope),
        ("state", &flow.state),
        ("nonce", &flow.nonce),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ] {
        url.push(sep);
        url.push_str(k);
        url.push('=');
        url.push_str(&oidc::encode(v));
        sep = '&';
    }
    let sealed = secret::seal(
        master(&state)?,
        FLOW_PURPOSE,
        id.as_bytes(),
        &serde_json::to_vec(&flow).map_err(ApiError::internal)?,
    );
    let mut r = axum::Json(json!({ "authorization_url": url })).into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        flow_cookie(&data_encoding::BASE64URL_NOPAD.encode(&sealed), FLOW_SECS)?,
    );
    Ok(r)
}

/// Why a sign-in ended without a session. The code is shown to the person
/// (`pages/Auth.tsx` has the texts); the detail only goes to the audit log.
struct Refused {
    code: &'static str,
    detail: String,
}

fn refused(code: &'static str, detail: impl Into<String>) -> Refused {
    Refused {
        code,
        detail: detail.into(),
    }
}

impl From<ApiError> for Refused {
    fn from(e: ApiError) -> Self {
        refused("server_error", format!("{e:?}"))
    }
}

impl From<noglobe_meta::MetaError> for Refused {
    fn from(e: noglobe_meta::MetaError) -> Self {
        ApiError::from(e).into()
    }
}

impl From<OidcError> for Refused {
    fn from(e: OidcError) -> Self {
        let code = match e {
            OidcError::Unavailable(_) => "provider_unavailable",
            OidcError::Provider(_) | OidcError::Token(_) => "invalid_response",
        };
        refused(code, e.to_string())
    }
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<CallbackQuery>, axum::extract::rejection::QueryRejection>,
    req: Request,
) -> ApiResult {
    let ip = client_ip(&state, &req);
    let now = state.clock.now().0;
    let done = match (ip_check(&state, ip, now), q) {
        (Err(_), _) => Err(refused("try_later", "too many failed attempts")),
        (_, Err(_)) => Err(refused("invalid_response", "malformed callback query")),
        (Ok(()), Ok(Query(q))) => finish(&state, &id, &q, req.headers(), ip).await,
    };
    let (location, session) = match done {
        Ok(r) => (
            "/_noglobe/console/".to_string(),
            r.headers().get(header::SET_COOKIE).cloned(),
        ),
        Err(e) => {
            if e.code != "try_later" {
                ip_failure(&state, ip, now);
            }
            let provider = if validate_provider_id(&id).is_ok() {
                id.as_str()
            } else {
                "?"
            };
            state.metrics.sign_in(crate::metrics::SignIn::Failure);
            tracing::info!(target: "audit", event = "auth.sso.failure", provider, reason = e.code, detail = %e.detail, ip = ?ip);
            (format!("/_noglobe/console/?sso_error={}", e.code), None)
        }
    };
    let mut r = StatusCode::SEE_OTHER.into_response();
    let h = r.headers_mut();
    h.insert(
        header::LOCATION,
        HeaderValue::from_str(&location).map_err(ApiError::internal)?,
    );
    h.append(header::SET_COOKIE, flow_cookie("", 0)?);
    if let Some(c) = session {
        h.append(header::SET_COOKIE, c);
    }
    Ok(r)
}

async fn finish(
    state: &AppState,
    id: &str,
    q: &CallbackQuery,
    headers: &HeaderMap,
    ip: Option<std::net::IpAddr>,
) -> Result<Response, Refused> {
    let at = state.clock.now();
    let now = at.0 / NANOS;
    // The sealed cookie is bound to the provider id, so an answer from one
    // provider can never complete a sign-in started with another.
    let flow: Flow = cookie_value(headers, FLOW_COOKIE)
        .and_then(|c| data_encoding::BASE64URL_NOPAD.decode(c.as_bytes()).ok())
        .and_then(|c| {
            secret::open(&state.identity.master_keys, FLOW_PURPOSE, id.as_bytes(), &c).ok()
        })
        .and_then(|c| serde_json::from_slice(&c).ok())
        .ok_or_else(|| refused("expired", "no sign-in in progress"))?;
    if flow.expires <= now {
        return Err(refused("expired", "sign-in took too long"));
    }
    if !q
        .state
        .as_deref()
        .is_some_and(|s| token::str_eq(s, &flow.state))
    {
        return Err(refused("invalid_response", "state mismatch"));
    }
    if let Some(e) = &q.error {
        let e: String = e.chars().filter(char::is_ascii_graphic).take(64).collect();
        let code = if e == "access_denied" {
            "access_denied"
        } else {
            "provider_error"
        };
        return Err(refused(code, e));
    }
    let code = q
        .code
        .as_deref()
        .filter(|c| !c.is_empty() && c.len() <= 4096)
        .ok_or_else(|| refused("invalid_response", "no code"))?;
    let p = provider(state, id)
        .await
        .ok()
        .filter(|p| p.enabled && p.issuer == flow.issuer)
        .ok_or_else(|| refused("expired", "provider changed during sign-in"))?;
    let meta = state.oidc.metadata(&p.issuer, now).await?;
    // RFC 9207.
    if q.iss.as_ref().is_some_and(|i| *i != p.issuer)
        || (q.iss.is_none()
            && meta
                .discovery
                .authorization_response_iss_parameter_supported)
    {
        return Err(refused("invalid_response", "wrong iss parameter"));
    }
    let client_secret = client_secret(state, &p)?;
    let tokens = state
        .oidc
        .exchange(
            &meta,
            &Exchange {
                client_id: &p.client_id,
                client_secret: client_secret.as_deref(),
                code,
                redirect_uri: &flow.redirect_uri,
                verifier: &flow.verifier,
            },
        )
        .await?;
    let claims = state
        .oidc
        .verify(&p.issuer, &tokens.id_token, &p.client_id, &flow.nonce, now)
        .await?;
    let subject = claims["sub"].as_str().unwrap_or_default().to_string();

    let wanted = [Some(p.username_claim.as_str()), p.groups_claim.as_deref()];
    let info = if wanted
        .iter()
        .flatten()
        .any(|c| oidc::claim(&claims, c).is_none())
    {
        state
            .oidc
            .userinfo(&meta, &tokens.access_token, &subject)
            .await?
    } else {
        Value::Null
    };
    let find = |name: &str| oidc::claim(&claims, name).or_else(|| oidc::claim(&info, name));
    let mut user_name = find(&p.username_claim)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if p.username_claim == "email"
        && find("email_verified").is_some_and(|v| v != &json!(true) && v != &json!("true"))
    {
        user_name.clear();
    }
    let external_groups: BTreeSet<String> = p
        .groups_claim
        .as_deref()
        .and_then(find)
        .map(oidc::group_names)
        .unwrap_or_default()
        .into_iter()
        .filter(|g| p.group_mappings.contains_key(g))
        .collect();

    // An unusable name (empty here) ends in `invalid_name` if a user would have
    // to be created; for known users it does not matter.
    let user_name = noglobe_iam::model::new_name("user", &user_name).unwrap_or_default();
    let users = state.meta.read(|v| v.users()).await?;
    // A name that differs from an existing one only in case counts as that
    // one, and is therefore taken.
    let user_name = match users
        .iter()
        .find(|u| u.name != user_name && u.name.to_lowercase() == user_name.to_lowercase())
    {
        Some(u) => u.name.to_string(),
        None => user_name,
    };
    let out = iam(
        state,
        IamCommand::SsoSignIn {
            provider: id.to_string(),
            issuer: p.issuer.clone(),
            subject,
            user_name,
            external_groups,
            at,
        },
    )
    .await?;
    let (name, created) = match out {
        Ok(Outcome::SignedIn { user, created }) => (user, created),
        Ok(o) => return Err(refused("server_error", format!("unexpected outcome {o:?}"))),
        Err(e) => {
            let code = match e {
                CommandError::IamAlreadyExists(_) => "name_taken",
                CommandError::IamInvalid(_) => "invalid_name",
                _ => "not_allowed",
            };
            return Err(refused(code, e.to_string()));
        }
    };
    if created {
        tracing::info!(target: "audit", event = "iam.change", command = "CreateUser", user = %name, provider = %id, source = "sso");
    }
    let n = name.clone();
    let user = state
        .meta
        .read(move |v| v.user(&n))
        .await?
        .ok_or_else(|| refused("not_allowed", "user was deleted"))?;
    let ctx = request_context(state, &user.name, ip, false);
    if !allowed(state, &user, None, "console:Login", CONSOLE_RESOURCE, &ctx).await? {
        return Err(refused(
            "not_allowed",
            format!("{name} lacks console:Login"),
        ));
    }
    tracing::info!(target: "audit", event = "auth.login.sso_ok", user = %name, provider = %id, ip = ?ip);
    Ok(begin_session(state, &user, ip, headers, &ctx).await?)
}

fn client_secret(state: &AppState, p: &IdentityProviderRecord) -> ApiResult<Option<String>> {
    p.sealed_client_secret
        .as_ref()
        .map(|s| {
            let owner = IdentityProviderRecord::secret_owner(&p.id, &p.issuer);
            secret::open(&state.identity.master_keys, OIDC_SECRET_PURPOSE, &owner, s)
                .map_err(ApiError::internal)
                .and_then(|b| String::from_utf8(b).map_err(ApiError::internal))
        })
        .transpose()
}

// ---------------------------------------------------------------- administration

async fn configure(state: &AppState, c: &Call) -> ApiResult<Authed> {
    let a = authn(state, c).await?;
    authorize_admin(state, &a, c.ip, CONFIGURE, ADMIN_RESOURCE).await?;
    Ok(a)
}

fn provider_json(p: &IdentityProviderRecord, users: usize, origin: Option<&str>) -> Value {
    json!({
        "id": p.id,
        "display_name": p.display_name,
        "enabled": p.enabled,
        "issuer": p.issuer,
        "client_id": p.client_id,
        "has_client_secret": p.sealed_client_secret.is_some(),
        "scopes": p.scopes,
        "username_claim": p.username_claim,
        "groups_claim": p.groups_claim,
        "group_mappings": p.group_mappings,
        "default_groups": p.default_groups,
        "create_users": p.create_users,
        "created_at": ts(p.created_at),
        "updated_at": ts(p.updated_at),
        "user_count": users,
        "redirect_uri": origin.map(|o| callback_url(o, &p.id)),
    })
}

async fn list(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    configure(&state, &c).await?;
    let (all, links) = state
        .meta
        .read(|v| Ok((v.identity_providers()?, v.external_identities()?)))
        .await?;
    let origin = public_origin(&state, &c.headers).ok();
    let list: Vec<_> = all
        .iter()
        .map(|p| {
            let n = links.iter().filter(|l| l.provider == p.id).count();
            provider_json(p, n, origin.as_deref())
        })
        .collect();
    let base = origin.map(|o| format!("{o}/_noglobe/v1/auth/sso/"));
    Ok(axum::Json(json!({ "providers": list, "redirect_base": base })).into_response())
}

async fn get_one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    configure(&state, &c).await?;
    respond(&state, &c, &id).await
}

async fn respond(state: &AppState, c: &Call, id: &str) -> ApiResult {
    let p = provider(state, id).await?;
    let links = state.meta.read(|v| v.external_identities()).await?;
    let n = links.iter().filter(|l| l.provider == p.id).count();
    let origin = public_origin(state, &c.headers).ok();
    Ok(axum::Json(provider_json(&p, n, origin.as_deref())).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderBody {
    /// Only when creating.
    id: Option<String>,
    display_name: String,
    enabled: bool,
    issuer: String,
    client_id: String,
    /// Absent on update = keep the stored one.
    client_secret: Option<String>,
    #[serde(default)]
    remove_client_secret: bool,
    #[serde(default)]
    scopes: Vec<String>,
    username_claim: String,
    groups_claim: Option<String>,
    #[serde(default)]
    group_mappings: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    default_groups: BTreeSet<String>,
    create_users: bool,
}

fn printable(what: &str, s: &str, max: usize) -> ApiResult<()> {
    if s.trim().is_empty() || s.len() > max || s.chars().any(char::is_control) {
        return Err(ApiError::bad_request(format!(
            "{what} must have 1-{max} printable characters"
        )));
    }
    Ok(())
}

impl ProviderBody {
    fn check(&self) -> ApiResult<()> {
        printable("display_name", &self.display_name, 64)?;
        printable("client_id", &self.client_id, 255)?;
        printable("username_claim", &self.username_claim, 128)?;
        if let Some(g) = &self.groups_claim {
            printable("groups_claim", g, 128)?;
        }
        if let Some(s) = &self.client_secret {
            printable("client_secret", s, 1024)?;
        }
        oidc::check_issuer(&self.issuer).map_err(ApiError::bad_request)?;
        // RFC 6749 §3.3 scope characters.
        if self.scopes.len() > 20
            || self.scopes.iter().any(|s| {
                s.is_empty()
                    || s.len() > 128
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
            })
        {
            return Err(ApiError::bad_request("invalid scopes"));
        }
        if self.group_mappings.len() > 200 {
            return Err(ApiError::bad_request("at most 200 group mappings"));
        }
        if !self.group_mappings.is_empty() && self.groups_claim.is_none() {
            return Err(ApiError::bad_request("group mappings need a groups claim"));
        }
        for (ext, local) in &self.group_mappings {
            printable("provider group", ext, 256)?;
            if local.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "provider group {ext:?} is not mapped to any group"
                )));
            }
        }
        for g in self
            .group_mappings
            .values()
            .flatten()
            .chain(&self.default_groups)
        {
            validate_name("group", g).map_err(ApiError::bad_request)?;
        }
        Ok(())
    }
}

async fn create(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    let a = configure(&state, &c).await?;
    let b: ProviderBody = parse(&c.body)?;
    let id =
        b.id.clone()
            .ok_or_else(|| ApiError::bad_request("id is required"))?;
    let r = save(&state, &c, &a, &id, b, None).await?;
    Ok((StatusCode::CREATED, r).into_response())
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = configure(&state, &c).await?;
    let b: ProviderBody = parse(&c.body)?;
    if b.id.as_ref().is_some_and(|i| *i != id) {
        return Err(ApiError::bad_request("the id cannot be changed"));
    }
    let old = provider(&state, &id).await?;
    save(&state, &c, &a, &id, b, Some(old)).await
}

async fn save(
    state: &AppState,
    c: &Call,
    a: &Authed,
    id: &str,
    b: ProviderBody,
    old: Option<IdentityProviderRecord>,
) -> ApiResult {
    validate_provider_id(id).map_err(ApiError::bad_request)?;
    b.check()?;
    let sealed_client_secret = match (&b.client_secret, &old) {
        (Some(_), _) if b.remove_client_secret => {
            return Err(ApiError::bad_request(
                "client_secret and remove_client_secret exclude each other",
            ));
        }
        (Some(s), _) => Some(secret::seal(
            master(state)?,
            OIDC_SECRET_PURPOSE,
            &IdentityProviderRecord::secret_owner(id, &b.issuer),
            s.as_bytes(),
        )),
        (None, Some(o)) if !b.remove_client_secret && o.sealed_client_secret.is_some() => {
            // Otherwise pointing the provider at another server would hand
            // that server the stored secret.
            if o.issuer != b.issuer {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "ClientSecretRequired",
                    "enter the client secret again when changing the issuer",
                ));
            }
            o.sealed_client_secret.clone()
        }
        _ => None,
    };
    let now = state.clock.now();
    let rec = IdentityProviderRecord {
        id: id.to_string(),
        display_name: b.display_name.trim().to_string(),
        enabled: b.enabled,
        issuer: b.issuer,
        client_id: b.client_id,
        sealed_client_secret,
        scopes: b.scopes.into_iter().filter(|s| s != "openid").collect(),
        username_claim: b.username_claim,
        groups_claim: b.groups_claim,
        group_mappings: b.group_mappings,
        default_groups: b.default_groups,
        create_users: b.create_users,
        created_at: now,
        updated_at: now,
    };
    // A provider hands out memberships and creates users, so configuring one
    // must not give more than its administrator could do directly.
    for g in rec.local_groups() {
        authorize_admin(state, a, c.ip, "iam:AddUserToGroup", &group_arn(g)).await?;
        guard_group(state, c.ip, a, g, false).await?;
    }
    if rec.create_users {
        authorize_admin(state, a, c.ip, "iam:CreateUser", &user_arn("*")).await?;
    }
    tracing::info!(target: "audit", event = "iam.identity_provider", user = %a.user.name, provider = %id, issuer = %rec.issuer, enabled = rec.enabled, create = old.is_none());
    run(
        state,
        a,
        IamCommand::PutIdentityProvider {
            provider: Box::new(rec),
            create: old.is_none(),
        },
    )
    .await?;
    respond(state, c, id).await
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = configure(&state, &c).await?;
    run(&state, &a, IamCommand::DeleteIdentityProvider { id }).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct TestBody {
    issuer: String,
}

/// Contact the issuer and report what it offers, without saving anything.
async fn test(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    configure(&state, &c).await?;
    let b: TestBody = parse(&c.body)?;
    oidc::check_issuer(&b.issuer).map_err(ApiError::bad_request)?;
    let m = state
        .oidc
        .fetch(&b.issuer, state.clock.now().0 / NANOS)
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "ProviderUnavailable",
                e.to_string(),
            )
        })?;
    let algs: Vec<_> = oidc::ALGORITHMS
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| {
            m.discovery
                .id_token_signing_alg_values_supported
                .iter()
                .any(|a| a == n)
        })
        .collect();
    Ok(axum::Json(json!({
        "authorization_endpoint": m.discovery.authorization_endpoint,
        "signing_algorithms": algs,
        "signing_keys": m.key_count(),
        "scopes_supported": m.discovery.scopes_supported,
    }))
    .into_response())
}
