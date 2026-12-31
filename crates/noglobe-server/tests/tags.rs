//! Tags of objects and buckets, and CORS.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::client::*;
use common::*;
use noglobe_iam::model::Target;
use noglobe_meta::iam::IamCommand;
use noglobe_server::{lifecycle, s3};
use serde_json::json;
use tower::ServiceExt;

const DAY: i64 = 24 * 3600;

fn tagging(tags: &[(&str, &str)]) -> Vec<u8> {
    let tag = |(k, v): &(&str, &str)| format!("<Tag><Key>{k}</Key><Value>{v}</Value></Tag>");
    let all: String = tags.iter().map(tag).collect();
    format!("<Tagging><TagSet>{all}</TagSet></Tagging>").into_bytes()
}

async fn allow(e: &Env, name: &str, statement: serde_json::Value) -> Client {
    create_user(e, name, "a long enough password", None).await;
    let put = IamCommand::PutPolicy {
        name: name.into(),
        document: json!({"Version": "2012-10-17", "Statement": statement}).to_string(),
        at: e.state.clock.now(),
    };
    meta_iam(e, put).await;
    let target = Target::User(name.into());
    let policy = name.into();
    meta_iam(e, IamCommand::AttachPolicy { target, policy }).await;
    key(&e.state, name, None).await
}

#[tokio::test]
async fn object_tags() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    let r = c
        .send(
            "PUT",
            "/bkt/k",
            &[("x-amz-tagging", "a=1&b%20c=%C3%BC")],
            b"x",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = c.get("/bkt/k").await;
    assert_eq!(
        (r.h("x-amz-tagging-count"), r.h("x-amz-tagging")),
        ("2", "")
    );
    let r = c.get("/bkt/k?tagging").await;
    assert!(
        r.text().contains("<Key>b c</Key><Value>ü</Value>"),
        "{}",
        r.text()
    );

    let r = c.put("/bkt/k?tagging", &tagging(&[("z", "9")])).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(c.get("/bkt/k?tagging").await.tag("Key"), "z");
    assert_eq!(c.get("/bkt/k").await.body, b"x");
    for bad in [
        tagging(&[("z", "1"), ("z", "2")]),
        tagging(&[("aws:x", "1")]),
        tagging(&(0..11).map(|_| ("k", "v")).collect::<Vec<_>>()),
    ] {
        assert_eq!(
            c.send("PUT", "/bkt/k?tagging", &[], &bad).await.code(),
            "InvalidTag"
        );
    }
    let none = c
        .send("PUT", "/bkt/none?tagging", &[], &tagging(&[("z", "9")]))
        .await;
    assert_eq!(none.code(), "NoSuchKey");
    assert_eq!(c.get("/bkt/none?tagging").await.code(), "NoSuchKey");

    // Copies keep their tags unless told otherwise, also with new metadata.
    let from = ("x-amz-copy-source", "/bkt/k");
    let replace = ("x-amz-metadata-directive", "REPLACE");
    c.send("PUT", "/bkt/copy", &[from, replace], b"").await;
    assert_eq!(c.get("/bkt/copy?tagging").await.tag("Key"), "z");
    let own = [
        from,
        ("x-amz-tagging-directive", "REPLACE"),
        ("x-amz-tagging", "n=1"),
    ];
    c.send("PUT", "/bkt/copy", &own, b"").await;
    assert_eq!(c.get("/bkt/copy?tagging").await.tag("Key"), "n");

    // Multipart uploads bring them along as well.
    let r = c
        .send("POST", "/bkt/m?uploads", &[("x-amz-tagging", "m=1")], b"")
        .await;
    let id = r.tag("UploadId");
    let p = c
        .put(&format!("/bkt/m?partNumber=1&uploadId={id}"), b"part")
        .await;
    let doc = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part></CompleteMultipartUpload>",
        p.h("etag")
    );
    let path = format!("/bkt/m?uploadId={id}");
    assert_eq!(
        c.send("POST", &path, &[], doc.as_bytes()).await.status,
        StatusCode::OK
    );
    assert_eq!(c.get("/bkt/m?tagging").await.tag("Key"), "m");

    let r = c.send("DELETE", "/bkt/k?tagging", &[], b"").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(c.get("/bkt/k?tagging").await.tag("Key"), "");

    // Each version has its own.
    let on = b"<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>";
    c.put("/bkt?versioning", on).await;
    let v1 = c
        .put("/bkt/v", b"1")
        .await
        .h("x-amz-version-id")
        .to_string();
    c.put("/bkt/v", b"2").await;
    let r = c
        .put(
            &format!("/bkt/v?tagging&versionId={v1}"),
            &tagging(&[("old", "")]),
        )
        .await;
    assert_eq!(r.h("x-amz-version-id"), v1);
    assert_eq!(c.get("/bkt/v?tagging").await.tag("Key"), "");
    let r = c.get(&format!("/bkt/v?tagging&versionId={v1}")).await;
    assert_eq!(r.tag("Key"), "old");
    assert_eq!(c.get(&format!("/bkt/v?versionId={v1}")).await.body, b"1");
}

