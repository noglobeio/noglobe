//! IAM administration API for the console (`/_noglobe/v1/iam/...`).
//!
//! Every handler requires a full (MFA-satisfied where required) session, a
//! CSRF token on state-changing requests, and the matching IAM permission on
//! the target resource (`arn:noglobe:iam:::user/<name>` and so on). Extra
//! rules on top of policy evaluation:
//! * only the root user may act on the root user (password, MFA, keys,
//!   policies) — prevents an IAM admin from taking over root;
//! * nobody may delete or disable their own account through the API;
//! * access-key secrets are returned exactly once, at creation, and stored
//!   sealed under the master key (purpose `access-key`, owner = key id).

use std::net::IpAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use noglobe_core::time::Timestamp;
use noglobe_iam::model::{
    ACCESS_KEY_PURPOSE, AccessKeyRecord, KeyStatus, PolicyRecord, Target, UserRecord, UserStatus,
    new_name, validate_name,
};
use noglobe_iam::policy::{self, Policy, PolicyKind};
use noglobe_iam::{password, secret, token};
use noglobe_meta::iam::IamCommand;
use noglobe_meta::{CommandError, Outcome};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{
    self, ApiError, ApiResult, Authed, KeyCaller, authorize_admin, client_ip, iam, identify,
    master, parse, session_has_mfa,
};
use crate::state::AppState;

const NANOS: i64 = 1_000_000_000;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/iam/users", get(list_users).post(create_user))
        .route("/v1/iam/users/{name}", get(get_user).delete(delete_user))
        .route("/v1/iam/users/{name}/status", post(set_status))
        .route("/v1/iam/users/{name}/password", post(reset_password))
        .route("/v1/iam/users/{name}/mfa/reset", post(reset_mfa))
        .route("/v1/iam/users/{name}/policies", post(attach_user_policy))
        .route(
            "/v1/iam/users/{name}/policies/{policy}",
            delete(detach_user_policy),
        )
        .route("/v1/iam/users/{name}/keys", get(list_keys).post(create_key))
        .route("/v1/iam/users/{name}/sessions", get(list_sessions))
        .route("/v1/iam/keys/{id}", delete(delete_key))
        .route("/v1/iam/keys/{id}/status", post(set_key_status))
        .route("/v1/iam/sessions/{digest}", delete(revoke_session))
        .route("/v1/iam/groups", get(list_groups).post(create_group))
        .route("/v1/iam/groups/{name}", get(get_group).delete(delete_group))
        .route("/v1/iam/groups/{name}/members", post(add_member))
        .route(
            "/v1/iam/groups/{name}/members/{user}",
            delete(remove_member),
        )
        .route("/v1/iam/groups/{name}/policies", post(attach_group_policy))
        .route(
            "/v1/iam/groups/{name}/policies/{policy}",
            delete(detach_group_policy),
        )
        .route("/v1/iam/policies", get(list_policies).post(put_policy))
        .route("/v1/iam/policy-check", post(validate_policy))
        .route("/v1/iam/policy-catalogue", get(policy_catalogue))
        .route(
            "/v1/iam/policies/{name}",
            get(get_policy).delete(delete_policy),
        )
}

// ---------------------------------------------------------------- helpers

pub(crate) struct Call {
    pub(crate) headers: HeaderMap,
    pub(crate) ip: Option<IpAddr>,
    pub(crate) body: Bytes,
    mutating: bool,
    key: Option<KeyCaller>,
}

pub(crate) async fn split(state: &AppState, req: Request) -> ApiResult<Call> {
    let ip = client_ip(state, &req);
    let mutating = req.method() != Method::GET && req.method() != Method::HEAD;
    let headers = req.headers().clone();
    let key = req.extensions().get::<KeyCaller>().cloned();
    let body = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::bad_request("request body too large (64 KiB max)"))?;
    Ok(Call {
        headers,
        ip,
        body,
        mutating,
        key,
    })
}

pub(crate) fn user_arn(name: &str) -> String {
    format!("arn:noglobe:iam:::user/{name}")
}
pub(crate) fn group_arn(name: &str) -> String {
    format!("arn:noglobe:iam:::group/{name}")
}
fn policy_arn(name: &str) -> String {
    format!("arn:noglobe:iam:::policy/{name}")
}

/// Authenticate (full session; CSRF on mutations) and require `iam:<action>` on `resource`.
async fn authorize(state: &AppState, c: &Call, action: &str, resource: &str) -> ApiResult<Authed> {
    let a = authn(state, c).await?;
    require(state, c, a, action, resource).await
}

