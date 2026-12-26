//! What applications rely on: files that end by themselves, links that work
//! for months, and administration with an access key instead of a session.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::client::*;
use common::*;
use noglobe_server::lifecycle::end_objects;
use serde_json::{Value, json};

const OK: StatusCode = StatusCode::OK;
const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;
const GONE: StatusCode = StatusCode::NOT_FOUND;
const DAY: i64 = 86_400;

async fn visit(e: &Env, target: &str, browser: bool) -> R {
    let mut h = vec![("host".to_string(), "127.0.0.1:9000".to_string())];
    if browser {
        h.push(("accept".into(), "text/html,*/*".into()));
    }
    raw(&e.state, "GET", target, &h, Body::empty()).await
}

async fn keep(s3: &Client, path: &str, seconds: &str) -> R {
    let h = [("x-noglobe-expires-in", seconds)];
    s3.send("PUT", path, &h, b"statement").await
}

#[tokio::test]
async fn a_file_ends_by_itself() {
    let e = env().await;
    let s3 = key(&e.state, "root", None).await;
    s3.put("/bkt", b"").await;
    let r = keep(&s3, "/bkt/s.pdf", "3600").await;
    assert_eq!(r.status, OK, "{}", r.text());
    let at: i64 = r.h("x-noglobe-expires-at").parse().unwrap();
    assert!((unix(&e) as i64 + 3600 - at).abs() <= 1);
    assert!(r.h("x-amz-expiration").starts_with("expiry-date=\""));
    s3.put("/bkt/stays", b"x").await;
    let r = s3.get("/bkt/s.pdf").await;
    assert_eq!(r.h("x-noglobe-expires-at"), at.to_string());
    assert_eq!(s3.get("/bkt/stays").await.h("x-noglobe-expires-at"), "");

    e.state.clock.advance_secs(3500);
    assert_eq!(end_objects(&e.state).await.unwrap(), 0);
    assert_eq!(s3.get("/bkt/s.pdf").await.status, OK);
    // Nobody can read it from that moment on, not only after the next pass.
    e.state.clock.advance_secs(101);
    let r = s3.get("/bkt/s.pdf").await;
    assert_eq!((r.status, r.code().as_str()), (GONE, "NoSuchKey"));
    assert_eq!(s3.send("HEAD", "/bkt/s.pdf", &[], b"").await.status, GONE);
    let copy = [("x-amz-copy-source", "/bkt/s.pdf")];
    assert_eq!(s3.send("PUT", "/bkt/c", &copy, b"").await.status, GONE);
    assert_eq!(end_objects(&e.state).await.unwrap(), 1);
    assert_eq!(end_objects(&e.state).await.unwrap(), 0);
    let list = s3.get("/bkt?list-type=2").await.text();
    assert!(!list.contains("s.pdf") && list.contains("stays"), "{list}");
    s3.send("DELETE", "/bkt/stays", &[], b"").await;
    let r = s3.send("DELETE", "/bkt", &[], b"").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "nothing is left");
}

#[tokio::test]
async fn a_newer_file_keeps_its_own_time() {
    let e = env().await;
    let s3 = key(&e.state, "root", None).await;
    s3.put("/bkt", b"").await;
    keep(&s3, "/bkt/a", "60").await;
    s3.put("/bkt/a", b"to stay").await;
    keep(&s3, "/bkt/b", "60").await;
    keep(&s3, "/bkt/b", "7200").await;
    // A copy stays, unless told otherwise.
    keep(&s3, "/bkt/c", "60").await;
    let copy = ("x-amz-copy-source", "/bkt/c");
    s3.send("PUT", "/bkt/d", &[copy], b"").await;
    let short = [copy, ("x-noglobe-expires-in", "60")];
    s3.send("PUT", "/bkt/f", &short, b"").await;
    // In parts.
    let h = [("x-noglobe-expires-in", "60")];
    let r = s3.send("POST", "/bkt/g?uploads", &h, b"").await;
    let id = r.tag("UploadId");
    let tag = s3
        .put(&format!("/bkt/g?partNumber=1&uploadId={id}"), b"part")
        .await;
    let done = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part></CompleteMultipartUpload>",
        tag.h("etag")
    );
    let r = s3
        .send(
            "POST",
            &format!("/bkt/g?uploadId={id}"),
            &[],
            done.as_bytes(),
        )
        .await;
    assert_eq!(r.status, OK, "{}", r.text());
    assert_eq!(s3.get("/bkt/g").await.text(), "part");

    e.state.clock.advance_secs(61);
    assert_eq!(end_objects(&e.state).await.unwrap(), 3);
    for (k, there) in [
        ("a", true),
        ("b", true),
        ("c", false),
        ("d", true),
        ("f", false),
        ("g", false),
    ] {
        let status = s3.get(&format!("/bkt/{k}")).await.status;
        assert_eq!(status, if there { OK } else { GONE }, "{k}");
    }
    for bad in ["59", "0", "-1", "x", "", "315360001"] {
        let r = keep(&s3, "/bkt/bad", bad).await;
        assert_eq!(r.code(), "InvalidArgument", "{bad:?}");
    }
}

