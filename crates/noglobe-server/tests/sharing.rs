//! Objects for people without an account: what is public, links, and
//! everything a visitor must not be able to do.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::client::*;
use common::*;
use serde_json::{Value, json};

struct Console<'a> {
    e: &'a Env,
    o: Opts,
}

impl Console<'_> {
    async fn call(&self, m: &str, p: &str, b: Value) -> Resp {
        call(self.e, m, &format!("/v1/buckets{p}"), b, self.o.clone()).await
    }
    async fn publish(&self, path: &str, public: bool) -> StatusCode {
        let body = json!({"path": path, "public": public});
        self.call("PUT", "/bkt/sharing/public", body).await.status
    }
    async fn link(&self, key: &str, seconds: i64, download: bool) -> Resp {
        let body = json!({"key": key, "seconds": seconds, "download": download});
        self.call("POST", "/bkt/sharing/links", body).await
    }
}

/// Somebody without an account.
async fn visit(e: &Env, m: &str, target: &str, headers: &[(&str, &str)]) -> R {
    let mut h = vec![("host".to_string(), "127.0.0.1:9000".to_string())];
    h.extend(headers.iter().map(|(k, v)| ((*k).into(), (*v).into())));
    raw(&e.state, m, target, &h, Body::empty()).await
}

async fn status(e: &Env, target: &str) -> StatusCode {
    visit(e, "GET", target, &[]).await.status
}

async fn console<'a>(e: &'a Env, user: &str) -> Console<'a> {
    let r = login(e, user, "a long enough password").await;
    let o = with(&r.cookie().unwrap(), &r.csrf());
    Console { e, o }
}

async fn setup(e: &Env) -> (Client, Console<'_>) {
    let s3 = key(&e.state, "root", None).await;
    s3.put("/bkt", b"").await;
    for k in ["a.txt", "web/index.html", "web/deep/x.txt", "webs.txt"] {
        s3.put(&format!("/bkt/{k}"), k.as_bytes()).await;
    }
    let (cookie, csrf, _) = root_full_session(e).await;
    let o = with(&cookie, &csrf);
    (s3, Console { e, o })
}

fn address(r: &Resp) -> String {
    r.json["address"].as_str().unwrap().to_string()
}

const OK: StatusCode = StatusCode::OK;
const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;

#[tokio::test]
async fn nothing_is_public_by_itself() {
    let e = env().await;
    let (_s3, _) = setup(&e).await;
    for t in [
        "/",
        "/bkt",
        "/bkt/",
        "/bkt/a.txt",
        "/bkt/none",
        "/none/a.txt",
    ] {
        let r = visit(&e, "GET", t, &[]).await;
        assert_eq!(
            (r.status, r.code().as_str()),
            (FORBIDDEN, "AccessDenied"),
            "{t}"
        );
    }
}

#[tokio::test]
async fn public_paths() {
    let e = env().await;
    let (s3, root) = setup(&e).await;
    assert_eq!(root.publish("a.txt", true).await, OK);
    assert_eq!(status(&e, "/bkt/a.txt").await, OK);
    assert_eq!(status(&e, "/bkt/webs.txt").await, FORBIDDEN);
    assert_eq!(root.publish("web/", true).await, OK);
    let r = visit(&e, "GET", "/bkt/web/deep/x.txt", &[]).await;
    assert_eq!((r.status, r.text().as_str()), (OK, "web/deep/x.txt"));
    // A name that begins the same is another path.
    assert_eq!(status(&e, "/bkt/webs.txt").await, FORBIDDEN);
    // What is missing below a public path is missing, not forbidden.
    let r = visit(&e, "GET", "/bkt/web/none", &[]).await;
    assert_eq!(r.code(), "NoSuchKey");
    // Browsers cannot run anything with the rights of the console.
    let r = visit(&e, "GET", "/bkt/web/index.html", &[]).await;
    assert!(r.h("content-security-policy").contains("sandbox"));
    assert_eq!(r.h("x-content-type-options"), "nosniff");
    let r = visit(&e, "GET", "/bkt/a.txt", &[("range", "bytes=2-3")]).await;
    assert_eq!((r.status.as_u16(), r.text().as_str()), (206, "tx"));
    assert_eq!(visit(&e, "HEAD", "/bkt/a.txt", &[]).await.status, OK);

    // The console says what is public, and why.
    let r = root.call("GET", "/bkt/objects?prefix=", json!({})).await;
    let entries = r.json["entries"].as_array().unwrap();
    let public: Vec<_> = entries
        .iter()
        .filter(|x| x["public"] == true)
        .map(|x| x["key"].as_str().or(x["prefix"].as_str()).unwrap())
        .collect();
    assert_eq!(public, ["a.txt", "web/"]);
    let r = root
        .call("GET", "/bkt/object?key=web/deep/x.txt", json!({}))
        .await;
    assert_eq!(r.json["public_by"], "web/");
    let r = root.call("GET", "", json!({})).await;
    assert_eq!(r.json["buckets"][0]["public"], "some");

    assert_eq!(root.publish("", true).await, OK);
    assert_eq!(status(&e, "/bkt/webs.txt").await, OK);
    let r = root.call("GET", "", json!({})).await;
    assert_eq!(r.json["buckets"][0]["public"], "all");
    for p in ["", "web/", "a.txt"] {
        assert_eq!(root.publish(p, false).await, OK);
    }
    assert_eq!(status(&e, "/bkt/a.txt").await, FORBIDDEN);

    // A bucket created again under the same name begins private.
    assert_eq!(root.publish("", true).await, OK);
    for k in ["a.txt", "web/index.html", "web/deep/x.txt", "webs.txt"] {
        s3.send("DELETE", &format!("/bkt/{k}"), &[], b"").await;
    }
    s3.send("DELETE", "/bkt", &[], b"").await;
    s3.put("/bkt", b"").await;
    s3.put("/bkt/a.txt", b"new").await;
    assert_eq!(status(&e, "/bkt/a.txt").await, FORBIDDEN);
}