/// Authentication only. Handlers that must read the body to learn the
/// target resource call this first, so nothing is parsed for anonymous
/// callers, then [`require`].
pub(crate) async fn authn(state: &AppState, c: &Call) -> ApiResult<Authed> {
    identify(state, &c.headers, c.key.clone(), c.mutating).await
}

async fn require(
    state: &AppState,
    c: &Call,
    a: Authed,
    action: &str,
    resource: &str,
) -> ApiResult<Authed> {
    authorize_admin(state, &a, c.ip, &format!("iam:{action}"), resource).await?;
    Ok(a)
}

/// Like [`authorize`], but always allows acting on one's own user.
async fn authorize_self_or(
    state: &AppState,
    c: &Call,
    target: &str,
    action: &str,
) -> ApiResult<Authed> {
    let a = authn(state, c).await?;
    if a.user.name == target && a.key.is_none() {
        return Ok(a);
    }
    require(state, c, a, action, &user_arn(target)).await
}

fn name_ok(kind: &str, name: &str) -> ApiResult<()> {
    validate_name(kind, name).map_err(ApiError::bad_request)
}

async fn load_user(state: &AppState, name: &str) -> ApiResult<UserRecord> {
    name_ok("user", name)?;
    let n = name.to_string();
    state.meta.read(move |v| v.user(&n)).await?.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchEntity",
            format!("user {name} does not exist"),
        )
    })
}

/// Root may only be managed by root.
/// Nobody can manage a user who has more rights over people or the deployment
/// than they have themselves: a new password would be enough to take them over.
async fn guard_user(
    state: &AppState,
    c: &Call,
    actor: &Authed,
    target: &UserRecord,
) -> ApiResult<()> {
    // Otherwise it could make itself a key without its own limits.
    if actor.key.is_some() && target.name == actor.user.name {
        return Err(ApiError::forbidden(
            "an access key cannot manage the user it belongs to",
        ));
    }
    if target.is_root && !actor.user.is_root {
        return Err(ApiError::forbidden(
            "only the root user can manage the root user",
        ));
    }
    if target.name == actor.user.name {
        return Ok(());
    }
    let rights = auth::administrative_rights(state, target).await?;
    guard_rights(state, c.ip, actor, &rights, "this user has").await
}

/// [`guard_user`] as a question, without an entry in the audit log.
async fn outranks(
    state: &AppState,
    ip: Option<IpAddr>,
    actor: &Authed,
    target: &UserRecord,
) -> ApiResult<bool> {
    if target.is_root || target.name == actor.user.name {
        return Ok(target.is_root && !actor.user.is_root);
    }
    let rights = auth::administrative_rights(state, target).await?;
    let mfa = session_has_mfa(&actor.session, &actor.user);
    let ctx = auth::request_context(state, &actor.user.name, ip, mfa);
    Ok(auth::missing_right(state, actor, &rights, &ctx)
        .await?
        .is_some())
}

/// Refuse to give, take away or take over rights that the caller lacks.
async fn guard_rights(
    state: &AppState,
    ip: Option<IpAddr>,
    actor: &Authed,
    rights: &policy::Rights,
    who: &str,
) -> ApiResult<()> {
    let ctx = auth::request_context(
        state,
        &actor.user.name,
        ip,
        session_has_mfa(&actor.session, &actor.user),
    );
    let Some(action) = auth::missing_right(state, actor, rights, &ctx).await? else {
        return Ok(());
    };
    state.metrics.denied(crate::metrics::Service::Iam);
    tracing::info!(target: "audit", event = "iam.denied", reason = "escalation", user = %actor.user.name, action);
    Err(ApiError::forbidden(format!(
        "{who} rights that you do not have yourself, such as {action}"
    )))
}

/// [`guard_rights`] for policies. `removing` also looks at what they deny,
/// because without them that would be allowed again. Names that do not exist
/// are left to the command, which reports them.
async fn guard_policies(
    state: &AppState,
    ip: Option<IpAddr>,
    actor: &Authed,
    names: Vec<String>,
    removing: bool,
) -> ApiResult<()> {
    let documents = state
        .meta
        .read(move |v| {
            let mut all = Vec::new();
            for n in &names {
                all.extend(v.policy(n)?.and_then(|p| p.current().map(str::to_string)));
            }
            Ok(all)
        })
        .await?;
    guard_documents(state, ip, actor, documents, removing).await
}

