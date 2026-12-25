//! Single sign-on against a mock identity provider: the whole flow, forged
//! tokens, account takeover attempts and provider administration.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair,
};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect};
use axum::routing::{get, post};
use common::*;
use data_encoding::BASE64URL_NOPAD as B64;
use noglobe_iam::model::{Target, UserRecord, UserStatus};
use noglobe_iam::token;
use noglobe_meta::iam::IamCommand;
use noglobe_server::AppState;
use noglobe_server::sso::FLOW_COOKIE;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sign {
    Es256,
    Rs256,
    /// Signed by a key that is not published, under a published key id.
    WrongKey,
    /// `alg: none`, empty signature.
    None,
    /// HMAC keyed with the published public key (algorithm confusion).
    Hs256,
    /// ES256 signature, but the payload was changed afterwards.
    Tampered,
}

struct Cfg {
    sign: Sign,
    ec: EcdsaKeyPair,
    kid: String,
    /// Merged into the ID token; `null` removes a claim.
    claims: Value,
    userinfo: Value,
    /// Merged into the discovery document.
    discovery: Value,
    codes: HashMap<String, (String, String)>,
    token_requests: Vec<(Option<String>, HashMap<String, String>)>,
}

struct Idp {
    issuer: String,
    app: Arc<AppState>,
    rsa: RsaKeyPair,
    cfg: Mutex<Cfg>,
}

fn new_ec() -> EcdsaKeyPair {
    EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap()
}

impl Idp {
    async fn start(e: &Env) -> Arc<Idp> {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let idp = Arc::new(Idp {
            issuer: format!("http://{}/realm", l.local_addr().unwrap()),
            app: e.state.clone(),
            rsa: RsaKeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap(),
            cfg: Mutex::new(Cfg {
                sign: Sign::Es256,
                ec: new_ec(),
                kid: "k1".into(),
                claims: json!({}),
                userinfo: Value::Null,
                discovery: json!({}),
                codes: HashMap::new(),
                token_requests: vec![],
            }),
        });
        let app = Router::new()
            .route("/realm/.well-known/openid-configuration", get(discovery))
            .route("/realm/jwks", get(jwks))
            .route("/realm/token", post(token_endpoint))
            .route("/realm/userinfo", get(userinfo))
            .route(
                "/realm/moved",
                get(|| async { Redirect::to("/realm/jwks") }),
            )
            .route("/realm/huge", get(|| async { " ".repeat(3 << 20) }))
            .with_state(idp.clone());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        idp
    }

    fn set(&self, f: impl FnOnce(&mut Cfg)) {
        f(&mut self.cfg.lock().unwrap());
    }

    fn claims(&self, v: Value) {
        self.set(|c| c.claims = v);
    }

    /// The person approves at the provider: returns the authorization code.
    fn authorize(&self, url: &str) -> (HashMap<String, String>, String) {
        let q: HashMap<String, String> = reqwest::Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        let code = token::new_token();
        self.set(|c| {
            c.codes.insert(
                code.clone(),
                (q["nonce"].clone(), q["code_challenge"].clone()),
            );
        });
        (q, code)
    }

