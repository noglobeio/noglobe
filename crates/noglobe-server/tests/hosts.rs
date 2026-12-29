//! Virtual-hosted addresses: the bucket in the host name.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::client::*;
use common::*;
use noglobe_server::Config;

const DOMAIN: &str = "s3.example.com";

async fn start() -> (Env, Client) {
    let domains = format!("domains = [\"{DOMAIN}\"]");
    let e = env_s3("127.0.0.1:0", &domains, "", true).await;
    let c = key(&e.state, "root", None).await;
    (e, c)
}

fn at(c: &Client, host: &str) -> Client {
    let host = host.into();
    Client { host, ..c.clone() }
}

async fn visit(e: &Env, host: &str, target: &str, accept: &str) -> R {
    let h = [
        ("host".into(), host.into()),
        ("accept".into(), accept.into()),
    ];
    raw(&e.state, "GET", target, &h, Body::empty()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn both_ways_lead_to_the_same_object() {
    let (e, c) = start().await;
    let app = at(&c, "app.s3.example.com:9000");
    let r = app.send("PUT", "/", &[], b"").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.h("location"), "/");

    for name in ["/a%20b/%C5%9F.txt", "/app/app", "/_noglobe/console/"] {
        app.put(name, name.as_bytes()).await;
        assert_eq!(app.get(name).await.body, name.as_bytes());
        assert_eq!(c.get(&format!("/app{name}")).await.body, name.as_bytes());
    }
    c.put("/app/by-path", b"x").await;
    let list = app.send("GET", "/?list-type=2", &[], b"").await;
    assert_eq!(list.tag("KeyCount"), "4", "{}", list.text());
    // The domain itself is no bucket.
    let all = at(&c, DOMAIN).send("GET", "/", &[], b"").await;
    assert!(all.text().contains("<Name>app</Name>"), "{}", all.text());

    let r = app.send("POST", "/big?uploads", &[], b"").await;
    let id = r.tag("UploadId");
    let part = format!("/big?partNumber=1&uploadId={id}");
    let etag = app.send("PUT", &part, &[], b"part").await;
    let doc = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part></CompleteMultipartUpload>",
        etag.h("etag")
    );
    let done = format!("/big?uploadId={id}");
    let r = app.send("POST", &done, &[], doc.as_bytes()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.tag("Location"), "/big");
    let from = [("x-amz-copy-source", "/app/big")];
    let r = app.send("PUT", "/copy", &from, b"").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(c.get("/app/copy").await.body, b"part");
    drop(e);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signature_is_good_for_its_host_only() {
    let (e, c) = start().await;
    for b in ["app", "other"] {
        let b = at(&c, &format!("{b}.{DOMAIN}"));
        b.send("PUT", "/", &[], b"").await;
        b.put("/k", b.host.as_bytes()).await;
    }
    let app = at(&c, "app.s3.example.com");
    let link = app.presign("GET", "/k", 60, "");
    let r = visit(&e, &app.host, &link, "*/*").await;
    assert_eq!(r.body, app.host.as_bytes(), "{}", r.text());
    for host in ["other.s3.example.com", DOMAIN, HOST] {
        let r = visit(&e, host, &link, "*/*").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{host}");
    }
    // Nor is one for the path good on the host of the bucket.
    let link = c.presign("GET", "/app/k", 60, "");
    let r = visit(&e, &app.host, &link, "*/*").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = visit(&e, &app.host, "/k", "*/*").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_console_is_not_on_the_host_of_a_bucket() {
    let (e, c) = start().await;
    at(&c, "app.s3.example.com")
        .send("PUT", "/", &[], b"")
        .await;
    for host in [DOMAIN, HOST] {
        let r = visit(&e, host, "/_noglobe/console/", "text/html").await;
        assert_eq!(r.status, StatusCode::OK, "{host}");
    }
    for host in ["app.s3.example.com", "_noglobe.s3.example.com"] {
        for path in ["/_noglobe/console/", "/console/", "/v1/auth/session"] {
            let r = visit(&e, host, path, "*/*").await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{host}{path}");
        }
        let r = visit(&e, host, "/", "text/html").await;
        assert_eq!(r.headers.get("location"), None, "{host}");
    }
    let r = login(&e, "root", ROOT_PW).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
}

#[test]
fn what_the_configuration_may_say() {
    let ok = |s3: &str, rest: &str| {
        let t = format!(
            "[s3]\nlisten = \"127.0.0.1:0\"\nregion = \"r\"\n{s3}\n[[disk]]\npath = \"/d\"\n{rest}"
        );
        Config::parse(&t).is_ok()
    };
    assert!(ok("domains = [\"s3.example.com\", \"localhost\"]", ""));
    for d in [
        "https://s3.example.com",
        "S3.example.com",
        "s3.example.com:9000",
        "*.x.com",
        "",
        "10.0.0.1",
        ".x",
    ] {
        assert!(!ok(&format!("domains = [{d:?}]"), ""), "{d}");
    }
    // These hosts would be taken for buckets.
    let auth = "[auth]\npublic_url = \"https://console.example.com\"\n";
    assert!(ok("domains = [\"s3.example.com\"]", auth));
    assert!(!ok("domains = [\"example.com\"]", auth));
    let public = "public_url = \"https://s3.example.com\"\n";
    assert!(ok(&format!("{public}domains = [\"s3.example.com\"]"), ""));
    assert!(!ok(&format!("{public}domains = [\"example.com\"]"), ""));
}