async fn guard_documents(
    state: &AppState,
    ip: Option<IpAddr>,
    actor: &Authed,
    documents: Vec<String>,
    removing: bool,
) -> ApiResult<()> {
    let rights = documents
        .iter()
        .filter_map(|d| Policy::parse(d, PolicyKind::Identity).ok())
        .flat_map(|p| policy::rights(&p, auth::ADMINISTRATIVE, removing))
        .collect();
    guard_rights(state, ip, actor, &rights, "this concerns").await
}

/// [`guard_policies`] for all policies of a group.
pub(crate) async fn guard_group(
    state: &AppState,
    ip: Option<IpAddr>,
    actor: &Authed,
    group: &str,
    removing: bool,
) -> ApiResult<()> {
    let name = group.to_string();
    let Some(g) = state.meta.read(move |v| v.group(&name)).await? else {
        return Ok(());
    };
    let inline = g.inline_policies.into_values().collect();
    guard_documents(state, ip, actor, inline, removing).await?;
    guard_policies(state, ip, actor, g.policies.into_iter().collect(), removing).await
}

fn cmd_err(e: CommandError) -> ApiError {
    match e {
        CommandError::IamNotFound(m) => ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchEntity",
            format!("{m} does not exist"),
        ),
        CommandError::IamAlreadyExists(m) => ApiError::new(
            StatusCode::CONFLICT,
            "EntityAlreadyExists",
            format!("{m} already exists"),
        ),
        CommandError::IamConflict(m) => ApiError::new(StatusCode::CONFLICT, "Conflict", m),
        CommandError::IamInvalid(m) => ApiError::new(StatusCode::BAD_REQUEST, "Invalid", m),
        other => ApiError::internal(other),
    }
}

pub(crate) async fn run(state: &AppState, actor: &Authed, cmd: IamCommand) -> ApiResult<Outcome> {
    let kind = cmd.kind();
    let out = iam(state, cmd).await?.map_err(cmd_err)?;
    tracing::info!(target: "audit", event = "iam.change", user = %actor.user.name, command = kind);
    Ok(out)
}

pub(crate) fn ok() -> Response {
    axum::Json(json!({"status": "ok"})).into_response()
}

pub(crate) fn ts(t: Timestamp) -> i64 {
    t.0 / NANOS
}

fn status_str(s: UserStatus) -> &'static str {
    match s {
        UserStatus::Active => "active",
        UserStatus::Disabled => "disabled",
    }
}

fn user_summary(u: &UserRecord, now: Timestamp) -> Value {
    json!({
        "name": u.name,
        "is_root": u.is_root,
        "status": status_str(u.status),
        "created_at": ts(u.created_at),
        "mfa_enabled": !u.mfa_devices.is_empty(),
        "groups": u.groups,
        "policies": u.policies,
        "locked": u.locked_until.is_some_and(|t| t > now),
        "password_set": u.password_hash.is_some(),
    })
}

pub(crate) fn key_json(k: &AccessKeyRecord) -> Value {
    json!({
        "access_key_id": k.access_key_id,
        "owner": k.owner,
        "status": match k.status { KeyStatus::Active => "active", KeyStatus::Inactive => "inactive" },
        "created_at": ts(k.created_at),
        "expires_at": k.expires_at.map(ts),
        "service_account": k.session_policy.is_some(),
        "description": k.description,
    })
}

// ---------------------------------------------------------------- users

async fn list_users(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    authorize(&state, &c, "ListUsers", &user_arn("*")).await?;
    let now = state.clock.now();
    let users = state.meta.read(|v| v.users()).await?;
    let list: Vec<_> = users.iter().map(|u| user_summary(u, now)).collect();
    Ok(axum::Json(json!({ "users": list })).into_response())
}

#[derive(Deserialize)]
struct CreateUserBody {
    name: String,
    password: Option<String>,
    #[serde(default)]
    policies: Vec<String>,
    #[serde(default)]
    groups: Vec<String>,
}

/// Names keep their case, but `Root` next to `root` would only help to
/// mislead whoever reads a list or a log.
fn lookalike<'a>(name: &str, mut existing: impl Iterator<Item = &'a str>) -> bool {
    let lower = name.to_lowercase();
    existing.any(|e| e != name && e.to_lowercase() == lower)
}

fn refuse_lookalike<'a>(name: &str, existing: impl Iterator<Item = &'a str>) -> ApiResult<()> {
    if lookalike(name, existing) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "EntityAlreadyExists",
            format!("a name that differs from {name:?} only in upper and lower case exists"),
        ));
    }
    Ok(())
}