#[tokio::test]
async fn visitors_only_read() {
    let e = env().await;
    let (s3, root) = setup(&e).await;
    assert_eq!(root.publish("", true).await, OK);
    for m in ["PUT", "POST", "DELETE"] {
        for t in [
            "/bkt/a.txt",
            "/bkt/new",
            "/bkt",
            "/bkt?delete",
            "/bkt/a.txt?uploads",
        ] {
            assert_eq!(visit(&e, m, t, &[]).await.status, FORBIDDEN, "{m} {t}");
        }
    }
    for q in [
        "tagging",
        "acl",
        "versionId=null",
        "retention",
        "legal-hold",
        "attributes",
        "uploadId=x",
        "partNumber=1",
        "X-Amz-Expires=1",
        "X-Amz-Signature=x",
    ] {
        let r = visit(&e, "GET", &format!("/bkt/a.txt?{q}"), &[]).await;
        assert!(r.status.is_client_error(), "{q}: {}", r.status);
    }
    for t in [
        "/",
        "/bkt",
        "/bkt/",
        "/bkt?list-type=2",
        "/bkt?policy",
        "/bkt?versions",
    ] {
        assert_eq!(status(&e, t).await, FORBIDDEN, "{t}");
    }
    // Nobody can send others an address that shows a file as something else.
    let t = "/bkt/a.txt?response-content-type=text/html&response-content-disposition=x&v=2";
    let r = visit(&e, "GET", t, &[]).await;
    assert_eq!(r.status, OK);
    assert_ne!(r.h("content-type"), "text/html");
    assert_eq!(r.h("content-disposition"), "");
    // A wrong signature does not turn into a visit.
    let bad = [("authorization", "AWS4-HMAC-SHA256 Credential=x")];
    assert!(
        visit(&e, "GET", "/bkt/a.txt", &bad)
            .await
            .status
            .is_client_error()
    );

    // The bucket policy can keep parts closed, for everybody and by condition.
    let deny = r#"{"Version":"2012-10-17","Statement":[
        {"Effect":"Deny","Principal":"*","Action":"s3:GetObject","Resource":"arn:noglobe:s3:::bkt/web/*"},
        {"Effect":"Deny","Principal":"*","Action":"s3:GetObject","Resource":"arn:noglobe:s3:::bkt/*",
         "Condition":{"StringEquals":{"s3:ExistingObjectTag/secret":"yes"}}}]}"#;
    let r = s3.send("PUT", "/bkt?policy", &[], deny.as_bytes()).await;
    assert!(r.status.is_success(), "{}", r.text());
    s3.send(
        "PUT",
        "/bkt/tagged",
        &[("x-amz-tagging", "secret=yes")],
        b"x",
    )
    .await;
    assert_eq!(status(&e, "/bkt/web/index.html").await, FORBIDDEN);
    assert_eq!(status(&e, "/bkt/tagged").await, FORBIDDEN);
    assert_eq!(status(&e, "/bkt/a.txt").await, OK);
}

