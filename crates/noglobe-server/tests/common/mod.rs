//! Shared helpers for the console API tests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod client;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use noglobe_core::id::ClusterId;
use noglobe_disk::FormatOptions;
use noglobe_iam::model::{Target, UserRecord};
use noglobe_iam::totp::{self, TotpSecret};
use noglobe_meta::Command;
use noglobe_meta::iam::IamCommand;
use noglobe_server::auth::SESSION_COOKIE;
use noglobe_server::identity::{self, RootPassword};
use noglobe_server::{AppState, Config, s3, startup};
use serde_json::{Value, json};
use tower::ServiceExt;

pub const ROOT_PW: &str = "correct horse battery staple";
pub const HOST: &str = "127.0.0.1:9000";

pub struct Env {
    pub _dirs: (tempfile::TempDir, tempfile::TempDir),
    pub state: Arc<AppState>,
}

pub async fn env_with(extra: &str, bootstrap: bool) -> Env {
    env_listen("127.0.0.1:0", extra, bootstrap).await
}

pub async fn env_listen(listen: &str, extra: &str, bootstrap: bool) -> Env {
    env_s3(listen, "", extra, bootstrap).await
}

/// `s3`: more lines for the section `[s3]`.
pub async fn env_s3(listen: &str, s3: &str, extra: &str, bootstrap: bool) -> Env {
    let disk = tempfile::tempdir().unwrap();
    let secrets = tempfile::tempdir().unwrap();
    noglobe_disk::format(
        disk.path(),
        &FormatOptions {
            cluster_id: ClusterId::generate(),
            confirm_path: disk.path().to_path_buf(),
        },
    )
    .unwrap();
    let toml = format!(
        "[s3]\nlisten = \"{listen}\"\nregion = \"us-east-1\"\n{s3}\n[admin]\nlisten = \"127.0.0.1:0\"\n[[disk]]\npath = {:?}\n[security]\nmaster_key_file = {:?}\n{extra}",
        disk.path().display().to_string(),
        secrets.path().join("master.key").display().to_string(),
    );
    let config = Config::parse(&toml).unwrap();
    if bootstrap {
        identity::bootstrap(&config, "root", RootPassword::Given(ROOT_PW.into()))
            .await
            .unwrap();
    }
    // After bootstrap, the metadata redb files may take a moment to unlock as the
    // bootstrap's background tasks finish dropping. Retry briefly before giving up.
    let (stores, meta) = {
        let mut opened = None;
        for attempt in 0..100u32 {
            match startup::open_stores(&config) {
                Ok(stores) => match identity::open_group(stores[0].disk()).await {
                    Ok(meta) => {
                        opened = Some((stores, meta));
                        break;
                    }
                    Err(e) if attempt < 99 && format!("{e:?}").contains("already open") => {
                        drop(stores);
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                    Err(e) => panic!("opening metadata group: {e:?}"),
                },
                Err(e) if attempt < 99 && format!("{e:?}").contains("already open") => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(e) => panic!("opening stores: {e:?}"),
            }
        }
        opened.expect("stores and metadata group opened")
    };
    let ident = identity::load(&config, &meta).await.unwrap();
    Env {
        _dirs: (disk, secrets),
        state: Arc::new(AppState::new(config, stores, meta, ident)),
    }
}

pub async fn env() -> Env {
    env_with("[auth]\nip_threshold = 1000\n", true).await
}

#[derive(Debug)]
pub struct Resp {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub json: Value,
}

impl Resp {
    pub fn cookie(&self) -> Option<String> {
        let v = self.headers.get(header::SET_COOKIE)?.to_str().ok()?;
        let tok = v
            .strip_prefix(&format!("{SESSION_COOKIE}="))?
            .split(';')
            .next()?;
        (!tok.is_empty()).then(|| tok.to_string())
    }
    pub fn csrf(&self) -> String {
        self.json["csrf_token"].as_str().unwrap().to_string()
    }
}

#[derive(Default, Clone)]
pub struct Opts {
    pub cookie: Option<String>,
    pub csrf: Option<String>,
    pub origin: Option<&'static str>,
    pub no_origin: bool,
    pub ip: Option<&'static str>,
    /// Additional `name=value` cookie.
    pub extra_cookie: Option<String>,
    pub host: Option<&'static str>,
}

pub async fn call(e: &Env, method: &str, path: &str, body: Value, o: Opts) -> Resp {
    let mut b = Request::builder()
        .method(method)
        .uri(format!("/_noglobe{path}"))
        .header(header::HOST, o.host.unwrap_or(HOST));
    if !o.no_origin {
        b = b.header(header::ORIGIN, o.origin.unwrap_or("http://127.0.0.1:9000"));
    }
    if let Some(c) = &o.cookie {
        b = b.header(header::COOKIE, format!("theme=dark; {SESSION_COOKIE}={c}"));
    }
    if let Some(c) = &o.extra_cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(c) = &o.csrf {
        b = b.header("x-csrf-token", c);
    }
    let body = if method == "GET" {
        String::new()
    } else {
        body.to_string()
    };
    let mut req = b
        .header(header::CONTENT_LENGTH, body.len())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    if let Some(ip) = o.ip {
        req.extensions_mut().insert(ConnectInfo(
            format!("{ip}:5555").parse::<SocketAddr>().unwrap(),
        ));
    }
    let r = s3::router(e.state.clone()).oneshot(req).await.unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Resp {
        status,
        headers,
        json,
    }
}

pub fn with(cookie: &str, csrf: &str) -> Opts {
    Opts {
        cookie: Some(cookie.into()),
        csrf: Some(csrf.into()),
        ..Opts::default()
    }
}

pub async fn login(e: &Env, user: &str, pw: &str) -> Resp {
    call(
        e,
        "POST",
        "/v1/auth/login",
        json!({"user": user, "password": pw}),
        Opts::default(),
    )
    .await
}

pub fn unix(e: &Env) -> u64 {
    u64::try_from(e.state.clock.now().0 / 1_000_000_000).unwrap()
}

/// Root: login → forced MFA enrollment → full session. Returns (cookie, csrf, secret).
pub async fn root_full_session(e: &Env) -> (String, String, TotpSecret) {
    full_session(e, "root", ROOT_PW).await
}

/// Log in and complete the forced MFA enrollment. Returns (cookie, csrf, secret).
pub async fn full_session(e: &Env, user: &str, pw: &str) -> (String, String, TotpSecret) {
    let r = login(e, user, pw).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    assert_eq!(r.json["status"], "mfa_enrollment_required");
    let (pending, csrf) = (r.cookie().unwrap(), r.csrf());
    let s = call(
        e,
        "POST",
        "/v1/auth/mfa/enroll/start",
        json!({}),
        with(&pending, &csrf),
    )
    .await;
    assert_eq!(s.status, StatusCode::OK, "{:?}", s.json);
    assert!(
        s.json["otpauth_uri"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/")
    );
    let secret = TotpSecret::from_bytes(
        data_encoding::BASE32_NOPAD
            .decode(s.json["secret"].as_str().unwrap().as_bytes())
            .unwrap(),
    );
    let code = totp::code_at(&secret, unix(e));
    let f = call(
        e,
        "POST",
        "/v1/auth/mfa/enroll/finish",
        json!({"enrollment_token": s.json["enrollment_token"], "code": code}),
        with(&pending, &csrf),
    )
    .await;
    assert_eq!(f.status, StatusCode::OK, "{:?}", f.json);
    assert_eq!(f.json["recovery_codes"].as_array().unwrap().len(), 10);
    let full = f.cookie().unwrap();
    assert_ne!(full, pending, "session rotated after MFA");
    // The pending session is gone.
    let old = call(
        e,
        "GET",
        "/v1/auth/session",
        json!({}),
        Opts {
            cookie: Some(pending),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(old.status, StatusCode::UNAUTHORIZED);
    (full, f.csrf(), secret)
}

pub async fn meta_iam(e: &Env, c: IamCommand) {
    e.state.meta.write(Command::Iam(c)).await.unwrap().unwrap();
}

pub async fn create_user(e: &Env, name: &str, pw: &str, policy: Option<&str>) {
    let mut u = UserRecord::new(name, e.state.clock.now());
    let pw = pw.to_string();
    u.password_hash = Some(
        tokio::task::spawn_blocking(move || {
            noglobe_iam::password::hash(&pw, noglobe_iam::password::HashParams::default())
        })
        .await
        .unwrap()
        .unwrap(),
    );
    meta_iam(e, IamCommand::CreateUser { user: Box::new(u) }).await;
    if let Some(p) = policy {
        meta_iam(
            e,
            IamCommand::AttachPolicy {
                target: Target::User(name.into()),
                policy: p.into(),
            },
        )
        .await;
    }
}