async fn create_user(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authn(&state, &c).await?;
    let mut b: CreateUserBody = parse(&c.body)?;
    b.name = new_name("user", &b.name).map_err(ApiError::bad_request)?;
    let a = require(&state, &c, a, "CreateUser", &user_arn(&b.name)).await?;
    if !b.policies.is_empty() {
        let arn = user_arn(&b.name);
        authorize_admin(&state, &a, c.ip, "iam:AttachUserPolicy", &arn).await?;
        guard_policies(&state, c.ip, &a, b.policies.clone(), false).await?;
    }
    for g in &b.groups {
        authorize_admin(&state, &a, c.ip, "iam:AddUserToGroup", &group_arn(g)).await?;
        guard_group(&state, c.ip, &a, g, false).await?;
    }
    let users = state.meta.read(|v| v.users()).await?;
    refuse_lookalike(&b.name, users.iter().map(|u| u.name.as_str()))?;
    let now = state.clock.now();
    let mut user = UserRecord::new(&b.name, now);
    if let Some(pw) = b.password {
        password::check_policy(&pw, &b.name)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "WeakPassword", e.to_string()))?;
        let _slot = crate::auth::hash_slot(&state).await?;
        let hash = tokio::task::spawn_blocking(move || {
            password::hash(&pw, password::HashParams::default())
        })
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
        user.password_hash = Some(hash);
        user.password_changed_at = Some(now);
    }
    run(
        &state,
        &a,
        IamCommand::CreateUser {
            user: Box::new(user),
        },
    )
    .await?;
    for p in b.policies {
        run(
            &state,
            &a,
            IamCommand::AttachPolicy {
                target: Target::User(b.name.clone()),
                policy: p,
            },
        )
        .await?;
    }
    for g in b.groups {
        run(
            &state,
            &a,
            IamCommand::AddUserToGroup {
                user: b.name.clone(),
                group: g,
            },
        )
        .await?;
    }
    Ok((
        StatusCode::CREATED,
        axum::Json(json!({"status": "ok", "name": b.name})),
    )
        .into_response())
}

async fn get_user(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize_self_or(&state, &c, &name, "GetUser").await?;
    let u = load_user(&state, &name).await?;
    let n = name.clone();
    let (keys, sessions, external) = state
        .meta
        .read(move |v| {
            Ok((
                v.access_keys_of(&n)?,
                v.sessions_of(&n)?,
                v.external_identity_of(&n)?,
            ))
        })
        .await?;
    let mut v = user_summary(&u, state.clock.now());
    v["external_identity"] = json!(external.map(|x| json!({
        "provider": x.provider,
        "issuer": x.issuer,
        "subject": x.subject,
        "managed_groups": x.managed_groups,
        "last_login": ts(x.last_login),
    })));
    v["inline_policies"] = json!(u.inline_policies.keys().collect::<Vec<_>>());
    v["password_changed_at"] = json!(u.password_changed_at.map(ts));
    v["access_keys"] = json!(keys.iter().map(key_json).collect::<Vec<_>>());
    v["session_count"] = json!(sessions.len());
    v["is_self"] = json!(a.user.name == name);
    // For the console: it offers no changes that would be refused.
    v["can_manage"] = json!(!outranks(&state, c.ip, &a, &u).await?);
    Ok(axum::Json(v).into_response())
}

async fn delete_user(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "DeleteUser", &user_arn(&name)).await?;
    if a.user.name == name {
        return Err(ApiError::forbidden("you cannot delete your own account"));
    }
    let u = load_user(&state, &name).await?;
    guard_user(&state, &c, &a, &u).await?;
    if u.is_root {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Conflict",
            "the root user cannot be deleted",
        ));
    }
    // Cascade: the user's access keys go first (each a separate, safe step).
    let n = name.clone();
    for k in state.meta.read(move |v| v.access_keys_of(&n)).await? {
        run(
            &state,
            &a,
            IamCommand::DeleteAccessKey {
                access_key_id: k.access_key_id,
            },
        )
        .await?;
    }
    run(&state, &a, IamCommand::DeleteUser { name }).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct StatusBody {
    status: String,
}

async fn set_status(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "UpdateUser", &user_arn(&name)).await?;
    let b: StatusBody = parse(&c.body)?;
    let status = match b.status.as_str() {
        "active" => UserStatus::Active,
        "disabled" => UserStatus::Disabled,
        _ => {
            return Err(ApiError::bad_request(
                "status must be \"active\" or \"disabled\"",
            ));
        }
    };
    if a.user.name == name && status == UserStatus::Disabled {
        return Err(ApiError::forbidden("you cannot disable your own account"));
    }
    let u = load_user(&state, &name).await?;
    guard_user(&state, &c, &a, &u).await?;
    run(&state, &a, IamCommand::SetUserStatus { name, status }).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