#[tokio::test]
async fn versions_end_one_by_one() {
    let e = env().await;
    let s3 = key(&e.state, "root", None).await;
    s3.put("/bkt", b"").await;
    let on = b"<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>";
    s3.put("/bkt?versioning", on).await;
    let first = s3.put("/bkt/a", b"first").await;
    let second = keep(&s3, "/bkt/a", "60").await;
    keep(&s3, "/bkt/only", "60").await;
    keep(&s3, "/bkt/old", "60").await;
    s3.put("/bkt/old", b"new").await;
    e.state.clock.advance_secs(61);
    assert_eq!(s3.get("/bkt/a").await.status, GONE);
    end_objects(&e.state).await.unwrap();
    // The key ended; what was there before does not come back, and is kept.
    assert_eq!(s3.get("/bkt/a").await.status, GONE);
    let v = |r: &R| format!("/bkt/a?versionId={}", r.h("x-amz-version-id"));
    assert_eq!(s3.get(&v(&first)).await.text(), "first");
    assert_eq!(s3.get(&v(&second)).await.status, GONE);
    assert_eq!(s3.get("/bkt/old").await.text(), "new");
    let all = s3.get("/bkt?versions").await.text();
    assert!(!all.contains("<Key>only</Key>"), "no trace: {all}");
    assert_eq!(all.matches("<Key>old</Key>").count(), 1);
    assert_eq!(end_objects(&e.state).await.unwrap(), 0);
}

#[tokio::test]
async fn a_lock_is_stronger() {
    let e = env().await;
    let s3 = key(&e.state, "root", None).await;
    let h = [("x-amz-bucket-object-lock-enabled", "true")];
    assert_eq!(s3.send("PUT", "/bkt", &h, b"").await.status, OK);
    let h = [
        ("x-noglobe-expires-in", "60"),
        ("x-amz-object-lock-legal-hold", "ON"),
    ];
    let r = s3.send("PUT", "/bkt/a", &h, b"evidence").await;
    assert_eq!(r.status, OK, "{}", r.text());
    let version = format!("/bkt/a?versionId={}", r.h("x-amz-version-id"));
    e.state.clock.advance_secs(61);
    for _ in 0..2 {
        end_objects(&e.state).await.unwrap();
        assert_eq!(s3.get("/bkt/a").await.status, GONE);
        assert_eq!(s3.get(&version).await.text(), "evidence");
    }
    let off = b"<LegalHold><Status>OFF</Status></LegalHold>";
    let r = s3
        .send("PUT", &version.replace('?', "?legal-hold&"), &[], off)
        .await;
    assert_eq!(r.status, OK, "{}", r.text());
    end_objects(&e.state).await.unwrap();
    assert_eq!(s3.get(&version).await.status, GONE);
}

#[tokio::test]
async fn links_in_mails() {
    let e = env().await;
    let s3 = key(&e.state, "root", None).await;
    s3.put("/bkt", b"").await;
    let h = [
        ("content-type", "application/pdf"),
        ("x-noglobe-expires-in", "7776000"),
    ];
    s3.send("PUT", "/bkt/s.pdf", &h, b"%PDF-1.7").await;
    let link = s3.presign("GET", "/bkt/s.pdf", 60 * DAY, "");
    let r = visit(&e, &link, true).await;
    assert_eq!(r.status, OK, "{}", r.text());
    assert_eq!(r.h("x-robots-tag"), "noindex");
    assert!(!r.h("content-security-policy").contains("sandbox"));
    e.state.clock.advance_secs(59 * DAY);
    assert_eq!(
        visit(&e, &link, false).await.status,
        OK,
        "as often as they like"
    );
    // It opens this file and nothing else.
    let other = link.replace("/s.pdf", "/other");
    assert_eq!(
        visit(&e, &other, false).await.code(),
        "SignatureDoesNotMatch"
    );
    let longer = link.replace("X-Amz-Expires=5184000", "X-Amz-Expires=8000000");
    assert_eq!(
        visit(&e, &longer, false).await.code(),
        "SignatureDoesNotMatch"
    );
    e.state.clock.advance_secs(DAY + 1);
    assert_eq!(visit(&e, &link, false).await.code(), "AccessDenied");
    let page = visit(&e, &link, true).await;
    assert_eq!(page.status, FORBIDDEN);
    assert!(page.text().contains("This link does not work any more"));

    // Longer than the file is kept: a page that says so.
    let link = s3.presign("GET", "/bkt/s.pdf", 366 * DAY, "");
    e.state.clock.advance_secs(31 * DAY);
    let page = visit(&e, &link, true).await;
    assert_eq!(page.status, GONE);
    assert!(page.text().contains("its time is over"), "{}", page.text());

    let too_long = s3.presign("GET", "/bkt/s.pdf", 366 * DAY + 1, "");
    let r = visit(&e, &too_long, false).await;
    assert_eq!(r.code(), "AuthorizationQueryParametersError");
    // Addresses that change something keep the limit of S3.
    let put = s3.presign("PUT", "/bkt/up", 8 * DAY, "");
    let host = [("host".to_string(), "127.0.0.1:9000".to_string())];
    let r = raw(&e.state, "PUT", &put, &host, Body::empty()).await;
    assert_eq!(r.code(), "AuthorizationQueryParametersError");
}