#[tokio::test]
async fn tags_decide_about_access() {
    let e = env().await;
    let root = key(&e.state, "root", None).await;
    root.put("/bkt", b"").await;
    root.send("PUT", "/bkt/open", &[("x-amz-tagging", "team=blue")], b"x")
        .await;
    root.send("PUT", "/bkt/other", &[("x-amz-tagging", "team=red")], b"x")
        .await;
    root.put("/bkt/plain", b"x").await;
    let blue = json!([
        {"Effect": "Allow", "Action": "s3:GetObject", "Resource": "*",
         "Condition": {"StringEquals": {"s3:ExistingObjectTag/team": "blue"}}},
        {"Effect": "Allow", "Action": ["s3:PutObject", "s3:PutObjectTagging"], "Resource": "*",
         "Condition": {"StringEquals": {"s3:RequestObjectTag/team": "blue"}}},
    ]);
    let c = allow(&e, "bob", blue).await;
    assert_eq!(c.get("/bkt/open").await.status, StatusCode::OK);
    for k in ["other", "plain", "none"] {
        assert_eq!(
            c.get(&format!("/bkt/{k}")).await.code(),
            "AccessDenied",
            "{k}"
        );
    }
    let put = async |t: &'static str| {
        c.send("PUT", "/bkt/new", &[("x-amz-tagging", t)], b"x")
            .await
    };
    assert_eq!(put("team=red").await.code(), "AccessDenied");
    assert_eq!(put("team=blue").await.status, StatusCode::OK);
    assert_eq!(
        c.send("PUT", "/bkt/new", &[], b"x").await.code(),
        "AccessDenied"
    );
    let r = c
        .put("/bkt/other?tagging", &tagging(&[("team", "blue")]))
        .await;
    assert_eq!(r.status, StatusCode::OK, "allowed by what is asked for");
    assert_eq!(c.get("/bkt/open").await.h("x-amz-tagging-count"), "");
    assert_eq!(c.get("/bkt/open?tagging").await.code(), "AccessDenied");
    // Marking an object as a replica would hide it from replication.
    let r = c
        .send(
            "PUT",
            "/bkt/new",
            &[
                ("x-amz-tagging", "team=blue"),
                ("x-amz-replication-status", "REPLICA"),
            ],
            b"x",
        )
        .await;
    assert_eq!(r.code(), "AccessDenied");
}