async fn reset_password(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "SetUserPassword", &user_arn(&name)).await?;
    let u = load_user(&state, &name).await?;
    guard_user(&state, &c, &a, &u).await?;
    if a.user.name == name {
        return Err(ApiError::bad_request(
            "use My account to change your own password (it requires the current password)",
        ));
    }
    let b: PasswordBody = parse(&c.body)?;
    password::check_policy(&b.password, &name)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "WeakPassword", e.to_string()))?;
    let hash = {
        let _slot = crate::auth::hash_slot(&state).await?;
        let pw = b.password;
        tokio::task::spawn_blocking(move || password::hash(&pw, password::HashParams::default()))
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::internal)?
    };
    // SetPassword also revokes all of the user's sessions.
    run(
        &state,
        &a,
        IamCommand::SetPassword {
            name,
            password_hash: Some(hash),
            at: state.clock.now(),
        },
    )
    .await?;
    Ok(ok())
}

async fn reset_mfa(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "DeactivateMFADevice", &user_arn(&name)).await?;
    let u = load_user(&state, &name).await?;
    guard_user(&state, &c, &a, &u).await?;
    if a.user.name == name {
        return Err(ApiError::forbidden(
            "you cannot reset your own MFA; ask another administrator",
        ));
    }
    for d in &u.mfa_devices {
        run(
            &state,
            &a,
            IamCommand::RemoveMfaDevice {
                user: name.clone(),
                device_id: d.id.clone(),
            },
        )
        .await?;
    }
    run(&state, &a, IamCommand::RevokeUserSessions { user: name }).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct PolicyRef {
    policy: String,
}

async fn attach_user_policy(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "AttachUserPolicy", &user_arn(&name)).await?;
    guard_user(&state, &c, &a, &load_user(&state, &name).await?).await?;
    let b: PolicyRef = parse(&c.body)?;
    guard_policies(&state, c.ip, &a, vec![b.policy.clone()], false).await?;
    run(
        &state,
        &a,
        IamCommand::AttachPolicy {
            target: Target::User(name),
            policy: b.policy,
        },
    )
    .await?;
    Ok(ok())
}

async fn detach_user_policy(
    State(state): State<Arc<AppState>>,
    Path((name, policy)): Path<(String, String)>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "DetachUserPolicy", &user_arn(&name)).await?;
    guard_policies(&state, c.ip, &a, vec![policy.clone()], true).await?;
    guard_user(&state, &c, &a, &load_user(&state, &name).await?).await?;
    run(
        &state,
        &a,
        IamCommand::DetachPolicy {
            target: Target::User(name),
            policy,
        },
    )
    .await?;
    Ok(ok())
}

// ---------------------------------------------------------------- access keys

async fn list_keys(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    authorize_self_or(&state, &c, &name, "ListAccessKeys").await?;
    load_user(&state, &name).await?;
    let n = name.clone();
    let keys = state.meta.read(move |v| v.access_keys_of(&n)).await?;
    Ok(
        axum::Json(json!({ "access_keys": keys.iter().map(key_json).collect::<Vec<_>>() }))
            .into_response(),
    )
}

#[derive(Deserialize)]
struct CreateKeyBody {
    #[serde(default)]
    description: String,
    expires_in_days: Option<u32>,
    /// Present → service account restricted by this policy.
    policy: Option<String>,
}