#[tokio::test]
async fn an_allow_for_every_user_is_not_public() {
    let e = env().await;
    let (s3, _) = setup(&e).await;
    let allow = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":"*",
        "Action":"s3:GetObject","Resource":"arn:noglobe:s3:::bkt/*"}]}"#;
    let r = s3.send("PUT", "/bkt?policy", &[], allow.as_bytes()).await;
    assert!(r.status.is_success(), "{}", r.text());
    assert_eq!(status(&e, "/bkt/a.txt").await, FORBIDDEN);
}

#[tokio::test]
async fn links() {
    let e = env().await;
    let (s3, root) = setup(&e).await;
    let r = root.link("a.txt", 3600, false).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.json);
    let link = address(&r);
    let g = visit(&e, "GET", &link, &[]).await;
    assert_eq!((g.status, g.text().as_str()), (OK, "a.txt"));
    assert_eq!(g.h("cache-control"), "private, no-cache");
    assert_eq!(g.h("referrer-policy"), "no-referrer");
    assert_eq!(g.h("x-robots-tag"), "noindex");

    // It opens this object, not another one, and only when it is complete.
    let token = link.split_once('?').unwrap().1;
    assert_eq!(
        status(&e, &format!("/bkt/webs.txt?{token}")).await,
        FORBIDDEN
    );
    assert_eq!(status(&e, &link[..link.len() - 1]).await, FORBIDDEN);
    let last = if link.ends_with('A') { 'Q' } else { 'A' };
    let changed = format!("{}{last}", &link[..link.len() - 1]);
    assert_eq!(status(&e, &changed).await, FORBIDDEN);
    for t in [
        "",
        "x",
        "%F0%9F%98%80%F0%9F%98%80%F0%9F%98%80%F0%9F%98%80x",
        "%00",
    ] {
        let s = status(&e, &format!("/bkt/a.txt?share={t}")).await;
        assert!(s.is_client_error(), "{t}: {s}");
    }
    assert_eq!(visit(&e, "DELETE", &link, &[]).await.status, FORBIDDEN);
    assert_eq!(
        status(&e, &format!("{link}&versionId=null")).await,
        FORBIDDEN
    );
    assert_eq!(status(&e, &format!("{link}&tagging")).await, FORBIDDEN);

    // Listed for its creator, with the same address; ended at once.
    let r = root.call("GET", "/bkt/sharing", json!({})).await;
    assert_eq!(r.json["links"][0]["address"], link.as_str());
    let id = r.json["links"][0]["id"].as_str().unwrap().to_string();
    let end = format!("/bkt/sharing/links?id={id}");
    assert_eq!(root.call("DELETE", &end, json!({})).await.status, OK);
    assert_eq!(status(&e, &link).await, FORBIDDEN);
    assert_eq!(
        root.call("DELETE", &end, json!({})).await.status.as_u16(),
        404
    );

    // Saving under the name of the file, whatever it consists of.
    s3.put("/bkt/web/f%C9%99yl%20%221%22.pdf", b"%PDF-").await;
    let r = root.link("web/fəyl \"1\".pdf", 3600, true).await;
    let g = visit(&e, "GET", &address(&r), &[]).await;
    assert_eq!(
        g.h("content-disposition"),
        "attachment; filename*=UTF-8''f%C9%99yl%20%221%22.pdf"
    );

    for seconds in [0, -5, 59, 367 * 86_400, i64::MAX] {
        assert_eq!(
            root.link("a.txt", seconds, false).await.status.as_u16(),
            400
        );
    }
    assert_eq!(root.link("none", 3600, false).await.status.as_u16(), 404);
}

#[tokio::test]
async fn links_end() {
    let e = env().await;
    let (_s3, root) = setup(&e).await;
    let link = address(&root.link("a.txt", 60, false).await);
    assert_eq!(status(&e, &link).await, OK);
    e.state.clock.advance_secs(61);
    assert_eq!(status(&e, &link).await, FORBIDDEN);
    let r = root.call("GET", "/bkt/sharing", json!({})).await;
    assert_eq!(r.json["links"], json!([]));
}

fn policy(actions: &str, resource: &str, condition: &str) -> String {
    format!(
        r#"{{"Version":"2012-10-17","Statement":[
        {{"Effect":"Allow","Action":"console:Login","Resource":"*"}},
        {{"Effect":"Allow","Action":["s3:ListBucket","s3:GetBucketLocation"],"Resource":"arn:noglobe:s3:::bkt"}},
        {{"Effect":"Allow","Action":{actions},"Resource":"arn:noglobe:s3:::{resource}"{condition}}}]}}"#
    )
}