/// Terraform and new SDKs send the tags along with CreateBucket.
#[tokio::test]
async fn a_bucket_can_be_made_with_tags() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    let doc = |tags: &str| {
        format!("<CreateBucketConfiguration><Tags>{tags}</Tags></CreateBucketConfiguration>")
    };
    let team = doc("<Tag><Key>team</Key><Value>web</Value></Tag>");
    let r = c.put("/tagged", team.as_bytes()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(c.get("/tagged?tagging").await.tag("Value"), "web");
    // Wrong tags: no bucket either.
    let r = c
        .send("PUT", "/wrong", &[], doc("<Tag><Key/></Tag>").as_bytes())
        .await;
    assert_eq!(r.code(), "InvalidTag");
    assert_eq!(c.get("/wrong").await.status, StatusCode::NOT_FOUND);
    // Whoever may make buckets may not necessarily tag them.
    let make = json!([{"Effect": "Allow", "Action": ["s3:CreateBucket", "s3:ListBucket"], "Resource": "*"}]);
    let maker = allow(&e, "maker", make).await;
    let r = maker.send("PUT", "/refused", &[], team.as_bytes()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(c.get("/refused").await.status, StatusCode::NOT_FOUND);
    assert_eq!(maker.put("/plain", b"").await.status, StatusCode::OK);
}

#[tokio::test]
async fn bucket_tags_and_rules_by_tag() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    assert_eq!(c.get("/bkt?tagging").await.code(), "NoSuchTagSet");
    let r = c
        .send("PUT", "/bkt?tagging", &[], &tagging(&[("cost", "7")]))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(c.get("/bkt?tagging").await.tag("Value"), "7");
    c.send("DELETE", "/bkt?tagging", &[], b"").await;
    assert_eq!(c.get("/bkt?tagging").await.code(), "NoSuchTagSet");

    let rule = "<LifecycleConfiguration><Rule><ID>r</ID><Filter><And><Prefix>a/</Prefix>\
        <Tag><Key>tmp</Key><Value>yes</Value></Tag></And></Filter><Status>Enabled</Status>\
        <Expiration><Days>1</Days></Expiration></Rule></LifecycleConfiguration>";
    let r = c.put("/bkt?lifecycle", rule.as_bytes()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(c.get("/bkt?lifecycle").await.tag("Key"), "tmp");
    let yes = [("x-amz-tagging", "tmp=yes&x=1")];
    c.send("PUT", "/bkt/a/goes", &yes, b"x").await;
    c.send("PUT", "/bkt/b/stays", &yes, b"x").await;
    c.send("PUT", "/bkt/a/no", &[("x-amz-tagging", "tmp=no")], b"x")
        .await;
    c.put("/bkt/a/plain", b"x").await;
    e.state.clock.advance_secs(3 * DAY);
    assert_eq!(lifecycle::run_once(&e.state).await.unwrap().versions, 1);
    assert_eq!(c.get("/bkt/a/goes").await.status, StatusCode::NOT_FOUND);
    assert_eq!(c.get("/bkt/a/no").await.status, StatusCode::OK);

    // Nothing of a deleted bucket stays for the next one of its name.
    c.put("/gone", b"").await;
    c.send("PUT", "/gone?tagging", &[], &tagging(&[("a", "b")]))
        .await;
    c.send("DELETE", "/gone", &[], b"").await;
    c.put("/gone", b"").await;
    assert_eq!(c.get("/gone?tagging").await.code(), "NoSuchTagSet");
}

#[tokio::test]
async fn cors() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    c.put("/bkt/k", b"x").await;
    let ask = async |origin: &str, method: &str, headers: &str| {
        let r = Request::builder()
            .method("OPTIONS")
            .uri("/bkt/k")
            .header("origin", origin)
            .header("access-control-request-method", method)
            .header("access-control-request-headers", headers)
            .body(Body::empty())
            .unwrap();
        s3::router(e.state.clone()).oneshot(r).await.unwrap()
    };
    let page = "https://app.example.com";
    assert_eq!(ask(page, "PUT", "").await.status(), StatusCode::FORBIDDEN);
    assert_eq!(c.get("/bkt?cors").await.code(), "NoSuchCORSConfiguration");
    let rule = "<CORSConfiguration><CORSRule><AllowedOrigin>https://*.example.com</AllowedOrigin>\
        <AllowedMethod>GET</AllowedMethod><AllowedMethod>PUT</AllowedMethod>\
        <AllowedHeader>*</AllowedHeader><ExposeHeader>ETag</ExposeHeader>\
        <MaxAgeSeconds>600</MaxAgeSeconds></CORSRule></CORSConfiguration>";
    assert_eq!(
        c.put("/bkt?cors", rule.as_bytes()).await.status,
        StatusCode::OK
    );

    let r = ask(page, "PUT", "Content-Type, x-amz-date").await;
    let h = |n: &str| r.headers().get(n).map(|v| v.to_str().unwrap().to_string());
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(h("access-control-allow-origin").as_deref(), Some(page));
    assert_eq!(
        h("access-control-allow-headers").as_deref(),
        Some("content-type, x-amz-date")
    );
    assert_eq!(h("access-control-max-age").as_deref(), Some("600"));
    assert_eq!(h("access-control-allow-credentials"), None);
    assert_eq!(
        ask(page, "DELETE", "").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ask("https://evil.net", "PUT", "").await.status(),
        StatusCode::FORBIDDEN
    );

    let r = c.send("GET", "/bkt/k", &[("origin", page)], b"").await;
    assert_eq!(
        (r.h("access-control-allow-origin"), r.h("vary")),
        (page, "Origin")
    );
    assert_eq!(r.h("access-control-expose-headers"), "ETag");
    let r = c.send("GET", "/bkt/none", &[("origin", page)], b"").await;
    assert_eq!(
        (r.status, r.h("access-control-allow-origin")),
        (StatusCode::NOT_FOUND, page)
    );
    let r = c
        .send("GET", "/bkt/k", &[("origin", "https://evil.net")], b"")
        .await;
    assert_eq!(r.h("access-control-allow-origin"), "");
    c.send("DELETE", "/bkt?cors", &[], b"").await;
    assert_eq!(ask(page, "PUT", "").await.status(), StatusCode::FORBIDDEN);
}
