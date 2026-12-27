//! Security overview for the console: every credential and session of the
//! deployment in one place, so nothing has to be hunted down user by user.
//! Changes go through the endpoints in [`crate::iam_api`].

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::response::IntoResponse;
use axum::routing::get;
use noglobe_iam::model::{KeyStatus, UserRecord, UserStatus};
use serde_json::json;

use crate::auth::{ApiResult, Authed, authorize_admin, session_has_mfa};
use crate::iam_api::{authn, key_json, split, ts, user_arn};
use crate::state::AppState;

/// Access keys older than this should be rotated.
const KEY_ROTATION_NANOS: i64 = 90 * 24 * 3600 * 1_000_000_000;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/security/overview", get(overview))
        .route("/v1/security/keys", get(keys))
        .route("/v1/security/sessions", get(sessions))
}

async fn admin(state: &AppState, req: Request, action: &str) -> ApiResult<Authed> {
    let c = split(state, req).await?;
    let a = authn(state, &c).await?;
    authorize_admin(state, &a, c.ip, action, &user_arn("*")).await?;
    Ok(a)
}

async fn overview(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    admin(&state, req, "iam:ListUsers").await?;
    let now = state.clock.now();
    let sharing = state.config.s3.sharing;
    let (users, keys, sessions, providers, linked, public) = state
        .meta
        .read(move |v| {
            let users = v.users()?;
            let (mut keys, mut sessions) = (Vec::new(), Vec::new());
            for u in &users {
                keys.extend(v.access_keys_of(&u.name)?);
                sessions.extend(v.sessions_of(&u.name)?);
            }
            let linked: Vec<String> = v
                .external_identities()?
                .into_iter()
                .map(|e| e.user)
                .collect();
            let mut public = Vec::new();
            for b in v.buckets()?.into_iter().filter(|_| sharing) {
                if let Some(e) = crate::s3::sharing::exposure(v, &b.name)? {
                    public.push(json!({"bucket": b.name.as_str(), "all": e == "all"}));
                }
            }
            let providers = v.identity_providers()?;
            Ok((users, keys, sessions, providers, linked, public))
        })
        .await?;
    let names = |f: &dyn Fn(&&UserRecord) -> bool| -> Vec<&str> {
        users.iter().filter(f).map(|u| u.name.as_str()).collect()
    };
    let active = |u: &&UserRecord| u.status == UserStatus::Active;
    // Provider users authenticate, including any second factor, elsewhere.
    let without_mfa =
        names(&|u| active(u) && u.password_hash.is_some() && u.mfa_devices.is_empty());
    let old: Vec<_> = keys
        .iter()
        .filter(|k| k.status == KeyStatus::Active && now.0 - k.created_at.0 > KEY_ROTATION_NANOS)
        .map(|k| k.access_key_id.as_str())
        .collect();
    // Those with a policy of their own are limited by it.
    let root_keys = keys
        .iter()
        .filter(|k| k.session_policy.is_none())
        .filter(|k| users.iter().any(|u| u.is_root && u.name == k.owner))
        .count();
    Ok(axum::Json(json!({
        "users": {
            "total": users.len(),
            "with_mfa": users.iter().filter(|u| !u.mfa_devices.is_empty()).count(),
            "without_mfa": without_mfa,
            "locked": names(&|u| u.locked_until.is_some_and(|t| t > now)),
            "disabled": names(&|u| u.status == UserStatus::Disabled),
            "external": linked.len(),
        },
        "keys": {
            "active": keys.iter().filter(|k| k.status == KeyStatus::Active).count(),
            "total": keys.len(),
            "old": old,
            "root": root_keys,
        },
        "sessions": sessions.iter().filter(|s| s.expires_at > now && s.mfa_satisfied).count(),
        "providers": {
            "total": providers.len(),
            "enabled": providers.iter().filter(|p| p.enabled).count(),
        },
        "public": public,
        "transport": {
            "tls": state.config.s3.tls_cert_file.is_some(),
            "proxied": state.config.auth.console_without_tls,
            "loopback": state.config.s3.listen.ip().is_loopback(),
        },
        "limits": {
            "lockout_threshold": state.config.auth.lockout_threshold,
            "lockout_duration_secs": state.config.auth.lockout_duration_secs,
            "idle_timeout_secs": state.config.auth.idle_timeout_secs,
            "session_lifetime_secs": state.config.auth.session_lifetime_secs,
        },
    }))
    .into_response())
}

async fn keys(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    admin(&state, req, "iam:ListAccessKeys").await?;
    let mut keys = state
        .meta
        .read(|v| {
            let mut all = Vec::new();
            for u in v.users()? {
                all.extend(v.access_keys_of(&u.name)?);
            }
            Ok(all)
        })
        .await?;
    keys.sort_by_key(|k| std::cmp::Reverse(k.created_at));
    let list: Vec<_> = keys.iter().map(key_json).collect();
    Ok(axum::Json(json!({ "keys": list })).into_response())
}

async fn sessions(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let me = admin(&state, req, "iam:ListUsers").await?;
    let now = state.clock.now();
    let mut all = state
        .meta
        .read(|v| {
            let mut all = Vec::new();
            for u in v.users()? {
                for s in v.sessions_of(&u.name)? {
                    all.push((session_has_mfa(&s, &u), s));
                }
            }
            Ok(all)
        })
        .await?;
    all.retain(|(_, s)| s.expires_at > now && s.mfa_satisfied);
    all.sort_by_key(|(_, s)| std::cmp::Reverse(s.last_seen));
    let list: Vec<_> = all
        .iter()
        .map(|(mfa, s)| {
            json!({
                "id": data_encoding::HEXLOWER.encode(&s.digest),
                "user": s.user,
                "created_at": ts(s.created_at),
                "last_seen": ts(s.last_seen),
                "expires_at": ts(s.expires_at),
                "mfa": mfa,
                "source_ip": s.source_ip,
                "user_agent": s.user_agent,
                "current": s.digest == me.session.digest,
            })
        })
        .collect();
    Ok(axum::Json(json!({ "sessions": list })).into_response())
}