    fn id_token(&self, c: &Cfg, nonce: &str) -> String {
        let now = self.app.clock.now().0 / 1_000_000_000;
        let mut claims = json!({
            "iss": self.issuer, "aud": "noglobe", "sub": "subject-1", "nonce": nonce,
            "iat": now, "exp": now + 300, "preferred_username": "dana", "groups": ["storage"],
        });
        merge(&mut claims, &c.claims);
        let alg = match c.sign {
            Sign::Rs256 => "RS256",
            Sign::None => "none",
            Sign::Hs256 => "HS256",
            _ => "ES256",
        };
        let kid = if c.sign == Sign::Rs256 { "rsa" } else { &c.kid };
        let head = B64.encode(json!({"alg": alg, "kid": kid}).to_string().as_bytes());
        let msg = format!("{head}.{}", B64.encode(claims.to_string().as_bytes()));
        let rng = SystemRandom::new();
        let sig = match c.sign {
            Sign::Es256 | Sign::Tampered => {
                c.ec.sign(&rng, msg.as_bytes()).unwrap().as_ref().to_vec()
            }
            Sign::WrongKey => new_ec()
                .sign(&rng, msg.as_bytes())
                .unwrap()
                .as_ref()
                .to_vec(),
            Sign::Rs256 => {
                let mut s = vec![0; self.rsa.public_modulus_len()];
                self.rsa
                    .sign(&RSA_PKCS1_SHA256, &rng, msg.as_bytes(), &mut s)
                    .unwrap();
                s
            }
            Sign::None => vec![],
            Sign::Hs256 => {
                let k = aws_lc_rs::hmac::Key::new(
                    aws_lc_rs::hmac::HMAC_SHA256,
                    c.ec.public_key().as_ref(),
                );
                aws_lc_rs::hmac::sign(&k, msg.as_bytes()).as_ref().to_vec()
            }
        };
        if c.sign == Sign::Tampered {
            claims["sub"] = json!("somebody-else");
            let body = B64.encode(claims.to_string().as_bytes());
            return format!("{head}.{body}.{}", B64.encode(&sig));
        }
        format!("{msg}.{}", B64.encode(&sig))
    }
}

fn merge(into: &mut Value, from: &Value) {
    for (k, v) in from.as_object().unwrap() {
        if v.is_null() {
            into.as_object_mut().unwrap().remove(k);
        } else {
            into[k] = v.clone();
        }
    }
}

async fn discovery(State(i): State<Arc<Idp>>) -> axum::Json<Value> {
    let b = &i.issuer;
    let mut d = json!({
        "issuer": b,
        "authorization_endpoint": format!("{b}/authorize?tenant=1"),
        "token_endpoint": format!("{b}/token"),
        "jwks_uri": format!("{b}/jwks"),
        "userinfo_endpoint": format!("{b}/userinfo"),
        "id_token_signing_alg_values_supported": ["ES256", "RS256", "HS256"],
        "code_challenge_methods_supported": ["S256"],
    });
    merge(&mut d, &i.cfg.lock().unwrap().discovery);
    axum::Json(d)
}

async fn jwks(State(i): State<Arc<Idp>>) -> axum::Json<Value> {
    let c = i.cfg.lock().unwrap();
    let p = c.ec.public_key().as_ref().to_vec();
    let rsa = i.rsa.public_key();
    let n = rsa.modulus().big_endian_without_leading_zero().to_vec();
    axum::Json(json!({"keys": [
        {"kty": "EC", "crv": "P-256", "use": "sig", "kid": c.kid, "alg": "ES256",
         "x": B64.encode(&p[1..33]), "y": B64.encode(&p[33..])},
        {"kty": "RSA", "use": "sig", "kid": "rsa", "n": B64.encode(&n), "e": "AQAB"},
        {"kty": "RSA", "use": "sig", "kid": "weak", "n": B64.encode(&n[..128]), "e": "AQAB"},
        {"kty": "something-new", "kid": "x"},
    ]}))
}

async fn token_endpoint(
    State(i): State<Arc<Idp>>,
    h: HeaderMap,
    body: String,
) -> axum::response::Response {
    let f: HashMap<String, String> = reqwest::Url::parse(&format!("http://x/?{body}"))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    let mut c = i.cfg.lock().unwrap();
    let auth = h
        .get(header::AUTHORIZATION)
        .map(|v| v.to_str().unwrap().to_string());
    c.token_requests.push((auth, f.clone()));
    let known = c.codes.remove(&f["code"]);
    let ok = known.filter(|(_, ch)| B64.encode(&token::digest(&f["code_verifier"])) == *ch);
    let Some((nonce, _)) = ok else {
        return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant"}"#).into_response();
    };
    axum::Json(
        json!({"id_token": i.id_token(&c, &nonce), "access_token": "at-1", "token_type": "Bearer"}),
    )
    .into_response()
}

