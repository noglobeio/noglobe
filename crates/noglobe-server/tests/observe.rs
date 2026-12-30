//! What a request leaves behind in the metrics and in the log.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use common::client::*;
use common::*;
use http_body_util::BodyExt;
use noglobe_iam::model::Target;
use noglobe_iam::token::new_secret_key;
use noglobe_meta::iam::IamCommand;
use noglobe_server::metrics::ClusterGauges;
use noglobe_server::s3;
use serde_json::{Value, json};
use tower::ServiceExt;

/// The lines of the log, as text or JSON, while this is alive. Only of this
/// thread, on which all of a test runs.
struct Log {
    lines: Arc<Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn begin(json: bool) -> Self {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let to = lines.clone();
        let log = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Lines(to.clone()));
        let guard = if json {
            tracing::subscriber::set_default(log.json().finish())
        } else {
            tracing::subscriber::set_default(log.finish())
        };
        Self {
            lines,
            _guard: guard,
        }
    }

    fn text(&self) -> String {
        String::from_utf8(self.lines.lock().unwrap().clone()).unwrap()
    }

    /// The fields of all entries of a target, from a log in JSON.
    fn of(&self, target: &str) -> Vec<Value> {
        let all = self.text();
        let all = all
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        all.filter(|v| v["target"] == target)
            .map(|v| v["fields"].clone())
            .collect()
    }
}

/// Opens a presigned address from `peer`.
async fn open(e: &Env, c: &Client, address: &str, peer: &str, forwarded: &str) -> StatusCode {
    let mut req = Request::get(address)
        .header("host", &c.host)
        .header("x-forwarded-for", forwarded)
        .body(Body::empty())
        .unwrap();
    let peer: SocketAddr = format!("{peer}:5555").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(peer));
    let r = s3::router(e.state.clone()).oneshot(req).await.unwrap();
    let status = r.status();
    r.into_body().collect().await.unwrap();
    status
}

/// The value of a metric with these labels, if there is one.
fn metric(e: &Env, name: &str) -> Option<i64> {
    let text = e.state.metrics.render(&ClusterGauges::default()).unwrap();
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))?;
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

#[tokio::test]
async fn a_refused_request_can_be_traced_to_its_client() {
    let proxies = "trusted_proxies = [\"10.0.0.1/32\"]";
    let e = env_s3("127.0.0.1:0", proxies, "", true).await;
    let root = key(&e.state, "root", None).await;
    root.put("/bkt", b"").await;
    create_user(&e, "ann", &new_secret_key(), None).await;
    let ann = key(&e.state, "ann", None).await;
    let address = ann.presign("GET", "/bkt/k", 60, "");

    let log = Log::begin(true);
    // Through the proxy, and from somebody who only claims to be one.
    for (peer, ip) in [("10.0.0.1", "203.0.113.9"), ("192.0.2.7", "192.0.2.7")] {
        let status = open(&e, &ann, &address, peer, "203.0.113.9").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let denied = log.of("audit").pop().unwrap();
        assert_eq!(denied["event"], "s3.denied");
        assert_eq!(denied["user"], "ann");
        assert_eq!(denied["ip"], format!("Some({ip})"));
        assert_eq!(denied["request_id"].as_str().unwrap().len(), 32);
    }
    // The id is the one the client was told.
    let r = ann.get("/bkt/k").await;
    let denied = log.of("audit").pop().unwrap();
    assert_eq!(denied["request_id"], r.h("x-amz-request-id"));
}