async fn create_key(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authn(&state, &c).await?;
    let b: CreateKeyBody = parse(&c.body)?;
    let action = if b.policy.is_some() {
        "CreateServiceAccount"
    } else {
        "CreateAccessKey"
    };
    let a = require(&state, &c, a, action, &user_arn(&name)).await?;
    let u = load_user(&state, &name).await?;
    guard_user(&state, &c, &a, &u).await?;
    if b.description.chars().count() > 256 {
        return Err(ApiError::bad_request(
            "description is limited to 256 characters",
        ));
    }
    if let Some(doc) = &b.policy {
        let p = Policy::parse(doc, PolicyKind::Identity).map_err(|e| {
            ApiError::new(StatusCode::BAD_REQUEST, "MalformedPolicy", e.to_string())
        })?;
        // A key works without a second factor, also if its user gets the
        // rights only later. So whoever makes it needs them now.
        let rights = policy::rights(&auth::administrative_part(&p), auth::ADMINISTRATIVE, false);
        guard_rights(&state, c.ip, &a, &rights, "the key would get").await?;
    }
    let now = state.clock.now();
    let expires_at = match b.expires_in_days {
        Some(0) | Some(3651..) => {
            return Err(ApiError::bad_request(
                "expires_in_days must be between 1 and 3650",
            ));
        }
        Some(d) => Some(Timestamp(now.0 + i64::from(d) * 86_400 * NANOS)),
        None => None,
    };
    let id = token::new_access_key_id();
    let secret_key = token::new_secret_key();
    let sealed = secret::seal(
        master(&state)?,
        ACCESS_KEY_PURPOSE,
        id.as_bytes(),
        secret_key.as_bytes(),
    );
    let rec = AccessKeyRecord {
        access_key_id: id.clone(),
        owner: name,
        sealed_secret: sealed,
        status: KeyStatus::Active,
        created_at: now,
        expires_at,
        session_policy: b.policy,
        description: b.description,
    };
    let summary = key_json(&rec);
    run(
        &state,
        &a,
        IamCommand::CreateAccessKey { key: Box::new(rec) },
    )
    .await?;
    let mut v = summary;
    v["secret_key"] = json!(secret_key);
    Ok((StatusCode::CREATED, axum::Json(v)).into_response())
}

async fn load_key(state: &AppState, id: &str) -> ApiResult<AccessKeyRecord> {
    if id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(ApiError::bad_request("invalid access key id"));
    }
    let i = id.to_string();
    state
        .meta
        .read(move |v| v.access_key(&i))
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "NoSuchEntity",
                "access key does not exist",
            )
        })
}

async fn delete_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authn(&state, &c).await?;
    let k = load_key(&state, &id).await?;
    let action = if k.session_policy.is_some() {
        "DeleteServiceAccount"
    } else {
        "DeleteAccessKey"
    };
    let a = require(&state, &c, a, action, &user_arn(&k.owner)).await?;
    guard_user(&state, &c, &a, &load_user(&state, &k.owner).await?).await?;
    run(
        &state,
        &a,
        IamCommand::DeleteAccessKey { access_key_id: id },
    )
    .await?;
    Ok(ok())
}

async fn set_key_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authn(&state, &c).await?;
    let k = load_key(&state, &id).await?;
    let a = require(&state, &c, a, "UpdateAccessKey", &user_arn(&k.owner)).await?;
    guard_user(&state, &c, &a, &load_user(&state, &k.owner).await?).await?;
    let b: StatusBody = parse(&c.body)?;
    let status = match b.status.as_str() {
        "active" => KeyStatus::Active,
        "inactive" => KeyStatus::Inactive,
        _ => {
            return Err(ApiError::bad_request(
                "status must be \"active\" or \"inactive\"",
            ));
        }
    };
    run(
        &state,
        &a,
        IamCommand::SetAccessKeyStatus {
            access_key_id: id,
            status,
        },
    )
    .await?;
    Ok(ok())
}

// ---------------------------------------------------------------- sessions

async fn list_sessions(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize_self_or(&state, &c, &name, "GetUser").await?;
    let owner = load_user(&state, &name).await?;
    let n = name.clone();
    let now = state.clock.now();
    let sessions = state.meta.read(move |v| v.sessions_of(&n)).await?;
    let list: Vec<_> = sessions
        .iter()
        .filter(|s| s.expires_at > now)
        .map(|s| {
            json!({
                "id": data_encoding::HEXLOWER.encode(&s.digest),
                "created_at": ts(s.created_at),
                "last_seen": ts(s.last_seen),
                "expires_at": ts(s.expires_at),
                "mfa": session_has_mfa(s, &owner),
                "source_ip": s.source_ip,
                "user_agent": s.user_agent,
                "current": s.digest == a.session.digest,
            })
        })
        .collect();
    Ok(axum::Json(json!({ "sessions": list })).into_response())
}

async fn revoke_session(
    State(state): State<Arc<AppState>>,
    Path(digest): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let me = authn(&state, &c).await?;
    let raw = data_encoding::HEXLOWER
        .decode(digest.as_bytes())
        .ok()
        .and_then(|v| <[u8; 32]>::try_from(v).ok())
        .ok_or_else(|| ApiError::bad_request("invalid session id"))?;
    let s = state
        .meta
        .read(move |v| v.session(&raw))
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "NoSuchEntity",
                "session does not exist",
            )
        })?;
    let a = if s.user == me.user.name && me.key.is_none() {
        me
    } else {
        require(&state, &c, me, "UpdateUser", &user_arn(&s.user)).await?
    };
    if s.user != a.user.name || a.key.is_some() {
        guard_user(&state, &c, &a, &load_user(&state, &s.user).await?).await?;
    }
    run(&state, &a, IamCommand::RevokeSession { digest: raw }).await?;
    Ok(ok())
}

