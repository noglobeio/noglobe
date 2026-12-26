//! IAM administration API: permissions, root protection, keys, groups,
//! policies, sessions.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::http::StatusCode;
use common::*;
use noglobe_iam::model::ACCESS_KEY_PURPOSE;
use serde_json::{Value, json};

const ALICE_PW: &str = "violet-harbor-lantern-91";
const OPS_PW: &str = "granite-meadow-signal-47";

async fn root(e: &Env) -> (String, String) {
    let (c, x, _) = root_full_session(e).await;
    (c, x)
}

async fn as_(e: &Env, m: &str, p: &str, body: Value, s: &(String, String)) -> Resp {
    call(e, m, p, body, with(&s.0, &s.1)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn users_lifecycle_and_permissions() {
    let e = env().await;
    let r = root(&e).await;
    // Weak password and bad names are rejected.
    let w = as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "alice", "password": "password123!"}),
        &r,
    )
    .await;
    assert_eq!(w.json["error"], "WeakPassword");
    let bad = as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "a/b", "password": ALICE_PW}),
        &r,
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    let c = as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "alice", "password": ALICE_PW, "policies": ["ReadOnly"]}),
        &r,
    )
    .await;
    assert_eq!(c.status, StatusCode::CREATED, "{:?}", c.json);
    let dup = as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "alice", "password": ALICE_PW}),
        &r,
    )
    .await;
    assert_eq!(dup.status, StatusCode::CONFLICT);

    let list = as_(&e, "GET", "/v1/iam/users", json!({}), &r).await;
    let names: Vec<_> = list.json["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["alice", "root"]);
    assert!(
        list.json.to_string().find("argon2").is_none(),
        "no password hashes in responses"
    );

    // Alice (read-only) cannot administer, but can see herself.
    let a = login(&e, "alice", ALICE_PW).await;
    let s = (a.cookie().unwrap(), a.csrf());
    assert_eq!(
        as_(&e, "GET", "/v1/iam/users", json!({}), &s).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        as_(&e, "GET", "/v1/iam/users/root", json!({}), &s)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let me = as_(&e, "GET", "/v1/iam/users/alice", json!({}), &s).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json["is_self"], true);

    // Disable → login refused; enable → works again.
    assert_eq!(
        as_(
            &e,
            "POST",
            "/v1/iam/users/alice/status",
            json!({"status": "disabled"}),
            &r
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        login(&e, "alice", ALICE_PW).await.status,
        StatusCode::UNAUTHORIZED
    );
    as_(
        &e,
        "POST",
        "/v1/iam/users/alice/status",
        json!({"status": "active"}),
        &r,
    )
    .await;
    assert_eq!(login(&e, "alice", ALICE_PW).await.status, StatusCode::OK);

    // Admin password reset revokes the user's sessions.
    let a = login(&e, "alice", ALICE_PW).await;
    let reset = as_(
        &e,
        "POST",
        "/v1/iam/users/alice/password",
        json!({"password": "a-brand-new-passphrase"}),
        &r,
    )
    .await;
    assert_eq!(reset.status, StatusCode::OK, "{:?}", reset.json);
    let gone = call(
        &e,
        "GET",
        "/v1/auth/session",
        json!({}),
        Opts {
            cookie: a.cookie(),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        login(&e, "alice", "a-brand-new-passphrase").await.status,
        StatusCode::OK
    );

    // Root cannot delete or disable itself; mutations need CSRF.
    assert_eq!(
        as_(&e, "DELETE", "/v1/iam/users/root", json!({}), &r)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        as_(
            &e,
            "POST",
            "/v1/iam/users/root/status",
            json!({"status": "disabled"}),
            &r
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let no_csrf = call(
        &e,
        "DELETE",
        "/v1/iam/users/alice",
        json!({}),
        Opts {
            cookie: Some(r.0.clone()),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn iam_admin_cannot_take_over_root() {
    let e = env().await;
    let r = root(&e).await;
    as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "ops", "password": OPS_PW, "policies": ["IamAdmin"]}),
        &r,
    )
    .await;
    // IamAdmin holds iam:* → MFA enrollment is forced at login.
    assert_eq!(
        login(&e, "ops", OPS_PW).await.json["status"],
        "mfa_enrollment_required"
    );
    let (c, x, _) = full_session(&e, "ops", OPS_PW).await;
    let o = (c, x);
    for (m, p, b) in [
        (
            "POST",
            "/v1/iam/users/root/password",
            json!({"password": "taken-over-passphrase"}),
        ),
        ("POST", "/v1/iam/users/root/mfa/reset", json!({})),
        ("POST", "/v1/iam/users/root/keys", json!({})),
        (
            "DELETE",
            "/v1/iam/users/root/policies/ConsoleAdmin",
            json!({}),
        ),
    ] {
        let res = as_(&e, m, p, b, &o).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{m} {p}: {:?}", res.json);
    }
    assert_eq!(
        login(&e, "root", ROOT_PW).await.status,
        StatusCode::OK,
        "root password unchanged"
    );
    // No self-delete / self-MFA-reset.
    assert_eq!(
        as_(&e, "DELETE", "/v1/iam/users/ops", json!({}), &o)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        as_(&e, "POST", "/v1/iam/users/ops/mfa/reset", json!({}), &o)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // But ops administers normal users, including MFA reset.
    as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "bob", "password": "copper-river-quartz-58", "policies": ["IamAdmin"]}),
        &o,
    )
    .await;
    full_session(&e, "bob", "copper-river-quartz-58").await;
    assert_eq!(
        login(&e, "bob", "copper-river-quartz-58").await.json["status"],
        "mfa_required"
    );
    assert_eq!(
        as_(&e, "POST", "/v1/iam/users/bob/mfa/reset", json!({}), &o)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        login(&e, "bob", "copper-river-quartz-58").await.json["status"],
        "mfa_enrollment_required"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_keys_secret_once_limits_and_sealing() {
    let e = env().await;
    let r = root(&e).await;
    as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "alice", "password": ALICE_PW}),
        &r,
    )
    .await;
    let k1 = as_(
        &e,
        "POST",
        "/v1/iam/users/alice/keys",
        json!({"description": "backup job"}),
        &r,
    )
    .await;
    assert_eq!(k1.status, StatusCode::CREATED, "{:?}", k1.json);
    let id = k1.json["access_key_id"].as_str().unwrap().to_string();
    let secret_key = k1.json["secret_key"].as_str().unwrap().to_string();
    assert!(id.starts_with("NK") && id.len() == 20);
    assert_eq!(secret_key.len(), 40);

    // Stored sealed under the master key, bound to the key id.
    let rec = e
        .state
        .meta
        .read({
            let id = id.clone();
            move |v| v.access_key(&id)
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        !rec.sealed_secret
            .windows(secret_key.len())
            .any(|w| w == secret_key.as_bytes())
    );
    let opened = noglobe_iam::secret::open(
        &e.state.identity.master_keys,
        ACCESS_KEY_PURPOSE,
        id.as_bytes(),
        &rec.sealed_secret,
    )
    .unwrap();
    assert_eq!(opened, secret_key.as_bytes());

    // Listing never returns secrets.
    let list = as_(&e, "GET", "/v1/iam/users/alice/keys", json!({}), &r).await;
    assert!(!list.json.to_string().contains(&secret_key));
    assert_eq!(list.json["access_keys"][0]["description"], "backup job");

    // Two personal keys max; service accounts (with a policy) are separate.
    as_(&e, "POST", "/v1/iam/users/alice/keys", json!({}), &r).await;
    assert_eq!(
        as_(&e, "POST", "/v1/iam/users/alice/keys", json!({}), &r)
            .await
            .status,
        StatusCode::CONFLICT
    );
    let pol = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:GetObject","Resource":"arn:noglobe:s3:::logs/*"}]}"#;
    let sa = as_(
        &e,
        "POST",
        "/v1/iam/users/alice/keys",
        json!({"policy": pol, "expires_in_days": 30}),
        &r,
    )
    .await;
    assert_eq!(sa.status, StatusCode::CREATED, "{:?}", sa.json);
    assert_eq!(sa.json["service_account"], true);
    assert!(sa.json["expires_at"].is_i64());
    let badpol = as_(
        &e,
        "POST",
        "/v1/iam/users/alice/keys",
        json!({"policy": "{\"Version\":\"x\"}"}),
        &r,
    )
    .await;
    assert_eq!(badpol.json["error"], "MalformedPolicy");

    // Deactivate, delete; deleting the user cascades the remaining keys.
    assert_eq!(
        as_(
            &e,
            "POST",
            &format!("/v1/iam/keys/{id}/status"),
            json!({"status": "inactive"}),
            &r
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        as_(&e, "DELETE", &format!("/v1/iam/keys/{id}"), json!({}), &r)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        as_(&e, "DELETE", "/v1/iam/users/alice", json!({}), &r)
            .await
            .status,
        StatusCode::OK
    );
    assert!(
        e.state
            .meta
            .read(|v| v.access_keys_of("alice"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn groups_policies_and_simulation() {
    let e = env().await;
    let r = root(&e).await;
    as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "alice", "password": ALICE_PW}),
        &r,
    )
    .await;

    // Validation endpoint reports the JSON path of the problem.
    let v = as_(&e, "POST", "/v1/iam/policy-check", json!({"document": r#"{"Version":"2012-10-17","Statement":[{"Effect":"Maybe","Action":"s3:GetObject","Resource":"*"}]}"#}), &r).await;
    assert_eq!(v.json["valid"], false);
    assert!(
        v.json["path"].as_str().unwrap().contains("Effect"),
        "{:?}",
        v.json
    );

    let doc = r#"{"Version":"2012-10-17","Statement":[{"Sid":"Logs","Effect":"Allow","Action":["s3:GetObject","s3:ListBucket"],"Resource":["arn:noglobe:s3:::logs","arn:noglobe:s3:::logs/*"]}]}"#;
    let p = as_(
        &e,
        "POST",
        "/v1/iam/policies",
        json!({"name": "LogsRead", "document": doc}),
        &r,
    )
    .await;
    assert_eq!(p.status, StatusCode::CREATED, "{:?}", p.json);
    let bad = as_(
        &e,
        "POST",
        "/v1/iam/policies",
        json!({"name": "Bad", "document": "{}"}),
        &r,
    )
    .await;
    assert_eq!(bad.json["error"], "MalformedPolicy");
    // Built-in policies are read-only.
    let builtin = as_(
        &e,
        "POST",
        "/v1/iam/policies",
        json!({"name": "ReadOnly", "document": doc}),
        &r,
    )
    .await;
    assert_eq!(builtin.status, StatusCode::CONFLICT, "{:?}", builtin.json);

    as_(
        &e,
        "POST",
        "/v1/iam/groups",
        json!({"name": "analysts"}),
        &r,
    )
    .await;
    assert_eq!(
        as_(
            &e,
            "POST",
            "/v1/iam/groups/analysts/policies",
            json!({"policy": "LogsRead"}),
            &r
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        as_(
            &e,
            "POST",
            "/v1/iam/groups/analysts/members",
            json!({"user": "alice"}),
            &r
        )
        .await
        .status,
        StatusCode::OK
    );

    let sim = as_(&e, "POST", "/v1/iam/simulate", json!({"user": "alice", "action": "s3:GetObject", "resource": "arn:noglobe:s3:::logs/2026/app.log"}), &r).await;
    assert_eq!(sim.json["allowed"], true, "{:?}", sim.json);
    assert_eq!(sim.json["matched"][0]["policy"], "LogsRead");

    let detail = as_(&e, "GET", "/v1/iam/policies/LogsRead", json!({}), &r).await;
    assert_eq!(detail.json["attached_groups"], json!(["analysts"]));
    assert_eq!(
        as_(&e, "DELETE", "/v1/iam/policies/LogsRead", json!({}), &r)
            .await
            .status,
        StatusCode::CONFLICT,
        "attached policy cannot be deleted"
    );
    assert_eq!(
        as_(&e, "DELETE", "/v1/iam/groups/analysts", json!({}), &r)
            .await
            .status,
        StatusCode::CONFLICT,
        "non-empty group"
    );

    // New version replaces the document; history kept.
    let v2 = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:GetObject","Resource":"arn:noglobe:s3:::logs/*"}]}"#;
    assert_eq!(
        as_(
            &e,
            "POST",
            "/v1/iam/policies",
            json!({"name": "LogsRead", "document": v2}),
            &r
        )
        .await
        .status,
        StatusCode::OK
    );
    let detail = as_(&e, "GET", "/v1/iam/policies/LogsRead", json!({}), &r).await;
    assert_eq!(detail.json["versions"].as_array().unwrap().len(), 2);

    as_(
        &e,
        "DELETE",
        "/v1/iam/groups/analysts/members/alice",
        json!({}),
        &r,
    )
    .await;
    as_(
        &e,
        "DELETE",
        "/v1/iam/groups/analysts/policies/LogsRead",
        json!({}),
        &r,
    )
    .await;
    assert_eq!(
        as_(&e, "DELETE", "/v1/iam/policies/LogsRead", json!({}), &r)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        as_(&e, "DELETE", "/v1/iam/groups/analysts", json!({}), &r)
            .await
            .status,
        StatusCode::OK
    );
    let list = as_(&e, "GET", "/v1/iam/policies", json!({}), &r).await;
    assert_eq!(
        list.json["policies"].as_array().unwrap().len(),
        noglobe_iam::policy::builtin::ALL.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_list_and_revoke() {
    let e = env().await;
    let r = root(&e).await;
    as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "alice", "password": ALICE_PW, "policies": ["ReadOnly"]}),
        &r,
    )
    .await;
    let a1 = login(&e, "alice", ALICE_PW).await;
    let a2 = login(&e, "alice", ALICE_PW).await;
    let s1 = (a1.cookie().unwrap(), a1.csrf());

    // Alice sees her own sessions, with the current one marked.
    let list = as_(&e, "GET", "/v1/iam/users/alice/sessions", json!({}), &s1).await;
    let sessions = list.json["sessions"].as_array().unwrap().clone();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions.iter().filter(|s| s["current"] == true).count(), 1);
    // …but not root's.
    assert_eq!(
        as_(&e, "GET", "/v1/iam/users/root/sessions", json!({}), &s1)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // She revokes her other session.
    let other = sessions.iter().find(|s| s["current"] == false).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        as_(
            &e,
            "DELETE",
            &format!("/v1/iam/sessions/{other}"),
            json!({}),
            &s1
        )
        .await
        .status,
        StatusCode::OK
    );
    let gone = call(
        &e,
        "GET",
        "/v1/auth/session",
        json!({}),
        Opts {
            cookie: a2.cookie(),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);

    // Root revokes alice's remaining session; alice cannot revoke root's.
    let root_sessions = as_(&e, "GET", "/v1/iam/users/root/sessions", json!({}), &r).await;
    let root_id = root_sessions.json["sessions"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        as_(
            &e,
            "DELETE",
            &format!("/v1/iam/sessions/{root_id}"),
            json!({}),
            &s1
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let mine = as_(&e, "GET", "/v1/iam/users/alice/sessions", json!({}), &r).await;
    let id = mine.json["sessions"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        as_(
            &e,
            "DELETE",
            &format!("/v1/iam/sessions/{id}"),
            json!({}),
            &r
        )
        .await
        .status,
        StatusCode::OK
    );
    let gone = call(
        &e,
        "GET",
        "/v1/auth/session",
        json!({}),
        Opts {
            cookie: Some(s1.0),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
}

const MFA_ONLY: &str = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"iam:*","Resource":"*","Condition":{"Bool":{"aws:MultiFactorAuthPresent":"true"}}}]}"#;

/// A password-only session must never count as MFA: neither for the
/// `aws:MultiFactorAuthPresent` condition nor after a later promotion.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn password_only_session_never_administers() {
    let e = env().await;
    let r = root(&e).await;
    let p = as_(
        &e,
        "POST",
        "/v1/iam/policies",
        json!({"name": "MfaOnly", "document": MFA_ONLY}),
        &r,
    )
    .await;
    assert_eq!(p.status, StatusCode::CREATED, "{:?}", p.json);

    // 1. Allowed only with MFA: a password-only session is refused.
    let c = as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "carol", "password": ALICE_PW, "policies": ["MfaOnly", "ReadOnly"]}),
        &r,
    )
    .await;
    assert_eq!(c.status, StatusCode::CREATED, "{:?}", c.json);
    let l = login(&e, "carol", ALICE_PW).await;
    assert_eq!(l.json["status"], "ok", "{:?}", l.json);
    let carol = (l.cookie().unwrap(), l.csrf());
    let res = as_(&e, "GET", "/v1/iam/users", json!({}), &carol).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN, "{:?}", res.json);
    let own = as_(&e, "GET", "/v1/iam/users/carol/sessions", json!({}), &carol).await;
    assert_eq!(own.json["sessions"][0]["mfa"], false);

    // 2. Promoted to IAM admin while signed in without MFA: still refused.
    as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "dave", "password": ALICE_PW, "policies": ["ReadOnly"]}),
        &r,
    )
    .await;
    let l = login(&e, "dave", ALICE_PW).await;
    assert_eq!(l.json["status"], "ok");
    let dave = (l.cookie().unwrap(), l.csrf());
    as_(
        &e,
        "POST",
        "/v1/iam/users/dave/policies",
        json!({"policy": "ConsoleAdmin"}),
        &r,
    )
    .await;
    for (m, path, b) in [
        ("GET", "/v1/iam/users", json!({})),
        ("GET", "/v1/system/info", json!({})),
        ("POST", "/v1/iam/groups", json!({"name": "g"})),
        (
            "POST",
            "/v1/iam/simulate",
            json!({"user": "dave", "action": "s3:GetObject", "resource": "*"}),
        ),
    ] {
        let res = as_(&e, m, path, b, &dave).await;
        assert_eq!(
            res.status,
            StatusCode::FORBIDDEN,
            "{m} {path}: {:?}",
            res.json
        );
        assert_eq!(res.json["error"], "MfaEnrollmentRequired", "{m} {path}");
    }
}

/// Voluntary enrollment: needs the current password, signs out the other
/// sessions, and the new session counts as MFA.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn self_service_mfa_enrollment() {
    let e = env().await;
    let r = root(&e).await;
    as_(
        &e,
        "POST",
        "/v1/iam/policies",
        json!({"name": "MfaOnly", "document": MFA_ONLY}),
        &r,
    )
    .await;
    let c = as_(
        &e,
        "POST",
        "/v1/iam/users",
        json!({"name": "carol", "password": ALICE_PW, "policies": ["MfaOnly", "ReadOnly"]}),
        &r,
    )
    .await;
    assert_eq!(c.status, StatusCode::CREATED, "{:?}", c.json);
    let other = login(&e, "carol", ALICE_PW).await;
    let l = login(&e, "carol", ALICE_PW).await;
    let s = (l.cookie().unwrap(), l.csrf());

    let start = "/v1/auth/mfa/enroll/start";
    assert_eq!(
        as_(&e, "POST", start, json!({}), &s).await.status,
        StatusCode::BAD_REQUEST
    );
    let wrong = as_(
        &e,
        "POST",
        start,
        json!({"current_password": "not-the-password-1"}),
        &s,
    )
    .await;
    assert_eq!(wrong.json["error"], "InvalidCredentials");
    let st = as_(&e, "POST", start, json!({"current_password": ALICE_PW}), &s).await;
    assert_eq!(st.status, StatusCode::OK, "{:?}", st.json);

    let secret = noglobe_iam::totp::TotpSecret::from_bytes(
        data_encoding::BASE32_NOPAD
            .decode(st.json["secret"].as_str().unwrap().as_bytes())
            .unwrap(),
    );
    let code = noglobe_iam::totp::code_at(&secret, unix(&e));
    let f = as_(
        &e,
        "POST",
        "/v1/auth/mfa/enroll/finish",
        json!({"enrollment_token": st.json["enrollment_token"], "code": code}),
        &s,
    )
    .await;
    assert_eq!(f.status, StatusCode::OK, "{:?}", f.json);
    assert_eq!(f.json["recovery_codes"].as_array().unwrap().len(), 10);

    // Every earlier session is gone, the new one satisfies MFA policies.
    for old in [other.cookie(), Some(s.0.clone())] {
        let gone = call(
            &e,
            "GET",
            "/v1/auth/session",
            json!({}),
            Opts {
                cookie: old,
                ..Opts::default()
            },
        )
        .await;
        assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
    }
    let n = (f.cookie().unwrap(), f.csrf());
    assert_eq!(
        as_(&e, "GET", "/v1/iam/users", json!({}), &n).await.status,
        StatusCode::OK
    );
    let own = as_(&e, "GET", "/v1/iam/users/carol/sessions", json!({}), &n).await;
    assert_eq!(own.json["sessions"][0]["mfa"], true);
    // From now on the second factor is asked at sign-in; no second device.
    assert_eq!(
        login(&e, "carol", ALICE_PW).await.json["status"],
        "mfa_required"
    );
    let again = as_(&e, "POST", start, json!({"current_password": ALICE_PW}), &n).await;
    assert_eq!(again.json["error"], "MfaAlreadyEnrolled");
}

/// Everything the catalogue offers must be accepted by the validator, and
/// names used by helper endpoints stay available as policy names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policy_catalogue_matches_the_engine() {
    let e = env().await;
    let r = root(&e).await;
    let c = as_(&e, "GET", "/v1/iam/policy-catalogue", json!({}), &r).await;
    assert_eq!(c.status, StatusCode::OK, "{:?}", c.json);
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect()
    };
    let mut docs = Vec::new();
    for svc in c.json["services"].as_array().unwrap() {
        let name = svc["name"].as_str().unwrap();
        let actions: Vec<_> = strings(&svc["actions"])
            .iter()
            .map(|a| format!("{name}:{a}"))
            .collect();
        docs.push(json!({"Effect": "Allow", "Action": actions, "Resource": "*"}));
    }
    for mut key in strings(&c.json["condition_keys"]) {
        if key.ends_with('/') {
            key.push_str("team");
        }
        docs.push(json!({"Effect": "Allow", "Action": "*", "Resource": "*", "Condition": {"Null": {key: "true"}}}));
    }
    for op in strings(&c.json["operators"]) {
        let (key, val) = match op.as_str() {
            "Bool" | "Null" => ("aws:SecureTransport", "true"),
            o if o.contains("Ip") => ("aws:SourceIp", "10.0.0.0/8"),
            o if o.starts_with("Date") => ("aws:CurrentTime", "2027-01-01T00:00:00Z"),
            o if o.starts_with("Numeric") => ("s3:max-keys", "10"),
            _ => ("s3:prefix", "a"),
        };
        docs.push(json!({"Effect": "Deny", "NotAction": "s3:Get*", "NotResource": "arn:noglobe:s3:::b/*", "Condition": {op: {key: [val]}}}));
    }
    assert!(docs.len() > 30);
    for st in docs {
        let doc = json!({"Version": "2012-10-17", "Statement": [st]}).to_string();
        let v = as_(
            &e,
            "POST",
            "/v1/iam/policy-check",
            json!({"document": doc}),
            &r,
        )
        .await;
        assert_eq!(v.json["valid"], true, "{doc}: {:?}", v.json);
    }

    let doc = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"*"}]}"#;
    for name in ["validate", "catalogue", "new"] {
        as_(
            &e,
            "POST",
            "/v1/iam/policies",
            json!({"name": name, "document": doc}),
            &r,
        )
        .await;
        let g = as_(
            &e,
            "GET",
            &format!("/v1/iam/policies/{name}"),
            json!({}),
            &r,
        )
        .await;
        assert_eq!(g.json["name"], name, "{:?}", g.json);
        assert_eq!(g.json["versions"][0]["document"], doc);
    }
}

/// Whoever manages users must not become more than that: not by giving
/// themselves rights, and not by taking over somebody who has them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_hands_out_administrative_rights_they_lack() {
    let e = env().await;
    let r = root(&e).await;
    let ok = |res: Resp, what: &str| assert!(res.status.is_success(), "{what}: {:?}", res.json);
    let user = |name: &str, p: &str| json!({"name": name, "password": OPS_PW, "policies": [p]});
    let policy = |name: &str, statement: Value| {
        let document = json!({"Version": "2012-10-17", "Statement": [statement]}).to_string();
        json!({"name": name, "document": document})
    };
    let admin = json!({"Effect": "Allow", "Action": "admin:*", "Resource": "*"});
    for (path, body) in [
        ("users", user("ivy", "IamAdmin")),
        ("users", user("cora", "ConsoleAdmin")),
        ("users", user("sam", "SecurityAudit")),
        ("groups", json!({"name": "admins"})),
        ("groups/admins/policies", json!({"policy": "ConsoleAdmin"})),
        ("policies", policy("Operators", admin.clone())),
        (
            "policies",
            policy(
                "NoDisks",
                json!({"Effect": "Deny", "Action": "admin:ManageDisks", "Resource": "*"}),
            ),
        ),
        ("users/ivy/policies", json!({"policy": "NoDisks"})),
    ] {
        ok(
            as_(&e, "POST", &format!("/v1/iam/{path}"), body, &r).await,
            path,
        );
    }
    let (c, x, _) = full_session(&e, "ivy", OPS_PW).await;
    let ivy = (c, x);

    for (m, path, body) in [
        // Giving rights to herself, to somebody new, or through a group.
        (
            "POST",
            "users/ivy/policies",
            json!({"policy": "ConsoleAdmin"}),
        ),
        ("POST", "users/ivy/policies", json!({"policy": "Operators"})),
        ("POST", "users", user("puppet", "ConsoleAdmin")),
        (
            "POST",
            "users",
            json!({"name": "puppet", "password": OPS_PW, "groups": ["admins"]}),
        ),
        ("POST", "groups/admins/members", json!({"user": "ivy"})),
        // Writing them into a policy: wildcards, exclusions, conditions.
        ("POST", "policies", policy("New", admin)),
        (
            "POST",
            "policies",
            policy(
                "New",
                json!({"Effect": "Allow", "Action": "*", "Resource": "*"}),
            ),
        ),
        (
            "POST",
            "policies",
            policy(
                "New",
                json!({"Effect": "Allow", "NotAction": "s3:*", "NotResource": "arn:noglobe:s3:::x"}),
            ),
        ),
        (
            "POST",
            "policies",
            policy(
                "New",
                json!({"Effect": "Allow", "Action": "admin:Configure*", "Resource": "arn:noglobe:admin:::*",
                       "Condition": {"IpAddress": {"aws:SourceIp": "192.0.2.1"}}}),
            ),
        ),
        // Getting rid of what limits her, or of the policies of others.
        ("DELETE", "users/ivy/policies/NoDisks", json!({})),
        ("DELETE", "policies/NoDisks", json!({})),
        (
            "POST",
            "policies",
            policy(
                "NoDisks",
                json!({"Effect": "Allow", "Action": "s3:GetObject", "Resource": "*"}),
            ),
        ),
        ("DELETE", "groups/admins/policies/ConsoleAdmin", json!({})),
        ("DELETE", "groups/admins", json!({})),
        // Taking over an administrator.
        ("POST", "users/cora/password", json!({"password": ALICE_PW})),
        ("POST", "users/cora/mfa/reset", json!({})),
        ("POST", "users/cora/keys", json!({})),
        ("POST", "users/cora/status", json!({"status": "disabled"})),
        ("DELETE", "users/cora/policies/ConsoleAdmin", json!({})),
        ("DELETE", "users/cora", json!({})),
    ] {
        let res = as_(&e, m, &format!("/v1/iam/{path}"), body, &ivy).await;
        assert_eq!(
            res.status,
            StatusCode::FORBIDDEN,
            "{m} {path}: {:?}",
            res.json
        );
        assert!(
            res.json["message"]
                .to_string()
                .contains("do not have yourself"),
            "{m} {path}: {:?}",
            res.json
        );
    }
    // Her work goes on: storage rights, and rights that she has.
    for (path, body) in [
        ("users", user("bob", "ReadOnly")),
        ("users/bob/policies", json!({"policy": "ReadWrite"})),
        ("users", user("ines", "IamAdmin")),
        ("users/ines/password", json!({"password": ALICE_PW})),
        ("groups", json!({"name": "readers"})),
        ("groups/readers/policies", json!({"policy": "ReadOnly"})),
        ("groups/readers/members", json!({"user": "bob"})),
        (
            "policies",
            policy(
                "Team",
                json!({"Effect": "Allow", "Action": ["s3:*", "iam:List*"], "Resource": "*"}),
            ),
        ),
    ] {
        ok(
            as_(&e, "POST", &format!("/v1/iam/{path}"), body, &ivy).await,
            path,
        );
    }

    // The console learns what each of them may use.
    let may = async |s: &(String, String)| -> Vec<String> {
        let v = as_(&e, "GET", "/v1/auth/session", json!({}), s).await;
        serde_json::from_value(v.json["permissions"].clone()).unwrap()
    };
    let has = |list: &[String], a: &str| list.iter().any(|x| x == a);
    let list = may(&ivy).await;
    assert!(has(&list, "iam:CreateUser") && !has(&list, "admin:ConfigureIdentity"));
    let b = login(&e, "bob", OPS_PW).await;
    assert!(may(&(b.cookie().unwrap(), b.csrf())).await.is_empty());
    let (c, x, _) = full_session(&e, "sam", OPS_PW).await;
    let list = may(&(c, x)).await;
    assert!(has(&list, "iam:ListUsers") && has(&list, "admin:ServerInfo"));
    assert!(
        !list
            .iter()
            .any(|a| a.contains("Create") || a.contains("Set"))
    );
    // A right on one's own user alone: also behind a second factor, from the
    // first sign-in on.
    let own = json!({"Effect": "Allow", "Action": "iam:CreateAccessKey",
                     "Resource": "arn:noglobe:iam:::user/${aws:username}"});
    for (path, body) in [
        ("policies", policy("OwnKeys", own)),
        ("users", user("max", "OwnKeys")),
        ("users/max/policies", json!({"policy": "ReadOnly"})),
    ] {
        ok(
            as_(&e, "POST", &format!("/v1/iam/{path}"), body, &r).await,
            path,
        );
    }
    let status = login(&e, "max", OPS_PW).await.json["status"].clone();
    assert_eq!(status, "mfa_enrollment_required");
    let (c, x, _) = full_session(&e, "max", OPS_PW).await;
    let max = (c, x);
    assert_eq!(may(&max).await, ["iam:CreateAccessKey"]);
    ok(
        as_(&e, "POST", "/v1/iam/users/max/keys", json!({}), &max).await,
        "own key",
    );
    let other = as_(&e, "POST", "/v1/iam/users/bob/keys", json!({}), &max).await;
    assert_eq!(other.status, StatusCode::FORBIDDEN);
    let (c, x, _) = full_session(&e, "cora", OPS_PW).await;
    assert_eq!(may(&(c, x)).await.len(), may(&r).await.len() - 1); // console:Login
}