async fn userinfo(State(i): State<Arc<Idp>>, h: HeaderMap) -> axum::response::Response {
    if h.get(header::AUTHORIZATION)
        .is_none_or(|v| v != "Bearer at-1")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    axum::Json(i.cfg.lock().unwrap().userinfo.clone()).into_response()
}

// ---------------------------------------------------------------- helpers

struct Admin {
    cookie: String,
    csrf: String,
}

impl Admin {
    async fn root(e: &Env) -> Admin {
        let (cookie, csrf, _) = root_full_session(e).await;
        Admin { cookie, csrf }
    }
    async fn call(&self, e: &Env, m: &str, p: &str, b: Value) -> Resp {
        call(e, m, p, b, with(&self.cookie, &self.csrf)).await
    }
}

async fn group(e: &Env, name: &str, policy: &str) {
    meta_iam(
        e,
        IamCommand::CreateGroup {
            name: name.into(),
            at: e.state.clock.now(),
        },
    )
    .await;
    meta_iam(
        e,
        IamCommand::AttachPolicy {
            target: Target::Group(name.into()),
            policy: policy.into(),
        },
    )
    .await;
}

fn body(idp: &Idp) -> Value {
    json!({
        "id": "corp", "display_name": "Corp SSO", "enabled": true, "issuer": idp.issuer,
        "client_id": "noglobe", "client_secret": "s3cret/+ value", "scopes": ["profile", "openid"],
        "username_claim": "preferred_username", "groups_claim": "groups",
        "group_mappings": {"storage": ["readers"]}, "create_users": true,
    })
}

fn without_id(mut b: Value) -> Value {
    b.as_object_mut().unwrap().remove("id");
    b
}

/// Environment with a mock provider configured through the API as root.
async fn setup() -> (Env, Arc<Idp>, Admin) {
    let e = env().await;
    let idp = Idp::start(&e).await;
    group(&e, "readers", "ReadOnly").await;
    let a = Admin::root(&e).await;
    let r = a
        .call(&e, "POST", "/v1/iam/identity-providers", body(&idp))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.json);
    (e, idp, a)
}