// ---------------------------------------------------------------- groups

async fn list_groups(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    authorize(&state, &c, "ListGroups", &group_arn("*")).await?;
    let groups = state.meta.read(|v| v.groups()).await?;
    let list: Vec<_> = groups
        .iter()
        .map(|g| json!({"name": g.name, "created_at": ts(g.created_at), "members": g.members, "policies": g.policies}))
        .collect();
    Ok(axum::Json(json!({ "groups": list })).into_response())
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

async fn create_group(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authn(&state, &c).await?;
    let mut b: NameBody = parse(&c.body)?;
    b.name = new_name("group", &b.name).map_err(ApiError::bad_request)?;
    let a = require(&state, &c, a, "CreateGroup", &group_arn(&b.name)).await?;
    let groups = state.meta.read(|v| v.groups()).await?;
    refuse_lookalike(&b.name, groups.iter().map(|g| g.name.as_str()))?;
    run(
        &state,
        &a,
        IamCommand::CreateGroup {
            name: b.name.clone(),
            at: state.clock.now(),
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        axum::Json(json!({"status": "ok", "name": b.name})),
    )
        .into_response())
}

async fn get_group(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    authorize(&state, &c, "GetGroup", &group_arn(&name)).await?;
    name_ok("group", &name)?;
    let n = name.clone();
    let g = state
        .meta
        .read(move |v| v.group(&n))
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "NoSuchEntity",
                format!("group {name} does not exist"),
            )
        })?;
    Ok(axum::Json(json!({
        "name": g.name, "created_at": ts(g.created_at), "members": g.members, "policies": g.policies,
        "inline_policies": g.inline_policies.keys().collect::<Vec<_>>(),
    }))
    .into_response())
}

async fn delete_group(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "DeleteGroup", &group_arn(&name)).await?;
    guard_group(&state, c.ip, &a, &name, true).await?;
    run(&state, &a, IamCommand::DeleteGroup { name }).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct UserRef {
    user: String,
}

async fn add_member(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "AddUserToGroup", &group_arn(&name)).await?;
    guard_group(&state, c.ip, &a, &name, false).await?;
    let b: UserRef = parse(&c.body)?;
    guard_user(&state, &c, &a, &load_user(&state, &b.user).await?).await?;
    run(
        &state,
        &a,
        IamCommand::AddUserToGroup {
            user: b.user,
            group: name,
        },
    )
    .await?;
    Ok(ok())
}

async fn remove_member(
    State(state): State<Arc<AppState>>,
    Path((name, user)): Path<(String, String)>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "RemoveUserFromGroup", &group_arn(&name)).await?;
    guard_group(&state, c.ip, &a, &name, true).await?;
    guard_user(&state, &c, &a, &load_user(&state, &user).await?).await?;
    run(
        &state,
        &a,
        IamCommand::RemoveUserFromGroup { user, group: name },
    )
    .await?;
    Ok(ok())
}

async fn attach_group_policy(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "AttachGroupPolicy", &group_arn(&name)).await?;
    let b: PolicyRef = parse(&c.body)?;
    guard_policies(&state, c.ip, &a, vec![b.policy.clone()], false).await?;
    run(
        &state,
        &a,
        IamCommand::AttachPolicy {
            target: Target::Group(name),
            policy: b.policy,
        },
    )
    .await?;
    Ok(ok())
}

async fn detach_group_policy(
    State(state): State<Arc<AppState>>,
    Path((name, policy)): Path<(String, String)>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "DetachGroupPolicy", &group_arn(&name)).await?;
    guard_policies(&state, c.ip, &a, vec![policy.clone()], true).await?;
    run(
        &state,
        &a,
        IamCommand::DetachPolicy {
            target: Target::Group(name),
            policy,
        },
    )
    .await?;
    Ok(ok())
}

// ---------------------------------------------------------------- policies

fn attachments(
    users: &[UserRecord],
    groups: &[noglobe_iam::model::GroupRecord],
    policy: &str,
) -> (Vec<String>, Vec<String>) {
    (
        users
            .iter()
            .filter(|u| u.policies.contains(policy))
            .map(|u| u.name.clone())
            .collect(),
        groups
            .iter()
            .filter(|g| g.policies.contains(policy))
            .map(|g| g.name.clone())
            .collect(),
    )
}

