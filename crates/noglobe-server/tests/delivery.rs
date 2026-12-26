//! Notifications and replication, between servers that listen on ports.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode};
use common::client::*;
use common::*;
use noglobe_core::name::BucketName;
use noglobe_meta::Command;
use noglobe_meta::read::VersionEntry;
use noglobe_server::{delivery, s3};
use serde_json::{Value, json};
use tokio::sync::watch;

const VERSIONING: &[u8] =
    b"<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>";

async fn listen(app: axum::Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

struct Site {
    e: Env,
    c: Client,
    o: Opts,
    stop: watch::Sender<bool>,
}

impl Site {
    async fn new() -> Self {
        let e = env().await;
        let c = key(&e.state, "root", None).await;
        let (cookie, csrf, _) = root_full_session(&e).await;
        let (stop, rx) = watch::channel(false);
        tokio::spawn(delivery::run(e.state.clone(), rx));
        let o = with(&cookie, &csrf);
        Self { e, c, o, stop }
    }

    async fn api(&self, method: &str, path: &str, body: Value) -> Resp {
        call(&self.e, method, path, body, self.o.clone()).await
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let r = self.api(method, path, body).await;
        assert!(r.status.is_success(), "{method} {path}: {:?}", r.json);
        r.json
    }

    async fn queue(&self, path: &str) -> Value {
        self.ok("GET", path, json!({})).await["rules"][0]["queue"].clone()
    }

    async fn idle(&self, path: &str) {
        eventually(async || {
            let q = self.queue(path).await;
            q["waiting"] == 0 && q["syncing"] != true
        })
        .await;
    }
}

async fn eventually(f: impl AsyncFn() -> bool) {
    let begun = Instant::now();
    while !f().await {
        assert!(begun.elapsed() < Duration::from_secs(20), "did not happen");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

type Seen = Arc<Mutex<Vec<(HeaderMap, String)>>>;

#[tokio::test]
async fn web_hooks_hear_of_every_change() {
    let s = Site::new().await;
    let (seen, status): (Seen, _) = (Seen::default(), Arc::new(AtomicU16::new(503)));
    let app = {
        let (seen, status) = (seen.clone(), status.clone());
        axum::Router::new().fallback(axum::routing::post(
            move |h: HeaderMap, body: String| async move {
                let code = StatusCode::from_u16(status.load(Ordering::SeqCst)).unwrap();
                if code.is_success() {
                    seen.lock().unwrap().push((h, body));
                }
                code
            },
        ))
    };
    let url = format!("{}/hook?x=1", listen(app).await);
    let t = json!({"name": "orders", "kind": "webhook", "url": url, "secret": "s3cret"});
    s.ok("POST", "/v1/admin/targets", t.clone()).await;
    assert_eq!(
        s.api("POST", "/v1/admin/targets", t).await.status,
        StatusCode::CONFLICT
    );
    let r = s
        .ok("POST", "/v1/admin/targets/orders/test", json!({}))
        .await;
    assert_eq!(r["ok"], false);

    s.c.put("/bkt", b"").await;
    let config = "<NotificationConfiguration><QueueConfiguration><Id>new</Id>\
        <Queue>arn:noglobe:sqs:::orders</Queue><Event>s3:ObjectCreated:*</Event>\
        <Event>s3:ObjectRemoved:*</Event><Event>s3:ObjectTagging:*</Event>\
        <Filter><S3Key><FilterRule><Name>prefix</Name><Value>in/</Value></FilterRule></S3Key></Filter>\
        </QueueConfiguration></NotificationConfiguration>";
    let r =
        s.c.send(
            "PUT",
            "/bkt?notification",
            &[],
            config.replace("orders", "nobody").as_bytes(),
        )
        .await;
    assert_eq!(r.code(), "InvalidArgument");
    let r =
        s.c.send(
            "PUT",
            "/bkt?notification",
            &[],
            config.replace("Tagging", "Restore").as_bytes(),
        )
        .await;
    assert_eq!(r.code(), "InvalidArgument");
    let r = s.c.put("/bkt?notification", config.as_bytes()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(s.c.get("/bkt?notification").await.tag("Id"), "new");
    let r = s.api("DELETE", "/v1/admin/targets/orders", json!({})).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "in use");

    // Nothing is lost while the receiver is down.
    s.c.put("/bkt/in/a%20b", b"hello").await;
    s.c.put("/bkt/out", b"no").await;
    s.c.send(
        "PUT",
        "/bkt/in/c",
        &[("x-amz-copy-source", "/bkt/out")],
        b"",
    )
    .await;
    s.c.put("/bkt/in/c?tagging", b"<Tagging><TagSet/></Tagging>")
        .await;
    s.c.send("DELETE", "/bkt/in/c", &[], b"").await;
    s.c.send("DELETE", "/bkt/in/never", &[], b"").await;
    let path = "/v1/buckets/bkt/notifications";
    eventually(async || s.queue(path).await["error"].is_string()).await;
    assert_eq!(s.queue(path).await["waiting"], 4);
    status.store(200, Ordering::SeqCst);
    s.idle(path).await;
    eventually(async || s.queue(path).await["error"].is_null()).await;

    let seen = seen.lock().unwrap();
    let (h, body) = seen.last().unwrap();
    let v: Value = serde_json::from_str(body).unwrap();
    let names: Vec<_> = v["Records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["eventName"].as_str().unwrap())
        .collect();
    let want = [
        "ObjectCreated:Put",
        "ObjectCreated:Copy",
        "ObjectTagging:Delete",
        "ObjectRemoved:Delete",
    ];
    assert_eq!(names, want);
    let first = &v["Records"][0]["s3"];
    assert_eq!(
        (&first["object"]["key"], &first["object"]["size"]),
        (&json!("in/a%20b"), &json!(5))
    );
    let sig = h["x-noglobe-signature"].to_str().unwrap();
    let (t, mac_) = sig.strip_prefix("t=").unwrap().split_once(",v1=").unwrap();
    assert_eq!(hex(&mac(b"s3cret", &format!("{t}.{body}"))), mac_);
}

/// `a` replicates bucket `src` to bucket `dst` of `b`.
async fn connect(a: &Site, b: &Site, rule: Value) {
    let url = listen(s3::router(b.e.state.clone())).await;
    let t = json!({"name": "b", "kind": "s3", "url": url, "region": "us-east-1",
        "access_key": b.c.id, "secret": b.c.secret});
    a.ok("POST", "/v1/admin/targets", t).await;
    let r = a.ok("POST", "/v1/admin/targets/b/test", json!({})).await;
    assert_eq!(r, json!({"ok": true, "message": ""}));
    a.ok("PUT", REPLICATION, json!({ "rules": [rule] })).await;
}

const REPLICATION: &str = "/v1/buckets/src/replication";

fn rule() -> Value {
    json!({"id": "all", "enabled": true, "target": "b", "bucket": "dst", "deletes": true, "existing": true})
}

#[tokio::test(flavor = "multi_thread")]
async fn objects_are_replicated() {
    let (a, b) = (Site::new().await, Site::new().await);
    a.c.put("/src", b"").await;
    b.c.put("/dst", b"").await;
    a.c.put("/src?versioning", VERSIONING).await;
    b.c.put("/dst?versioning", VERSIONING).await;
    a.c.put("/src/before", b"existing").await;
    let headers = [
        ("content-type", "text/x-test"),
        ("cache-control", "no-store"),
        ("x-amz-meta-name", "a b"),
        ("x-amz-tagging", "a=1&b=%26"),
        ("x-amz-server-side-encryption", "AES256"),
    ];
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i / 7) as u8).collect();
    connect(&a, &b, rule()).await;
    a.c.send("PUT", "/src/d%C3%BC/x%20y%3F", &headers, &big)
        .await;
    a.c.put("/src/k", b"one").await;
    a.c.put("/src/k", b"two").await;
    a.c.put("/src/empty", b"").await;
    a.c.put("/src/gone", b"x").await;
    a.c.send("DELETE", "/src/gone", &[], b"").await;

    // Parts keep their sizes, so the ETag stays the same.
    let r =
        a.c.send("POST", "/src/m?uploads", &[("x-amz-meta-m", "1")], b"")
            .await;
    let id = r.tag("UploadId");
    let mut doc = String::from("<CompleteMultipartUpload>");
    for (n, part) in [(1, vec![1u8; 5 << 20]), (3, vec![3u8; 100])] {
        let r =
            a.c.put(&format!("/src/m?partNumber={n}&uploadId={id}"), &part)
                .await;
        doc += &format!(
            "<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>",
            r.h("etag")
        );
    }
    doc += "</CompleteMultipartUpload>";
    let r =
        a.c.send(
            "POST",
            &format!("/src/m?uploadId={id}"),
            &[],
            doc.as_bytes(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    a.idle(REPLICATION).await;

    let r = b.c.get("/dst/d%C3%BC/x%20y%3F").await;
    assert!(r.body == big, "{}", r.code());
    assert_eq!(
        (r.h("content-type"), r.h("cache-control")),
        ("text/x-test", "no-store")
    );
    assert_eq!(
        (
            r.h("x-amz-tagging-count"),
            r.h("x-amz-server-side-encryption")
        ),
        ("2", "AES256")
    );
    assert_eq!(r.h("x-amz-replication-status"), "REPLICA");
    assert_eq!(r.h("x-amz-meta-name"), "a b");
    assert_eq!(b.c.get("/dst/before").await.body, b"existing");
    assert_eq!(b.c.get("/dst/k").await.body, b"two");
    assert_eq!(
        b.c.get("/dst?versions&prefix=k")
            .await
            .text()
            .matches("<Version>")
            .count(),
        2
    );
    assert_eq!(b.c.get("/dst/empty").await.status, StatusCode::OK);
    assert_eq!(b.c.get("/dst/gone").await.h("x-amz-delete-marker"), "true");
    let (x, y) = (a.c.get("/src/m").await, b.c.get("/dst/m").await);
    assert_eq!((x.h("etag"), &x.body), (y.h("etag"), &y.body));

    // Tags alone, and what the other direction must not send back.
    a.c.put(
        "/src/k?tagging",
        b"<Tagging><TagSet><Tag><Key>t</Key><Value>1</Value></Tag></TagSet></Tagging>",
    )
    .await;
    a.idle(REPLICATION).await;
    assert_eq!(b.c.get("/dst/k?tagging").await.tag("Key"), "t");
    assert_eq!(
        b.c.get("/dst?versions&prefix=k")
            .await
            .text()
            .matches("<Version>")
            .count(),
        2
    );

    // The rule is gone, and with it what waited.
    a.c.send("DELETE", "/src?replication", &[], b"").await;
    a.c.put("/src/late", b"x").await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(b.c.get("/dst/late").await.status, StatusCode::NOT_FOUND);
    let code = a.c.get("/src?replication").await.code();
    assert_eq!(code, "ReplicationConfigurationNotFoundError");
}

/// The list of what exists already is read before it is queued. What changes in
/// between is queued first, and must not be undone by the older version.
#[tokio::test(flavor = "multi_thread")]
async fn existing_objects_do_not_undo_newer_changes() {
    let (a, b) = (Site::new().await, Site::new().await);
    a.c.put("/src", b"").await;
    b.c.put("/dst", b"").await;
    a.c.put("/src?versioning", VERSIONING).await;
    b.c.put("/dst?versioning", VERSIONING).await;
    connect(&a, &b, rule()).await;
    a.idle(REPLICATION).await;
    a.c.put("/src/changed", b"one").await;
    a.c.put("/src/gone", b"x").await;
    a.c.put("/src/same", b"same").await;
    let bucket: BucketName = BucketName::new("src").unwrap();
    let (state, of) = (a.e.state.clone(), bucket.clone());
    let read = move |v: &noglobe_meta::read::ReadView| v.list_versions(&of, "", None, None, 100);
    let items = state.meta.read(read).await.unwrap().entries;
    let items: Vec<_> = items
        .into_iter()
        .filter_map(|e| match e {
            VersionEntry::Version { seq, version, .. } => Some((version.key, seq)),
            VersionEntry::Prefix(_) => None,
        })
        .collect();
    assert_eq!(items.len(), 3);
    a.c.put("/src/changed", b"two").await;
    a.c.send("DELETE", "/src/gone", &[], b"").await;
    let rule = serde_json::from_value(rule()).unwrap();
    let cmd = Command::EnqueueExisting {
        queue: delivery::replicate_queue(&bucket, &rule),
        bucket,
        items,
        at: state.clock.now(),
    };
    state.meta.write(cmd).await.unwrap().unwrap();
    a.idle(REPLICATION).await;
    assert_eq!(b.c.get("/dst/changed").await.body, b"two");
    assert_eq!(b.c.get("/dst/gone").await.h("x-amz-delete-marker"), "true");
    assert_eq!(b.c.get("/dst/same").await.body, b"same");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_sites_replicate_to_each_other() {
    let (a, b) = (Site::new().await, Site::new().await);
    for s in [&a, &b] {
        s.c.put("/src", b"").await;
        s.c.put("/src?versioning", VERSIONING).await;
    }
    let mut r = rule();
    r["bucket"] = "src".into();
    connect(&a, &b, r.clone()).await;
    connect(&b, &a, r).await;
    a.c.put("/src/from-a", b"a").await;
    b.c.put("/src/from-b", b"b").await;
    eventually(async || {
        a.c.get("/src/from-b").await.body == b"b" && b.c.get("/src/from-a").await.body == b"a"
    })
    .await;
    a.c.send("DELETE", "/src/from-b", &[], b"").await;
    eventually(async || b.c.get("/src/from-b").await.status == StatusCode::NOT_FOUND).await;
    // Nothing circles.
    a.idle(REPLICATION).await;
    b.idle(REPLICATION).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    for s in [&a, &b] {
        let all = s.c.get("/src?versions").await.text();
        assert_eq!(all.matches("<Version>").count(), 2, "{all}");
        assert_eq!(all.matches("<DeleteMarker>").count(), 1, "{all}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replication_continues_after_a_failure() {
    let (a, b) = (Site::new().await, Site::new().await);
    a.c.put("/src", b"").await;
    let r = a
        .api("PUT", REPLICATION, json!({ "rules": [rule()] }))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "no such target");
    b.c.put("/dst", b"").await;
    connect(&a, &b, rule()).await;
    // The bucket disappears for a while, then many changes catch up.
    b.c.send("DELETE", "/dst", &[], b"").await;
    for i in 0..600 {
        a.c.put(&format!("/src/k{i}"), format!("{i}").as_bytes())
            .await;
    }
    a.c.put("/src/a/../b", b"cannot be sent").await;
    eventually(async || a.queue(REPLICATION).await["error"].is_string()).await;
    let _ = a.stop.send(true);
    b.c.put("/dst", b"").await;
    // As after a change of the leader: somebody else goes on.
    let (_stop, rx) = watch::channel(false);
    tokio::spawn(delivery::run(a.e.state.clone(), rx));
    a.idle(REPLICATION).await;
    for i in [0, 1, 299, 599] {
        assert_eq!(
            b.c.get(&format!("/dst/k{i}")).await.body,
            format!("{i}").as_bytes()
        );
    }
    let list = b.c.get("/dst?list-type=2&prefix=k").await;
    assert_eq!(list.tag("KeyCount"), "600");
}