async fn person(e: &Env, name: &str, doc: &str) {
    use noglobe_meta::iam::IamCommand;
    create_user(e, name, "a long enough password", None).await;
    let put = IamCommand::PutPolicy {
        name: format!("{name}-policy"),
        document: doc.into(),
        at: e.state.clock.now(),
    };
    meta_iam(e, put).await;
    let attach = IamCommand::AttachPolicy {
        target: noglobe_iam::model::Target::User(name.into()),
        policy: format!("{name}-policy"),
    };
    meta_iam(e, attach).await;
}

#[tokio::test]
async fn who_may_share() {
    let e = env().await;
    let (_s3, root) = setup(&e).await;
    person(&e, "reader", &policy(r#""s3:GetObject""#, "bkt/web/*", "")).await;
    let both = r#"["s3:GetObject","s3:PutObjectAcl"]"#;
    person(&e, "editor", &policy(both, "bkt/*", "")).await;
    let mfa = r#","Condition":{"Bool":{"aws:MultiFactorAuthPresent":"true"}}"#;
    person(&e, "careful", &policy(r#""s3:GetObject""#, "bkt/*", mfa)).await;

    // Reading is enough for a link to what one can read, not for publishing.
    let reader = console(&e, "reader").await;
    let made = reader.link("web/index.html", 3600, false).await;
    assert_eq!(made.status, StatusCode::CREATED, "{:?}", made.json);
    assert_eq!(reader.link("a.txt", 3600, false).await.status, FORBIDDEN);
    for p in ["web/index.html", "web/", ""] {
        assert_eq!(reader.publish(p, true).await, FORBIDDEN, "{p:?}");
    }
    // One object is a smaller matter than a folder or a bucket.
    let editor = console(&e, "editor").await;
    assert_eq!(editor.publish("a.txt", true).await, OK);
    assert_eq!(editor.publish("web/", true).await, FORBIDDEN);
    assert_eq!(editor.publish("", true).await, FORBIDDEN);
    // A visitor has no second factor, so this would not work.
    let careful = console(&e, "careful").await;
    assert_eq!(careful.link("a.txt", 3600, false).await.status, FORBIDDEN);

    // Others do not see or end it; whoever decides about the bucket does,
    // without the address.
    let r = editor.call("GET", "/bkt/sharing", json!({})).await;
    assert_eq!(r.json["links"], json!([]));
    let id = made.json["id"].as_str().unwrap();
    let end = format!("/bkt/sharing/links?id={id}");
    assert_eq!(
        editor.call("DELETE", &end, json!({})).await.status.as_u16(),
        404
    );
    let r = root.call("GET", "/bkt/sharing", json!({})).await;
    assert_eq!(r.json["links"][0]["by"], "reader");

    // A link is worth as much as its creator is allowed at that moment.
    let link = address(&made);
    assert_eq!(status(&e, &link).await, OK);
    let off = json!({"status": "disabled"});
    let r = call(
        &e,
        "POST",
        "/v1/iam/users/reader/status",
        off,
        root.o.clone(),
    )
    .await;
    assert_eq!(r.status, OK, "{:?}", r.json);
    assert_eq!(status(&e, &link).await, FORBIDDEN);
    let on = json!({"status": "active"});
    call(
        &e,
        "POST",
        "/v1/iam/users/reader/status",
        on,
        root.o.clone(),
    )
    .await;
    assert_eq!(status(&e, &link).await, OK);
    let p = "/v1/iam/users/reader/policies/reader-policy";
    let r = call(&e, "DELETE", p, json!({}), root.o.clone()).await;
    assert_eq!(r.status, OK, "{:?}", r.json);
    assert_eq!(status(&e, &link).await, FORBIDDEN);
}

#[tokio::test]
async fn sharing_can_be_switched_off() {
    let mut e = env().await;
    let state = std::sync::Arc::get_mut(&mut e.state).unwrap();
    state.config.s3.sharing = false;
    let (_s3, root) = setup(&e).await;
    assert_eq!(root.publish("a.txt", true).await, FORBIDDEN);
    assert_eq!(root.link("a.txt", 3600, false).await.status, FORBIDDEN);
    assert_eq!(status(&e, "/bkt/a.txt").await, FORBIDDEN);
}

#[tokio::test]
async fn people_get_a_page() {
    let e = env().await;
    let (_s3, _root) = setup(&e).await;
    let html = [("accept", "text/html,*/*")];
    for t in ["/bkt/a.txt", "/bkt/a.txt?share=abc"] {
        let r = visit(&e, "GET", t, &html).await;
        assert_eq!(r.status, FORBIDDEN);
        assert!(r.h("content-type").starts_with("text/html"), "{t}");
        assert!(!r.text().contains("a.txt"));
    }
    let r = visit(&e, "GET", "/bkt/a.txt", &[]).await;
    assert_eq!(r.h("content-type"), "application/xml");
}