async fn list_policies(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    authorize(&state, &c, "ListPolicies", &policy_arn("*")).await?;
    let (policies, users, groups) = state
        .meta
        .read(|v| Ok((v.policies()?, v.users()?, v.groups()?)))
        .await?;
    let list: Vec<_> = policies
        .iter()
        .map(|p| {
            let (u, g) = attachments(&users, &groups, &p.name);
            json!({
                "name": p.name, "builtin": p.builtin, "created_at": ts(p.created_at),
                "versions": p.versions.len(), "updated_at": p.versions.last().map(|v| ts(v.created_at)),
                "attached_users": u.len(), "attached_groups": g.len(),
            })
        })
        .collect();
    Ok(axum::Json(json!({ "policies": list })).into_response())
}

async fn get_policy(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    authorize(&state, &c, "GetPolicy", &policy_arn(&name)).await?;
    name_ok("policy", &name)?;
    let n = name.clone();
    let (p, users, groups) = state
        .meta
        .read(move |v| Ok((v.policy(&n)?, v.users()?, v.groups()?)))
        .await?;
    let p: PolicyRecord = p.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchEntity",
            format!("policy {name} does not exist"),
        )
    })?;
    let (u, g) = attachments(&users, &groups, &p.name);
    Ok(axum::Json(json!({
        "name": p.name, "builtin": p.builtin, "created_at": ts(p.created_at),
        "document": p.current(),
        "versions": p.versions.iter().map(|v| json!({"created_at": ts(v.created_at), "document": v.document})).collect::<Vec<_>>(),
        "attached_users": u, "attached_groups": g,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct PutPolicyBody {
    name: String,
    document: String,
}

async fn put_policy(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authn(&state, &c).await?;
    let mut b: PutPolicyBody = parse(&c.body)?;
    b.name = new_name("policy", &b.name).map_err(ApiError::bad_request)?;
    let n = b.name.clone();
    let exists = state.meta.read(move |v| v.policy(&n)).await?.is_some();
    let a = require(
        &state,
        &c,
        a,
        if exists {
            "CreatePolicyVersion"
        } else {
            "CreatePolicy"
        },
        &policy_arn(&b.name),
    )
    .await?;
    if let Err(e) = Policy::parse(&b.document, PolicyKind::Identity) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "MalformedPolicy",
            e.to_string(),
        ));
    }
    guard_policies(&state, c.ip, &a, vec![b.name.clone()], true).await?;
    guard_documents(&state, c.ip, &a, vec![b.document.clone()], false).await?;
    run(
        &state,
        &a,
        IamCommand::PutPolicy {
            name: b.name.clone(),
            document: b.document,
            at: state.clock.now(),
        },
    )
    .await?;
    Ok((
        if exists {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        axum::Json(json!({"status": "ok", "name": b.name})),
    )
        .into_response())
}

#[derive(Deserialize)]
struct ValidateBody {
    document: String,
}

/// What the policy engine understands: feeds the visual policy editor, so
/// the console never offers something the server would reject.
async fn policy_catalogue(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    authn(&state, &c).await?;
    let services: Vec<_> = policy::action::SERVICES
        .iter()
        .map(|(name, actions)| json!({"name": name, "actions": actions}))
        .collect();
    Ok(axum::Json(json!({
        "services": services,
        "operators": policy::condition::operator_names().collect::<Vec<_>>(),
        "condition_keys": policy::condition::KEYS,
        "variables": policy::glob::VARIABLES,
        "max_bytes": policy::document::MAX_IDENTITY_POLICY_BYTES,
    }))
    .into_response())
}

/// Pure syntax/semantics check for the policy editor (no data access).
async fn validate_policy(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    authn(&state, &c).await?;
    let b: ValidateBody = parse(&c.body)?;
    Ok(match Policy::parse(&b.document, PolicyKind::Identity) {
        Ok(_) => axum::Json(json!({"valid": true})).into_response(),
        Err(e) => axum::Json(json!({"valid": false, "path": e.path, "message": e.message}))
            .into_response(),
    })
}

async fn delete_policy(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authorize(&state, &c, "DeletePolicy", &policy_arn(&name)).await?;
    guard_policies(&state, c.ip, &a, vec![name.clone()], true).await?;
    run(&state, &a, IamCommand::DeletePolicy { name }).await?;
    Ok(ok())
}