#[tokio::test]
async fn the_access_log_has_one_line_for_each_request_and_no_secrets() {
    let e = env_with("[log]\naccess = true\n", true).await;
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    c.put("/bkt/a%20b", b"hello").await;

    let log = Log::begin(true);
    let r = c.get("/bkt/a%20b").await;
    let line = log.of("access").pop().unwrap();
    assert_eq!(line["request_id"], r.h("x-amz-request-id"));
    assert_eq!(line["method"], "GET");
    assert_eq!(
        (&line["bucket"], &line["key"]),
        (&"bkt".into(), &"a b".into())
    );
    assert_eq!(line["status"], 200);
    assert!(line["duration_ms"].is_u64());
    assert_eq!((&line["received"], &line["sent"]), (&0.into(), &5.into()));
    assert_eq!(
        (&line["user"], &line["access_key"]),
        (&"root".into(), &c.id.clone().into())
    );
    c.put("/bkt/c", b"four").await;
    assert_eq!(log.of("access").pop().unwrap()["received"], 4);

    // A presigned address opens the object for whoever reads it.
    let address = c.presign("GET", "/bkt/a%20b", 60, "");
    let signature = address.rsplit_once('=').unwrap().1;
    assert_eq!(
        open(&e, &c, &address, "192.0.2.7", "").await,
        StatusCode::OK
    );
    assert_eq!(log.of("access").pop().unwrap()["ip"], "192.0.2.7");
    // Nobody is named if the signature is wrong.
    let wrong = address.replace(signature, &"0".repeat(64));
    assert_eq!(
        open(&e, &c, &wrong, "192.0.2.7", "").await,
        StatusCode::FORBIDDEN
    );
    let line = log.of("access").pop().unwrap();
    assert_eq!(
        (&line["status"], &line["user"]),
        (&403.into(), &Value::Null)
    );
    assert_eq!(log.of("access").len(), 4);
    let lines: String = log.of("access").iter().map(Value::to_string).collect();
    let secrets = [signature, "Signature", "AWS4-HMAC"];
    let leaked = secrets.iter().position(|s| lines.contains(s));
    assert_eq!(leaked, None, "which of them is in the log");
}

#[tokio::test]
async fn a_key_cannot_forge_lines_of_the_access_log() {
    let e = env_with("[log]\naccess = true\n", true).await;
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    let log = Log::begin(false);
    c.get("/bkt/x%0A2027-01-01T00:00:00Z%20%20INFO%20access:%20forged")
        .await;
    let text = log.text();
    assert!(text.contains("forged"), "{text}");
    assert!(
        !text.lines().any(|l| l.starts_with("2027-01-01T00:00:00Z")),
        "{text}"
    );
}

#[tokio::test]
async fn the_access_log_is_off_by_default() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    let log = Log::begin(true);
    c.put("/bkt", b"").await;
    assert!(log.of("access").is_empty());
}

#[tokio::test]
async fn sign_ins_and_refusals_are_counted() {
    let limits = "[auth]\nip_threshold = 1000\nlockout_threshold = 2\n";
    let e = env_with(limits, true).await;
    let pw = new_secret_key();
    create_user(&e, "ann", &pw, None).await;
    let doc = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"console:Login","Resource":"*"}]}"#;
    let put = IamCommand::PutPolicy {
        name: "login".into(),
        document: doc.into(),
        at: e.state.clock.now(),
    };
    meta_iam(&e, put).await;
    let attach = IamCommand::AttachPolicy {
        target: Target::User("ann".into()),
        policy: "login".into(),
    };
    meta_iam(&e, attach).await;
    let sign_ins = || {
        ["success", "failure", "locked"]
            .map(|r| metric(&e, &format!("noglobe_sign_ins_total{{result=\"{r}\"}}")).unwrap())
    };
    let denied = |s: &str| {
        metric(
            &e,
            &format!("noglobe_requests_denied_total{{service=\"{s}\"}}"),
        )
        .unwrap()
    };
    assert_eq!(sign_ins(), [0, 0, 0]);

    assert_eq!(
        login(&e, "ann", "wrong").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(sign_ins(), [0, 1, 0]);
    let r = login(&e, "ann", &pw).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    assert_eq!(sign_ins(), [1, 1, 0]);

    // The password of root is only the first step.
    root_full_session(&e).await;
    assert_eq!(sign_ins(), [2, 1, 0]);

    let who = with(&r.cookie().unwrap(), &r.csrf());
    let users = call(&e, "GET", "/v1/iam/users", json!({}), who).await;
    assert_eq!(users.status, StatusCode::FORBIDDEN);
    assert_eq!((denied("s3"), denied("iam")), (0, 1));
    let c = key(&e.state, "ann", None).await;
    assert_eq!(c.get("/bkt").await.status, StatusCode::FORBIDDEN);
    assert_eq!((denied("s3"), denied("iam")), (1, 1));

    for _ in 0..2 {
        login(&e, "ann", "wrong").await;
    }
    assert_eq!(metric(&e, "noglobe_accounts_locked_total"), Some(1));
    login(&e, "ann", &pw).await;
    assert_eq!(sign_ins(), [2, 3, 1]);
}
