//! What a request leaves behind in the metrics and in the log.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::client::*;
use common::*;
use http_body_util::BodyExt;
use noglobe_server::metrics::ClusterGauges;
use noglobe_server::s3;
use tower::ServiceExt;

/// The value of a metric with these labels, if there is one.
fn metric(e: &Env, name: &str) -> Option<i64> {
    let text = e.state.metrics.render(&ClusterGauges::default()).unwrap();
    let line = text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))?;
    Some(line.parse().unwrap())
}

#[tokio::test]
async fn bytes_are_counted_as_they_pass() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    let received = || metric(&e, "noglobe_s3_received_bytes_total").unwrap();
    let sent = || metric(&e, "noglobe_s3_sent_bytes_total").unwrap();
    assert_eq!((received(), sent()), (0, 0));

    let data = vec![7; 5 * 1024 * 1024];
    let len = i64::try_from(data.len()).unwrap();
    c.put("/bkt/k", &data).await;
    assert_eq!((received(), sent()), (len, 0));
    assert_eq!(c.get("/bkt/k").await.body.len(), data.len());
    assert_eq!((received(), sent()), (len, len));

    // The client goes away after the first piece.
    let before = sent();
    let req = Request::get(c.presign("GET", "/bkt/k", 60, ""))
        .header("host", &c.host)
        .body(Body::empty())
        .unwrap();
    let r = s3::router(e.state.clone()).oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-length"], len.to_string());
    let mut body = r.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    drop(body);
    let took = i64::try_from(first.len()).unwrap();
    assert!(took < len, "{took}");
    assert_eq!(sent() - before, took);
}
