//! Console authentication API: sessions, MFA, CSRF, lockout, headers.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use http_body_util::BodyExt;
use noglobe_iam::totp::{self, TotpSecret};
use noglobe_meta::iam::IamCommand;
use noglobe_server::s3;
use serde_json::json;
use tower::ServiceExt;

/// A path with something in the place of every parameter.
fn fill(path: &str) -> String {
    let part = |p: &str| match p {
        "{id}" => "1".to_owned(),
        p if p.starts_with('{') => "data".to_owned(),
        p => p.to_owned(),
    };
    path.split('/').map(part).collect::<Vec<_>>().join("/")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_reachable_without_a_session() {
    let e = env().await;
    // What needs no session: signing in, and this has tests of its own.
    let open = ["/auth/login", "/auth/providers"];
    for (m, p) in routes() {
        if open.contains(&p.as_str()) || p.starts_with("/auth/sso/") {
            continue;
        }
        let (m, p) = (m.to_uppercase(), format!("/v1{}?key=a&id=1", fill(&p)));
        let (m, p) = (m.as_str(), p.as_str());
        let r = call(&e, m, p, json!({}), Opts::default()).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {p}: {:?}", r.json);
        // Forged cookie: same answer.
        let r = call(
            &e,
            m,
            p,
            json!({}),
            Opts {
                cookie: Some("A".repeat(43)),
                ..Opts::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {p} forged");
    }
    // Security headers on API responses.
    let r = call(&e, "GET", "/v1/auth/session", json!({}), Opts::default()).await;
    for h in [
        "content-security-policy",
        "x-frame-options",
        "x-content-type-options",
        "referrer-policy",
        "cache-control",
    ] {
        assert!(r.headers.contains_key(h), "missing {h}");
    }
    assert_eq!(r.headers["cache-control"], "no-store");
    // Health stays public.
    let req = Request::builder()
        .uri("/_noglobe/health/live")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        s3::router(e.state.clone())
            .oneshot(req)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_origin_and_missing_origin_posts_are_refused() {
    let e = env().await;
    let evil = Opts {
        origin: Some("https://evil.example"),
        ..Opts::default()
    };
    let r = call(
        &e,
        "POST",
        "/v1/auth/login",
        json!({"user":"root","password":ROOT_PW}),
        evil,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = call(
        &e,
        "POST",
        "/v1/auth/login",
        json!({"user":"root","password":ROOT_PW}),
        Opts {
            no_origin: true,
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn root_must_enroll_mfa_and_csrf_is_enforced() {
    let e = env().await;
    // Pending session cannot use full routes.
    let r = login(&e, "root", ROOT_PW).await;
    let cookie = r.json["status"]
        .as_str()
        .map(|_| r.cookie().unwrap())
        .unwrap();
    assert!(
        r.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("HttpOnly; SameSite=Strict")
    );
    let s = call(
        &e,
        "POST",
        "/v1/iam/simulate",
        json!({}),
        with(&cookie, &r.csrf()),
    )
    .await;
    assert_eq!(s.json["error"], "MfaRequired");

    let (full, csrf, _) = root_full_session(&e).await;
    let s = call(
        &e,
        "GET",
        "/v1/auth/session",
        json!({}),
        Opts {
            cookie: Some(full.clone()),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(s.json["status"], "ok");
    assert_eq!(s.json["is_root"], true);

    // CSRF: missing or wrong token refused; another session's token refused.
    let no = call(
        &e,
        "POST",
        "/v1/auth/logout",
        json!({}),
        Opts {
            cookie: Some(full.clone()),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(no.status, StatusCode::FORBIDDEN);
    let wrong = call(
        &e,
        "POST",
        "/v1/auth/logout",
        json!({}),
        with(&full, &r.csrf()),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);

    let out = call(&e, "POST", "/v1/auth/logout", json!({}), with(&full, &csrf)).await;
    assert_eq!(out.status, StatusCode::OK);
    assert!(
        out.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let after = call(
        &e,
        "GET",
        "/v1/auth/session",
        json!({}),
        Opts {
            cookie: Some(full),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn totp_login_replay_and_recovery_codes() {
    let e = env().await;
    let r = login(&e, "root", ROOT_PW).await;
    let pending = r.cookie().unwrap();
    let s = call(
        &e,
        "POST",
        "/v1/auth/mfa/enroll/start",
        json!({}),
        with(&pending, &r.csrf()),
    )
    .await;
    let secret = TotpSecret::from_bytes(
        data_encoding::BASE32_NOPAD
            .decode(s.json["secret"].as_str().unwrap().as_bytes())
            .unwrap(),
    );
    let enroll_code = totp::code_at(&secret, unix(&e));
    let f = call(
        &e,
        "POST",
        "/v1/auth/mfa/enroll/finish",
        json!({"enrollment_token": s.json["enrollment_token"], "code": enroll_code}),
        with(&pending, &r.csrf()),
    )
    .await;
    let codes: Vec<String> = f.json["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();

    // Second enrollment refused.
    let again = call(
        &e,
        "POST",
        "/v1/auth/mfa/enroll/start",
        json!({}),
        with(&f.cookie().unwrap(), &f.csrf()),
    )
    .await;
    assert_eq!(again.status, StatusCode::CONFLICT);

    // Login now needs the code; the enrollment code cannot be replayed.
    let l = login(&e, "root", ROOT_PW).await;
    assert_eq!(l.json["status"], "mfa_required");
    let (c, x) = (l.cookie().unwrap(), l.csrf());
    let replay = call(
        &e,
        "POST",
        "/v1/auth/mfa",
        json!({"code": enroll_code}),
        with(&c, &x),
    )
    .await;
    assert_eq!(replay.status, StatusCode::UNAUTHORIZED);
    let bad = call(
        &e,
        "POST",
        "/v1/auth/mfa",
        json!({"code": "000000"}),
        with(&c, &x),
    )
    .await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    // More than one step: the clock of a virtual machine may be set back by
    // seconds at any time, and then the next code would be the used one.
    e.state.clock.advance_secs(45);
    let good = call(
        &e,
        "POST",
        "/v1/auth/mfa",
        json!({"code": totp::code_at(&secret, unix(&e))}),
        with(&c, &x),
    )
    .await;
    assert_eq!(good.status, StatusCode::OK, "{:?}", good.json);
    assert_ne!(good.cookie().unwrap(), c);

    // Recovery code: works once (formatting-insensitive), then never again.
    for (i, expect) in [StatusCode::OK, StatusCode::UNAUTHORIZED]
        .into_iter()
        .enumerate()
    {
        let l = login(&e, "root", ROOT_PW).await;
        let code = if i == 0 {
            codes[0].to_uppercase()
        } else {
            codes[0].clone()
        };
        let r = call(
            &e,
            "POST",
            "/v1/auth/mfa",
            json!({"recovery_code": code}),
            with(&l.cookie().unwrap(), &l.csrf()),
        )
        .await;
        assert_eq!(r.status, expect, "attempt {i}: {:?}", r.json);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn generic_errors_lockout_and_unlock() {
    let e = env().await;
    create_user(&e, "alice", "alice-has-a-long-pass", Some("ReadOnly")).await;
    let unknown = login(&e, "nobody", "whatever-password-1").await;
    let wrong = login(&e, "alice", "not-her-password-x").await;
    assert_eq!(unknown.status, wrong.status);
    assert_eq!(unknown.json, wrong.json, "no user enumeration");

    // Read-only user: no admin rights, so MFA is not forced.
    let ok = login(&e, "alice", "alice-has-a-long-pass").await;
    assert_eq!(ok.json["status"], "ok");

    for _ in 0..10 {
        login(&e, "alice", "not-her-password-x").await;
    }
    let locked = login(&e, "alice", "alice-has-a-long-pass").await;
    assert_eq!(
        locked.status,
        StatusCode::UNAUTHORIZED,
        "locked account refuses even the right password"
    );
    assert_eq!(locked.json, wrong.json, "lock is not revealed");
    e.state.clock.advance_secs(15 * 60 + 1);
    assert_eq!(
        login(&e, "alice", "alice-has-a-long-pass").await.status,
        StatusCode::OK
    );

    // No console:Login permission → refused after a correct password.
    create_user(&e, "writer", "writer-has-a-long-pass", Some("WriteOnly")).await;
    assert_eq!(
        login(&e, "writer", "writer-has-a-long-pass").await.status,
        StatusCode::FORBIDDEN
    );
    // Disabled users cannot sign in.
    meta_iam(
        &e,
        IamCommand::SetUserStatus {
            name: "alice".into(),
            status: noglobe_iam::model::UserStatus::Disabled,
        },
    )
    .await;
    assert_eq!(
        login(&e, "alice", "alice-has-a-long-pass").await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ip_throttling_with_retry_after() {
    let e = env_with("[auth]\nip_threshold = 1\n", true).await;
    let from = |ip| Opts {
        ip: Some(ip),
        ..Opts::default()
    };
    // Build the exponential back-off up to several seconds, stepping the clock
    // past each block but staying inside the failure window, so the next failure
    // is counted. A multi-second block keeps the check below from racing real
    // time on a slow machine; the first block is only one second.
    for _ in 0..4 {
        let r = call(
            &e,
            "POST",
            "/v1/auth/login",
            json!({"user":"x","password":"wrong-password-1"}),
            from("10.0.0.7"),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        e.state.clock.advance_secs(5);
    }
    // The block is now eight seconds, set from the latest clock value.
    let r = call(
        &e,
        "POST",
        "/v1/auth/login",
        json!({"user":"root","password":ROOT_PW}),
        from("10.0.0.7"),
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key(header::RETRY_AFTER));
    // Another address is unaffected.
    let r = call(
        &e,
        "POST",
        "/v1/auth/login",
        json!({"user":"root","password":ROOT_PW}),
        from("10.0.0.8"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_and_absolute_expiry() {
    let e = env().await;
    create_user(&e, "alice", "alice-has-a-long-pass", Some("ReadOnly")).await;
    let get = |c: String| Opts {
        cookie: Some(c),
        ..Opts::default()
    };
    let c = login(&e, "alice", "alice-has-a-long-pass")
        .await
        .cookie()
        .unwrap();
    e.state.clock.advance_secs(29 * 60);
    assert_eq!(
        call(&e, "GET", "/v1/auth/session", json!({}), get(c.clone()))
            .await
            .status,
        StatusCode::OK
    );
    e.state.clock.advance_secs(31 * 60);
    assert_eq!(
        call(&e, "GET", "/v1/auth/session", json!({}), get(c))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    // Absolute lifetime (12 h) even with activity every 20 minutes.
    let c = login(&e, "alice", "alice-has-a-long-pass")
        .await
        .cookie()
        .unwrap();
    for _ in 0..36 {
        e.state.clock.advance_secs(20 * 60);
        call(&e, "GET", "/v1/auth/session", json!({}), get(c.clone())).await;
    }
    e.state.clock.advance_secs(60);
    assert_eq!(
        call(&e, "GET", "/v1/auth/session", json!({}), get(c))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn password_change_revokes_other_sessions() {
    let e = env().await;
    create_user(&e, "alice", "alice-has-a-long-pass", Some("ReadOnly")).await;
    let a = login(&e, "alice", "alice-has-a-long-pass").await;
    let b = login(&e, "alice", "alice-has-a-long-pass").await;
    let (ca, xa) = (a.cookie().unwrap(), a.csrf());
    let weak = call(
        &e,
        "POST",
        "/v1/auth/password",
        json!({"current_password":"alice-has-a-long-pass","new_password":"password123!"}),
        with(&ca, &xa),
    )
    .await;
    assert_eq!(weak.json["error"], "WeakPassword");
    let wrong = call(
        &e,
        "POST",
        "/v1/auth/password",
        json!({"current_password":"nope-nope-nope","new_password":"a-new-strong-phrase"}),
        with(&ca, &xa),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    let ok = call(
        &e,
        "POST",
        "/v1/auth/password",
        json!({"current_password":"alice-has-a-long-pass","new_password":"a-new-strong-phrase"}),
        with(&ca, &xa),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.json);
    let get = |c: String| Opts {
        cookie: Some(c),
        ..Opts::default()
    };
    assert_eq!(
        call(
            &e,
            "GET",
            "/v1/auth/session",
            json!({}),
            get(b.cookie().unwrap())
        )
        .await
        .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&e, "GET", "/v1/auth/session", json!({}), get(ca))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            &e,
            "GET",
            "/v1/auth/session",
            json!({}),
            get(ok.cookie().unwrap())
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        login(&e, "alice", "a-new-strong-phrase").await.status,
        StatusCode::OK
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policy_simulator() {
    let e = env().await;
    create_user(&e, "alice", "alice-has-a-long-pass", Some("ReadOnly")).await;
    let (c, x, _) = root_full_session(&e).await;
    let sim = |action: &str| json!({"user":"alice","action":action,"resource":"arn:noglobe:s3:::photos/a.jpg"});
    let r = call(
        &e,
        "POST",
        "/v1/iam/simulate",
        sim("s3:GetObject"),
        with(&c, &x),
    )
    .await;
    assert_eq!(r.json["allowed"], true, "{:?}", r.json);
    assert_eq!(r.json["matched"][0]["policy"], "ReadOnly");
    let r = call(
        &e,
        "POST",
        "/v1/iam/simulate",
        sim("s3:PutObject"),
        with(&c, &x),
    )
    .await;
    assert_eq!(r.json["allowed"], false);
    assert_eq!(r.json["reason"], "ImplicitDeny");
    let r = call(&e, "POST", "/v1/iam/simulate", sim("s3:Nope"), with(&c, &x)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // The spelling of AWS means the same, and a misspelled resource is an error.
    for (resource, status) in [
        ("arn:aws:s3:::photos/a.jpg", StatusCode::OK),
        ("photos/a.jpg", StatusCode::BAD_REQUEST),
    ] {
        let q = json!({"user":"alice","action":"s3:GetObject","resource":resource});
        let r = call(&e, "POST", "/v1/iam/simulate", q, with(&c, &x)).await;
        assert_eq!(r.status, status);
        assert_eq!(r.json["allowed"] == true, status == StatusCode::OK);
    }

    // alice herself may not simulate.
    let a = login(&e, "alice", "alice-has-a-long-pass").await;
    let r = call(
        &e,
        "POST",
        "/v1/iam/simulate",
        sim("s3:GetObject"),
        with(&a.cookie().unwrap(), &a.csrf()),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refuses_before_bootstrap_and_without_tls_off_loopback() {
    let e = env_with("", false).await;
    let r = login(&e, "root", ROOT_PW).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.json["error"], "NotBootstrapped");

    let e = env_listen("0.0.0.0:0", "", true).await;
    let r = login(&e, "root", ROOT_PW).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "TlsRequired");

    // Allowed once something protects the connection.
    let e = env_listen("0.0.0.0:0", "[auth]\nconsole_without_tls = true\n", true).await;
    let r = login(&e, "root", ROOT_PW).await;
    assert_eq!(r.status, StatusCode::OK);
}

async fn get_raw(e: &Env, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let req = Request::builder()
        .uri(path)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let r = s3::router(e.state.clone()).oneshot(req).await.unwrap();
    let (s, h) = (r.status(), r.headers().clone());
    (
        s,
        h,
        r.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn console_is_served_with_security_headers() {
    let e = env().await;
    let (s, h, _) = get_raw(&e, "/_noglobe/console").await;
    assert_eq!(s, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(h[header::LOCATION], "/_noglobe/console/");
    // Path traversal and dotfiles never resolve.
    for p in [
        "/_noglobe/console/../../Cargo.toml",
        "/_noglobe/console/%2e%2e/x",
        "/_noglobe/console/.env",
        "/_noglobe/console/nope.js",
    ] {
        let (s, _, _) = get_raw(&e, p).await;
        assert!(
            s == StatusCode::NOT_FOUND
                || s == StatusCode::SERVICE_UNAVAILABLE
                || s == StatusCode::BAD_REQUEST,
            "{p}: {s}"
        );
    }
    let (s, h, body) = get_raw(&e, "/_noglobe/console/").await;
    assert!(h.contains_key("content-security-policy"));
    assert_eq!(h["x-frame-options"], "DENY");
    if !noglobe_console::is_built() {
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(String::from_utf8_lossy(&body).contains("Console not built"));
        return;
    }
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["cache-control"], "no-store");
    let html = String::from_utf8(body).unwrap();
    assert!(
        !html.contains("<script>"),
        "no inline scripts (CSP script-src 'self')"
    );
    // Client-side routes fall back to index.html.
    let (s, _, deep) = get_raw(&e, "/_noglobe/console/account").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(String::from_utf8(deep).unwrap(), html);
    // Hashed assets are immutable.
    let js = html
        .split("src=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let (s, h, _) = get_raw(&e, js).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert!(h["cache-control"].to_str().unwrap().contains("immutable"));
}

/// Every route of the console API, as the source code defines them.
fn routes() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
        let f = f.unwrap().path();
        // The second port has routes of its own, for monitoring.
        if f.extension().is_none_or(|e| e != "rs") || f.ends_with("admin.rs") {
            continue;
        }
        let text = std::fs::read_to_string(f).unwrap();
        for part in text.split(".route(").skip(1) {
            let Some(path) = part.trim_start().strip_prefix("\"/v1") else {
                continue;
            };
            let (path, rest) = path.split_once('"').unwrap();
            // Up to the bracket that closes the call.
            let mut depth = 1;
            let end = rest.find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth == 0
            });
            let rest = &rest[..end.unwrap()];
            let known = out.len();
            for m in ["get", "post", "put", "delete"] {
                let used = |sep: &str| rest.contains(&format!("{sep}{m}("));
                if used(" ") || used(".") || used("::") {
                    out.push((m.to_owned(), path.to_owned()));
                }
            }
            assert!(out.len() > known, "no method of {path}: {rest}");
        }
    }
    assert!(out.len() > 80, "{}", out.len());
    out
}

fn description() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../docs/api/openapi.json")).unwrap()
}

/// docs/api/openapi.json names every route.
#[test]
fn the_api_description_is_complete() {
    let spec = description();
    let paths = spec["paths"].as_object().unwrap();
    let same = |a: &str, b: &str| {
        let (a, b): (Vec<_>, Vec<_>) = (a.split('/').collect(), b.split('/').collect());
        a.len() == b.len()
            && a.iter()
                .zip(&b)
                .all(|(a, b)| a == b || (a.starts_with('{') && b.starts_with('{')))
    };
    for (method, path) in routes() {
        let known = paths
            .iter()
            .any(|(p, ops)| same(p, &path) && ops.get(&method).is_some());
        assert!(
            known,
            "{method} {path} is missing from docs/api/openapi.json"
        );
    }
}