/// `(authorization URL, flow cookie)`.
async fn start(e: &Env, id: &str) -> (String, String) {
    let r = call(
        e,
        "POST",
        &format!("/v1/auth/sso/{id}/start"),
        json!({}),
        Opts::default(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    let c = r.headers[header::SET_COOKIE].to_str().unwrap();
    for attr in [
        "Secure",
        "HttpOnly",
        "SameSite=Lax",
        "Path=/",
        "Max-Age=600",
    ] {
        assert!(c.contains(attr), "{c}");
    }
    (
        r.json["authorization_url"].as_str().unwrap().to_string(),
        c.split(';').next().unwrap().to_string(),
    )
}

struct Landed {
    location: String,
    session: Option<String>,
}

async fn callback(e: &Env, id: &str, query: &str, flow: Option<&str>) -> Landed {
    let r = call(
        e,
        "GET",
        &format!("/v1/auth/sso/{id}/callback?{query}"),
        json!({}),
        Opts {
            no_origin: true,
            extra_cookie: flow.map(Into::into),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let cookies: Vec<&str> = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert!(
        cookies
            .iter()
            .any(|c| c.starts_with(&format!("{FLOW_COOKIE}=;")) && c.contains("Max-Age=0"))
    );
    let session = cookies
        .iter()
        .find(|c| c.starts_with("__Host-noglobe_session="));
    if let Some(s) = session {
        assert!(s.contains("SameSite=Strict") && s.contains("HttpOnly"));
    }
    Landed {
        location: r.headers[header::LOCATION].to_str().unwrap().to_string(),
        session: session.map(|c| {
            let v = c.split(';').next().unwrap();
            v.split_once('=').unwrap().1.to_string()
        }),
    }
}

async fn sign_in(e: &Env, idp: &Idp) -> Landed {
    let (url, flow) = start(e, "corp").await;
    let (q, code) = idp.authorize(&url);
    callback(
        e,
        "corp",
        &format!("code={code}&state={}", q["state"]),
        Some(&flow),
    )
    .await
}

async fn refused(e: &Env, idp: &Idp, code: &str) {
    let l = sign_in(e, idp).await;
    assert!(l.session.is_none());
    assert_eq!(l.location, format!("/_noglobe/console/?sso_error={code}"));
}

async fn user(e: &Env, name: &str) -> Option<UserRecord> {
    let n = name.to_string();
    e.state.meta.read(move |v| v.user(&n)).await.unwrap()
}

async fn session(e: &Env, cookie: &str) -> Resp {
    call(
        e,
        "GET",
        "/v1/auth/session",
        json!({}),
        Opts {
            cookie: Some(cookie.into()),
            ..Opts::default()
        },
    )
    .await
}

// ---------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sign_in_creates_a_user_and_follows_the_provider_groups() {
    let (e, idp, a) = setup().await;
    let r = call(&e, "GET", "/v1/auth/providers", json!({}), Opts::default()).await;
    assert_eq!(
        r.json,
        json!({"providers": [{"id": "corp", "name": "Corp SSO"}]})
    );

    let (url, flow) = start(&e, "corp").await;
    assert!(url.starts_with(&format!("{}/authorize?tenant=1&", idp.issuer)));
    let (q, code) = idp.authorize(&url);
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["scope"], "openid profile");
    assert_eq!(
        q["redirect_uri"],
        "http://127.0.0.1:9000/_noglobe/v1/auth/sso/corp/callback"
    );
    let query = format!("code={code}&state={}", q["state"]);
    let l = callback(&e, "corp", &query, Some(&flow)).await;
    assert_eq!(l.location, "/_noglobe/console/");
    let s = session(&e, &l.session.unwrap()).await;
    assert_eq!(s.json["user"], "dana");
    assert_eq!(s.json["status"], "ok");
    assert_eq!(s.json["has_password"], false);
    // The code works once.
    assert!(
        callback(&e, "corp", &query, Some(&flow))
            .await
            .session
            .is_none()
    );
    // client_secret_basic, percent-encoded; the secret is not in the body.
    {
        let c = idp.cfg.lock().unwrap();
        let (auth, form) = &c.token_requests[0];
        let want = data_encoding::BASE64.encode(b"noglobe:s3cret%2F%2B%20value");
        assert_eq!(auth.as_deref(), Some(format!("Basic {want}").as_str()));
        assert!(!form.contains_key("client_secret"));
    }
    let u = user(&e, "dana").await.unwrap();
    assert!(u.password_hash.is_none() && u.groups.contains("readers"));

    // Added by hand: stays. Mapped by the provider: follows the provider.
    group(&e, "extra", "ReadOnly").await;
    meta_iam(
        &e,
        IamCommand::AddUserToGroup {
            user: "dana".into(),
            group: "extra".into(),
        },
    )
    .await;
    idp.claims(json!({"groups": ["unmapped"], "preferred_username": "renamed"}));
    assert!(sign_in(&e, &idp).await.session.is_some());
    let u = user(&e, "dana").await.unwrap();
    assert_eq!(u.groups.iter().collect::<Vec<_>>(), ["extra"]);
    assert!(
        user(&e, "renamed").await.is_none(),
        "name is fixed at creation"
    );

    let r = a.call(&e, "GET", "/v1/iam/users/dana", json!({})).await;
    assert_eq!(r.json["external_identity"]["provider"], "corp");
    // A disabled user stays out.
    meta_iam(
        &e,
        IamCommand::SetUserStatus {
            name: "dana".into(),
            status: UserStatus::Disabled,
        },
    )
    .await;
    refused(&e, &idp, "not_allowed").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_or_wrong_tokens_are_rejected() {
    let (e, idp, _a) = setup().await;
    for s in [Sign::WrongKey, Sign::None, Sign::Hs256, Sign::Tampered] {
        idp.set(|c| c.sign = s);
        refused(&e, &idp, "invalid_response").await;
    }
    idp.set(|c| c.sign = Sign::Es256);
    let now = e.state.clock.now().0 / 1_000_000_000;
    for bad in [
        json!({"iss": "https://evil.example"}),
        json!({"aud": "another-client"}),
        json!({"aud": ["noglobe", "another-client"]}),
        json!({"azp": "another-client"}),
        json!({"exp": now - 61}),
        json!({"iat": now + 3600}),
        json!({"nonce": "replayed"}),
        json!({"nonce": null}),
        json!({"sub": null}),
    ] {
        idp.claims(bad.clone());
        let l = sign_in(&e, &idp).await;
        assert_eq!(
            l.location, "/_noglobe/console/?sso_error=invalid_response",
            "{bad}"
        );
    }
    assert!(user(&e, "dana").await.is_none(), "nothing was created");
    // The same provider with a correct token, also with RSA.
    idp.claims(json!({}));
    idp.set(|c| c.sign = Sign::Rs256);
    assert!(sign_in(&e, &idp).await.session.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_flow_is_bound_to_browser_provider_and_time() {
    let (e, idp, a) = setup().await;
    let mut other = body(&idp);
    other["id"] = json!("other");
    let r = a
        .call(&e, "POST", "/v1/iam/identity-providers", other)
        .await;
    assert_eq!(r.status, StatusCode::CREATED);

    let (url, flow) = start(&e, "corp").await;
    let (q, code) = idp.authorize(&url);
    let good = format!("code={code}&state={}", q["state"]);
    let err = |c: &str| format!("/_noglobe/console/?sso_error={c}");
    // Another browser (login CSRF), another provider, a changed cookie.
    assert_eq!(
        callback(&e, "corp", &good, None).await.location,
        err("expired")
    );
    assert_eq!(
        callback(&e, "other", &good, Some(&flow)).await.location,
        err("expired")
    );
    let mut broken = flow.clone();
    broken.pop();
    broken.push(if flow.ends_with('A') { 'B' } else { 'A' });
    let l = callback(&e, "corp", &good, Some(&format!("{broken}x"))).await;
    assert_eq!(l.location, err("expired"));
    for (query, want) in [
        (format!("code={code}&state=wrong"), "invalid_response"),
        (format!("code={code}"), "invalid_response"),
        (format!("state={}", q["state"]), "invalid_response"),
        (
            format!("{good}&iss=https://evil.example"),
            "invalid_response",
        ),
        (
            format!("error=access_denied&state={}", q["state"]),
            "access_denied",
        ),
        (
            format!("error=%0d%0aX&state={}", q["state"]),
            "provider_error",
        ),
        (format!("{good}&state=x"), "invalid_response"),
    ] {
        let l = callback(&e, "corp", &query, Some(&flow)).await;
        assert_eq!(l.location, err(want), "{query}");
        assert!(l.session.is_none());
    }
    assert!(
        idp.cfg.lock().unwrap().token_requests.is_empty(),
        "no code was sent to the provider"
    );
    e.state.clock.advance_secs(601);
    assert_eq!(
        callback(&e, "corp", &good, Some(&flow)).await.location,
        err("expired")
    );
    // Starting needs a same-origin request.
    let r = call(
        &e,
        "POST",
        "/v1/auth/sso/corp/start",
        json!({}),
        Opts {
            origin: Some("https://evil.example"),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn existing_accounts_cannot_be_taken_over() {
    let (e, idp, _a) = setup().await;
    create_user(&e, "alice", "a long local passphrase", Some("ReadOnly")).await;
    for name in ["alice", "root", "ROOT"] {
        idp.claims(json!({"preferred_username": name}));
        refused(&e, &idp, "name_taken").await;
    }
    for name in [json!("a/b"), json!(""), json!(7), Value::Null] {
        idp.claims(json!({"preferred_username": name}));
        idp.set(|c| c.userinfo = json!({"sub": "subject-1"}));
        refused(&e, &idp, "invalid_name").await;
    }
    // Not in a mapped group: no account appears.
    idp.claims(json!({"groups": ["unmapped"]}));
    refused(&e, &idp, "not_allowed").await;
    assert!(user(&e, "dana").await.is_none());

    // First person becomes dana; a second one cannot become dana too.
    idp.claims(json!({}));
    let first = sign_in(&e, &idp).await.session.unwrap();
    idp.claims(json!({"sub": "subject-2"}));
    refused(&e, &idp, "name_taken").await;

    // Deleting dana removes the link: a new local dana is a different account.
    meta_iam(
        &e,
        IamCommand::DeleteUser {
            name: "dana".into(),
        },
    )
    .await;
    assert_eq!(session(&e, &first).await.status, StatusCode::UNAUTHORIZED);
    create_user(&e, "dana", "a long local passphrase", Some("ReadOnly")).await;
    idp.claims(json!({}));
    refused(&e, &idp, "name_taken").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn administrators_still_need_a_local_second_factor() {
    let (e, idp, a) = setup().await;
    group(&e, "admins", "ConsoleAdmin").await;
    let mut b = without_id(body(&idp));
    b["group_mappings"] = json!({"storage": ["admins"]});
    let r = a
        .call(&e, "PUT", "/v1/iam/identity-providers/corp", b)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    // Claims made by the provider about MFA change nothing.
    idp.claims(json!({"amr": ["mfa", "otp"], "acr": "2"}));
    let c = sign_in(&e, &idp).await.session.unwrap();
    let s = session(&e, &c).await;
    assert_eq!(s.json["status"], "mfa_enrollment_required");
    let o = with(&c, &s.csrf());
    let r = call(&e, "GET", "/v1/iam/users", json!({}), o.clone()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = call(&e, "POST", "/v1/auth/mfa/enroll/start", json!({}), o).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voluntary_mfa_without_a_password_needs_a_recent_sign_in() {
    let (e, idp, _a) = setup().await;
    let c = sign_in(&e, &idp).await.session.unwrap();
    let s = session(&e, &c).await;
    let o = with(&c, &s.csrf());
    let p = "/v1/auth/mfa/enroll/start";
    let r = call(&e, "POST", p, json!({}), o.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    e.state.clock.advance_secs(301);
    let r = call(&e, "POST", p, json!({}), o).await;
    assert_eq!(r.json["error"], "RecentSignInRequired");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn providers_are_administered_safely() {
    let (e, idp, a) = setup().await;
    let path = "/v1/iam/identity-providers/corp";
    // The secret is write-only.
    let r = a.call(&e, "GET", path, json!({})).await;
    assert_eq!(r.json["has_client_secret"], true);
    assert!(!r.json.to_string().contains("s3cret"));
    let stored = e
        .state
        .meta
        .read(|v| v.identity_provider("corp"))
        .await
        .unwrap();
    assert!(!format!("{stored:?}").contains("s3cret"));

    let edit = |f: &dyn Fn(&mut Value)| {
        let mut b = without_id(body(&idp));
        b.as_object_mut().unwrap().remove("client_secret");
        f(&mut b);
        b
    };
    // Kept when omitted, but never carried over to another issuer.
    let r = a.call(&e, "PUT", path, edit(&|_| {})).await;
    assert_eq!(r.json["has_client_secret"], true, "{:?}", r.json);
    let r = a
        .call(
            &e,
            "PUT",
            path,
            edit(&|b| b["issuer"] = json!("https://evil.example")),
        )
        .await;
    assert_eq!(r.json["error"], "ClientSecretRequired");
    for (k, v) in [
        ("issuer", json!("http://id.example.com")),
        ("scopes", json!(["a b"])),
        ("groups_claim", Value::Null),
        ("group_mappings", json!({"x": []})),
        ("client_id", json!("a\nb")),
        ("surprise", json!(1)),
    ] {
        let r = a.call(&e, "PUT", path, edit(&|b| b[k] = v.clone())).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{k}: {:?}", r.json);
    }
    let r = a
        .call(
            &e,
            "PUT",
            path,
            edit(&|b| b["default_groups"] = json!(["ghosts"])),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = a
        .call(&e, "POST", "/v1/iam/identity-providers", body(&idp))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // A mapped group cannot disappear underneath the provider.
    let r = a
        .call(&e, "DELETE", "/v1/iam/groups/readers", json!({}))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{:?}", r.json);

    // Disabling ends the sessions of its users and hides the button.
    let c = sign_in(&e, &idp).await.session.unwrap();
    let (url, flow) = start(&e, "corp").await;
    let r = a
        .call(&e, "PUT", path, edit(&|b| b["enabled"] = json!(false)))
        .await;
    assert_eq!(r.json["user_count"], 1);
    assert_eq!(session(&e, &c).await.status, StatusCode::UNAUTHORIZED);
    let (q, code) = idp.authorize(&url);
    let l = callback(
        &e,
        "corp",
        &format!("code={code}&state={}", q["state"]),
        Some(&flow),
    )
    .await;
    assert_eq!(l.location, "/_noglobe/console/?sso_error=expired");
    let r = call(&e, "GET", "/v1/auth/providers", json!({}), Opts::default()).await;
    assert_eq!(r.json, json!({"providers": []}));
    let r = call(
        &e,
        "POST",
        "/v1/auth/sso/corp/start",
        json!({}),
        Opts::default(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        a.call(&e, "DELETE", path, json!({})).await.status,
        StatusCode::OK
    );
    assert_eq!(
        a.call(&e, "GET", path, json!({})).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn configuring_providers_does_not_escalate() {
    let (e, idp, a) = setup().await;
    group(&e, "admins", "ConsoleAdmin").await;
    let pw = "a long local passphrase";
    create_user(&e, "ivy", pw, Some("IamAdmin")).await;
    create_user(&e, "idar", pw, Some("ReadOnly")).await;
    let doc = json!({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Action": ["admin:ConfigureIdentity", "iam:CreateUser"], "Resource": "*"},
        {"Effect": "Allow", "Action": "iam:AddUserToGroup", "Resource": "arn:noglobe:iam:::group/readers"},
    ]});
    let r = a
        .call(
            &e,
            "POST",
            "/v1/iam/policies",
            json!({"name": "SsoAdmin", "document": doc.to_string()}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.json);
    meta_iam(
        &e,
        IamCommand::AttachPolicy {
            target: Target::User("idar".into()),
            policy: "SsoAdmin".into(),
        },
    )
    .await;
    let session_of = async |n: &str| {
        let (cookie, csrf, _) = full_session(&e, n, pw).await;
        Admin { cookie, csrf }
    };
    let list = "/v1/iam/identity-providers";
    // Managing users is not enough to configure providers.
    let ivy = session_of("ivy").await;
    let r = ivy.call(&e, "GET", list, json!({})).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = ivy
        .call(
            &e,
            "POST",
            "/v1/iam/identity-provider-test",
            json!({"issuer": idp.issuer}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Configuring providers does not allow handing out groups one may not.
    let idar = session_of("idar").await;
    let mut b = body(&idp);
    b["id"] = json!("mine");
    assert_eq!(
        idar.call(&e, "POST", list, b.clone()).await.status,
        StatusCode::CREATED
    );
    b["id"] = json!("mine2");
    b["group_mappings"] = json!({"storage": ["admins"]});
    let r = idar.call(&e, "POST", list, b.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:?}", r.json);
    b["group_mappings"] = json!({});
    b["default_groups"] = json!(["admins"]);
    assert_eq!(
        idar.call(&e, "POST", list, b).await.status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_rotate_and_broken_providers_are_reported() {
    let (e, idp, a) = setup().await;
    assert!(sign_in(&e, &idp).await.session.is_some());
    idp.set(|c| {
        c.ec = new_ec();
        c.kid = "k2".into();
    });
    // Refetching is rate limited, then the new key is found.
    refused(&e, &idp, "invalid_response").await;
    e.state.clock.advance_secs(31);
    assert!(sign_in(&e, &idp).await.session.is_some());

    let b = idp.issuer.clone();
    let path = "/v1/iam/identity-provider-test";
    let r = a.call(&e, "POST", path, json!({"issuer": b})).await;
    assert_eq!(r.json["signing_algorithms"], json!(["ES256", "RS256"]));
    assert_eq!(
        r.json["signing_keys"], 2,
        "weak and unknown keys are skipped"
    );
    for (d, want) in [
        (json!({"issuer": format!("{b}/")}), "calls itself"),
        (
            json!({"token_endpoint": "http://10.0.0.1/token"}),
            "must use https",
        ),
        (json!({"jwks_uri": "file:///etc/passwd"}), "must use https"),
        (json!({"jwks_uri": format!("{b}/moved")}), "HTTP 303"),
        (json!({"jwks_uri": format!("{b}/huge")}), "1 MiB"),
        (json!({"jwks_uri": format!("{b}/nothing")}), "HTTP 404"),
        (
            json!({"code_challenge_methods_supported": ["plain"]}),
            "PKCE",
        ),
        (
            json!({"authorization_endpoint": null}),
            "discovery document",
        ),
    ] {
        idp.set(|c| c.discovery = d.clone());
        let r = a.call(&e, "POST", path, json!({"issuer": b})).await;
        assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{d}");
        assert!(
            r.json["message"].as_str().unwrap().contains(want),
            "{:?}",
            r.json
        );
    }
    let r = a
        .call(&e, "POST", path, json!({"issuer": "http://127.0.0.1:1"}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn userinfo_fills_in_missing_claims() {
    let (e, idp, _a) = setup().await;
    idp.claims(json!({"preferred_username": null, "groups": null}));
    idp.set(|c| {
        c.userinfo =
            json!({"sub": "someone-else", "preferred_username": "mallory", "groups": ["storage"]});
    });
    refused(&e, &idp, "invalid_response").await;
    idp.set(|c| c.userinfo["sub"] = json!("subject-1"));
    assert!(sign_in(&e, &idp).await.session.is_some());
    assert!(
        user(&e, "mallory")
            .await
            .unwrap()
            .groups
            .contains("readers")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_redirect_address_is_never_taken_from_a_foreign_host() {
    let (e, _idp, _a) = setup().await;
    let o = Opts {
        host: Some("evil.example"),
        origin: Some("http://evil.example"),
        ..Opts::default()
    };
    let r = call(&e, "POST", "/v1/auth/sso/corp/start", json!({}), o).await;
    assert_eq!(r.json["error"], "PublicUrlRequired");

    let e = env_with(
        "[auth]\nip_threshold = 1000\npublic_url = \"https://storage.example.com\"\n",
        true,
    )
    .await;
    let idp = Idp::start(&e).await;
    group(&e, "readers", "ReadOnly").await;
    let a = Admin::root(&e).await;
    let r = a
        .call(&e, "POST", "/v1/iam/identity-providers", body(&idp))
        .await;
    let uri = "https://storage.example.com/_noglobe/v1/auth/sso/corp/callback";
    assert_eq!(r.json["redirect_uri"], uri);
    let (url, _) = start(&e, "corp").await;
    assert_eq!(idp.authorize(&url).0["redirect_uri"], uri);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_sign_ins_are_throttled_per_address() {
    let e = env_with("[auth]\nip_threshold = 3\n", true).await;
    let o = || Opts {
        ip: Some("203.0.113.9"),
        no_origin: true,
        ..Opts::default()
    };
    let mut last = String::new();
    for _ in 0..4 {
        let r = call(
            &e,
            "GET",
            "/v1/auth/sso/corp/callback?code=x&state=y",
            json!({}),
            o(),
        )
        .await;
        last = r.headers[header::LOCATION].to_str().unwrap().to_string();
    }
    assert_eq!(last, "/_noglobe/console/?sso_error=try_later");
}