const API: &str = "/_noglobe/v1";

async fn admin(c: &Client, m: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let body = match body {
        Value::Null => Vec::new(),
        b => b.to_string().into_bytes(),
    };
    let r = c.send(m, &format!("{API}{path}"), &[], &body).await;
    let json = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
    (r.status, json)
}

const EVERYTHING: &str = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":["iam:*","admin:*","s3:*"],"Resource":"*"}]}"#;

#[tokio::test]
async fn administration_with_a_key() {
    let e = env().await;
    let c = key(&e.state, "root", Some(EVERYTHING)).await;
    let (s, b) = admin(&c, "POST", "/buckets", json!({"name": "statements"})).await;
    assert!(s.is_success(), "{b}");
    let (s, b) = admin(&c, "POST", "/iam/users", json!({"name": "job"})).await;
    assert!(s.is_success(), "{b}");
    let (s, b) = admin(&c, "GET", "/iam/users", Value::Null).await;
    assert_eq!((s, b["users"].as_array().unwrap().len()), (OK, 2), "{b}");
    let only = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:PutObject","Resource":"arn:aws:s3:::statements/*"}]}"#;
    let (s, k) = admin(&c, "POST", "/iam/users/job/keys", json!({"policy": only})).await;
    assert!(s.is_success(), "{k}");
    let (s, b) = admin(&c, "GET", "/system/info", Value::Null).await;
    assert_eq!(s, OK, "{b}");
    // What was sent is what was signed.
    let path = format!("{API}/buckets");
    let hash = hex(&<sha2::Sha256 as sha2::Digest>::digest(b"{}"));
    let r = c
        .send_as("POST", &path, &[], b"{\"name\":\"other\"}".to_vec(), &hash)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = c
        .send_as("GET", &path, &[], Vec::new(), "UNSIGNED-PAYLOAD")
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let wrong = Client {
        secret: "wrong".into(),
        ..c.clone()
    };
    assert_eq!(
        admin(&wrong, "GET", "/buckets", Value::Null).await.0,
        FORBIDDEN
    );
    // An address with a signature in it is not a caller.
    let link = c.presign("GET", &path, 60, "");
    assert_eq!(
        visit(&e, &link, false).await.status,
        StatusCode::UNAUTHORIZED
    );
}

/// A stolen key for files must not become more than that.
#[tokio::test]
async fn keys_for_objects_administer_nothing() {
    let e = env().await;
    let files = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"*"}]}"#;
    let plain = key(&e.state, "root", None).await;
    let narrow = key(&e.state, "root", Some(files)).await;
    for c in [&plain, &narrow] {
        for (m, p, b) in [
            ("GET", "/iam/users", Value::Null),
            ("GET", "/iam/users/root", Value::Null),
            ("GET", "/iam/users/root/keys", Value::Null),
            ("GET", "/iam/users/root/sessions", Value::Null),
            ("POST", "/iam/users", json!({"name": "x"})),
            ("POST", "/iam/users/root/keys", json!({})),
            ("GET", "/security/keys", Value::Null),
            ("GET", "/cluster", Value::Null),
            ("GET", "/system/info", Value::Null),
            ("GET", "/admin/targets", Value::Null),
            ("GET", "/iam/identity-providers", Value::Null),
        ] {
            assert_eq!(admin(c, m, p, b).await.0, FORBIDDEN, "{m} {p}");
        }
        assert_eq!(admin(c, "GET", "/buckets", Value::Null).await.0, OK);
    }
    // The key's own policy narrows what root may do with buckets here too.
    let read = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":["s3:GetObject","s3:ListBucket"],"Resource":"*"}]}"#;
    let reader = key(&e.state, "root", Some(read)).await;
    let (s, _) = admin(&reader, "POST", "/buckets", json!({"name": "no-way"})).await;
    assert_eq!(s, FORBIDDEN);
    // What belongs to a session needs one.
    for (m, p) in [
        ("GET", "/auth/session"),
        ("POST", "/auth/password"),
        ("POST", "/auth/mfa/enroll/start"),
        ("POST", "/auth/logout"),
    ] {
        let (s, _) = admin(&plain, m, p, json!({})).await;
        assert!(s.is_client_error(), "{m} {p}: {s}");
    }
}

#[tokio::test]
async fn an_administrative_key_cannot_grow() {
    let e = env().await;
    let keys = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":["iam:CreateAccessKey","iam:CreateServiceAccount","iam:SetUserPassword","iam:AttachUserPolicy","iam:CreateUser","iam:DeactivateMFADevice"],"Resource":"*"}]}"#;
    let c = key(&e.state, "root", Some(keys)).await;
    // Not itself: a key without a policy would have all rights of root.
    for (p, b) in [
        ("/iam/users/root/keys", json!({})),
        ("/iam/users/root/keys", json!({"policy": EVERYTHING})),
        (
            "/iam/users/root/password",
            json!({"password": "a long enough password"}),
        ),
        ("/iam/users/root/mfa/reset", json!({})),
    ] {
        let (s, b) = admin(&c, "POST", p, b).await;
        assert_eq!(s, FORBIDDEN, "{p}: {b}");
    }
    // Not through others: rights it lacks cannot be given or taken over.
    let b = json!({"name": "helper", "policies": ["ConsoleAdmin"]});
    assert_eq!(admin(&c, "POST", "/iam/users", b).await.0, FORBIDDEN);
    create_user(&e, "boss", "a long enough password", Some("ConsoleAdmin")).await;
    let (s, _) = admin(&c, "POST", "/iam/users/boss/keys", json!({})).await;
    assert_eq!(s, FORBIDDEN);
    let (s, b) = admin(&c, "POST", "/iam/users", json!({"name": "helper"})).await;
    assert!(s.is_success(), "{b}");
    let b = json!({"policy": "ConsoleAdmin"});
    let (s, _) = admin(&c, "POST", "/iam/users/helper/policies", b).await;
    assert_eq!(s, FORBIDDEN);
}

/// Keys that were made for files with "everything" in their policy, before keys
/// could administer at all, stay what they were.
#[tokio::test]
async fn everything_does_not_mean_administration() {
    let e = env().await;
    for action in [r#""*""#, r#"["s3:*", "*"]"#] {
        let p = format!(
            r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Action":{action},"Resource":"*"}}]}}"#
        );
        let c = key(&e.state, "root", Some(&p)).await;
        assert_eq!(
            admin(&c, "GET", "/iam/users", Value::Null).await.0,
            FORBIDDEN
        );
        assert_eq!(admin(&c, "GET", "/cluster", Value::Null).await.0, FORBIDDEN);
    }
    // A denial in general words still counts.
    let p = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"iam:*","Resource":"*"},{"Effect":"Deny","Action":"*","Resource":"*"}]}"#;
    let c = key(&e.state, "root", Some(p)).await;
    assert_eq!(
        admin(&c, "GET", "/iam/groups", Value::Null).await.0,
        FORBIDDEN
    );
    assert_eq!(
        admin(&c, "GET", "/iam/users", Value::Null).await.0,
        FORBIDDEN
    );

    // Nobody prepares a key for rights that they do not have.
    let some = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":["iam:CreateServiceAccount","console:Login","s3:*"],"Resource":"*"}]}"#;
    let make = json!({"name": "keymaker", "document": some});
    let boss = key(&e.state, "root", Some(EVERYTHING)).await;
    assert!(
        admin(&boss, "POST", "/iam/policies", make)
            .await
            .0
            .is_success()
    );
    create_user(&e, "dev", "a long enough password", Some("keymaker")).await;
    let (cookie, csrf, _) = full_session(&e, "dev", "a long enough password").await;
    for (action, status) in [
        ("iam:*", FORBIDDEN),
        ("admin:ServerInfo", FORBIDDEN),
        ("s3:*", OK),
    ] {
        let p = json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": action, "Resource": "*"}]});
        let b = json!({"policy": p.to_string()});
        let r = call(
            &e,
            "POST",
            "/v1/iam/users/dev/keys",
            b,
            with(&cookie, &csrf),
        )
        .await;
        assert_eq!(r.status.is_success(), status == OK, "{action}: {}", r.json);
    }
}

/// A header alone, without the signature, changes nothing for browsers.
#[tokio::test]
async fn sessions_still_need_the_same_origin() {
    let e = env().await;
    let host = ("host".to_string(), "127.0.0.1:9000".to_string());
    for auth in ["AWS4-HMAC-SHA256 x", "Bearer x", ""] {
        let h = [host.clone(), ("authorization".into(), auth.into())];
        let r = raw(
            &e.state,
            "POST",
            &format!("{API}/buckets"),
            &h,
            Body::empty(),
        )
        .await;
        assert!(r.status.is_client_error(), "{auth:?}: {}", r.status);
    }
}
