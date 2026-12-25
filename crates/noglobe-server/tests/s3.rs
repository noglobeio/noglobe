//! The S3 API end to end over the router: real signatures, real disks.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use common::*;
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use noglobe_core::id::ClusterId;
use noglobe_core::manifest::VersionBody;
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_disk::FormatOptions;
use noglobe_iam::model::{ACCESS_KEY_PURPOSE, AccessKeyRecord, KeyStatus};
use noglobe_meta::iam::IamCommand;
use noglobe_s3::uri::{Query, encode};
use noglobe_server::{AppState, Config, identity, maintenance, s3, startup};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const DAY: i64 = 24 * 3600;
const UNSIGNED: &str = "UNSIGNED-PAYLOAD";

fn hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(b)
}

fn mac(k: &[u8], d: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(k).unwrap();
    m.update(d.as_bytes());
    m.finalize().into_bytes().to_vec()
}

#[derive(Clone)]
struct Client {
    state: Arc<AppState>,
    id: String,
    secret: String,
}

#[derive(Debug)]
struct R {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl R {
    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
    fn code(&self) -> String {
        self.tag("Code")
    }
    fn tag(&self, name: &str) -> String {
        let t = self.text();
        t.split_once(&format!("<{name}>"))
            .and_then(|(_, r)| r.split_once(&format!("</{name}>")))
            .map(|(v, _)| v.replace("&quot;", "\""))
            .unwrap_or_default()
    }
    fn h(&self, n: &str) -> &str {
        self.headers.get(n).map_or("", |v| v.to_str().unwrap())
    }
}

impl Client {
    /// `target` is path and query, already encoded.
    async fn send(&self, method: &str, target: &str, extra: &[(&str, &str)], body: &[u8]) -> R {
        let hash = hex(&Sha256::digest(body));
        self.send_as(method, target, extra, body.to_vec(), &hash)
            .await
    }

    async fn send_as(
        &self,
        m: &str,
        target: &str,
        extra: &[(&str, &str)],
        body: Vec<u8>,
        hash: &str,
    ) -> R {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let secs = self.state.clock.now().0 / 1_000_000_000;
        let (y, mo, d, h, mi, s) = noglobe_s3::sigv4::civil(secs);
        let day = format!("{y:04}{mo:02}{d:02}");
        let date = format!("{day}T{h:02}{mi:02}{s:02}Z");
        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), "127.0.0.1:9000".into()),
            ("x-amz-content-sha256".into(), hash.into()),
            ("x-amz-date".into(), date.clone()),
        ];
        headers.extend(extra.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        headers.sort();
        let names: Vec<_> = headers.iter().map(|(k, _)| k.as_str()).collect();
        let signed = names.join(";");
        let mut q: Vec<_> = Query::parse(query)
            .unwrap()
            .0
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    encode(k.as_bytes(), false),
                    encode(v.as_bytes(), false)
                )
            })
            .collect();
        q.sort();
        let lines: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let canonical = format!("{m}\n{path}\n{}\n{lines}\n{signed}\n{hash}", q.join("&"));
        let scope = format!("{day}/us-east-1/s3/aws4_request");
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let mut k = mac(format!("AWS4{}", self.secret).as_bytes(), &day);
        for part in ["us-east-1", "s3", "aws4_request"] {
            k = mac(&k, part);
        }
        let sig = hex(&mac(&k, &to_sign));
        headers.push((
            "authorization".into(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={sig}",
                self.id
            ),
        ));
        headers.push(("content-length".into(), body.len().to_string()));
        raw(&self.state, m, target, &headers, Body::from(body)).await
    }

    async fn put(&self, path: &str, body: &[u8]) -> R {
        let r = self.send("PUT", path, &[], body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        r
    }
    async fn get(&self, path: &str) -> R {
        self.send("GET", path, &[], b"").await
    }
}

async fn raw(
    state: &Arc<AppState>,
    m: &str,
    target: &str,
    headers: &[(String, String)],
    body: Body,
) -> R {
    let mut b = Request::builder()
        .method(Method::from_bytes(m.as_bytes()).unwrap())
        .uri(target);
    for (k, v) in headers {
        b = b.header(k, v);
    }
    let r = s3::router(state.clone())
        .oneshot(b.body(body).unwrap())
        .await
        .unwrap();
    let (status, headers) = (r.status(), r.headers().clone());
    let body = r
        .into_body()
        .collect()
        .await
        .map(|b| b.to_bytes().to_vec())
        .unwrap_or_default();
    R {
        status,
        headers,
        body,
    }
}

async fn key(state: &Arc<AppState>, owner: &str, session: Option<&str>) -> Client {
    let (id, secret) = (
        noglobe_iam::token::new_access_key_id(),
        noglobe_iam::token::new_secret_key(),
    );
    let sealed = noglobe_iam::secret::seal(
        &state.identity.master_keys[0],
        ACCESS_KEY_PURPOSE,
        id.as_bytes(),
        secret.as_bytes(),
    );
    let cmd = IamCommand::CreateAccessKey {
        key: Box::new(AccessKeyRecord {
            access_key_id: id.clone(),
            owner: owner.into(),
            sealed_secret: sealed,
            status: KeyStatus::Active,
            created_at: state.clock.now(),
            expires_at: None,
            session_policy: session.map(str::to_string),
            description: String::new(),
        }),
    };
    state
        .meta
        .write(noglobe_meta::Command::Iam(cmd))
        .await
        .unwrap()
        .unwrap();
    Client {
        state: state.clone(),
        id,
        secret,
    }
}

async fn root(e: &Env) -> Client {
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    c
}

/// A user whose only policy is `doc`.
async fn user(e: &Env, name: &str, doc: &str) -> Client {
    create_user(e, name, "a long enough password", None).await;
    let put = IamCommand::PutPolicy {
        name: format!("{name}-policy"),
        document: doc.into(),
        at: e.state.clock.now(),
    };
    meta_iam(e, put).await;
    meta_iam(
        e,
        IamCommand::AttachPolicy {
            target: noglobe_iam::model::Target::User(name.into()),
            policy: format!("{name}-policy"),
        },
    )
    .await;
    key(&e.state, name, None).await
}

fn allow(action: &str, resource: &str) -> String {
    format!(
        r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Action":{action},"Resource":{resource}}}]}}"#
    )
}

fn files(e: &Env) -> usize {
    e.state.stores.iter().map(|s| s.list().unwrap().len()).sum()
}

fn staging(e: &Env) -> usize {
    std::fs::read_dir(e.state.stores[0].disk().layout().staging())
        .unwrap()
        .count()
}

/// Deterministic, incompressible-looking test data.
fn data(len: usize) -> Vec<u8> {
    let mut x = 0x9e37_79b9_u32;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x.to_le_bytes()[1]
        })
        .collect()
}

fn b64(b: &[u8]) -> String {
    data_encoding::BASE64.encode(b)
}

#[tokio::test]
async fn objects_roundtrip() {
    let e = env().await;
    let c = root(&e).await;
    let body = data(20 * 1024 * 1024 + 13);
    let h = [
        ("content-type", "text/plain"),
        ("x-amz-meta-color", "blue"),
        ("cache-control", "max-age=5"),
    ];
    let r = c.send("PUT", "/bkt/dir/big%20file", &h, &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let etag = r.h("etag").to_string();
    assert_eq!(files(&e), 3, "8 MiB chunks");
    let g = c.get("/bkt/dir/big%20file").await;
    assert_eq!(g.status, StatusCode::OK);
    assert!(g.body == body, "content differs");
    assert_eq!(g.h("etag"), etag);
    assert_eq!(g.h("content-type"), "text/plain");
    assert_eq!(g.h("x-amz-meta-color"), "blue");
    assert_eq!(g.h("cache-control"), "max-age=5");
    assert_eq!(g.h("content-security-policy"), "sandbox");
    // A range across the first chunk boundary.
    let (a, b) = (8 * 1024 * 1024 - 5, 8 * 1024 * 1024 + 9);
    let range = format!("bytes={a}-{b}");
    let g = c
        .send("GET", "/bkt/dir/big%20file", &[("range", &range)], b"")
        .await;
    assert_eq!(g.status, StatusCode::PARTIAL_CONTENT);
    assert!(g.body == body[a..=b]);
    assert_eq!(
        g.h("content-range"),
        format!("bytes {a}-{b}/{}", body.len())
    );
    let g = c
        .send(
            "GET",
            "/bkt/dir/big%20file",
            &[("range", "bytes=99999999-")],
            b"",
        )
        .await;
    assert_eq!(
        (g.status.as_u16(), g.code().as_str()),
        (416, "InvalidRange")
    );
    let head = c.send("HEAD", "/bkt/dir/big%20file", &[], b"").await;
    assert_eq!(head.h("content-length"), body.len().to_string());
    assert!(head.body.is_empty());
    let g = c
        .send(
            "GET",
            "/bkt/dir/big%20file",
            &[("if-none-match", &etag)],
            b"",
        )
        .await;
    assert_eq!(g.status, StatusCode::NOT_MODIFIED);
    let g = c
        .send("GET", "/bkt/dir/big%20file", &[("if-match", "\"x\"")], b"")
        .await;
    assert_eq!(g.status, StatusCode::PRECONDITION_FAILED);
    // Empty objects.
    c.put("/bkt/empty", b"").await;
    let g = c.get("/bkt/empty").await;
    assert_eq!((g.status.as_u16(), g.body.len()), (200, 0));
    assert_eq!(g.h("etag"), "\"d41d8cd98f00b204e9800998ecf8427e\"");
    // Delete is idempotent.
    for _ in 0..2 {
        let d = c.send("DELETE", "/bkt/empty", &[], b"").await;
        assert_eq!(d.status, StatusCode::NO_CONTENT);
    }
    assert_eq!(c.get("/bkt/empty").await.code(), "NoSuchKey");
}

#[tokio::test]
async fn nothing_works_without_valid_credentials() {
    let e = env().await;
    let c = root(&e).await;
    c.put("/bkt/k", b"secret").await;
    for (m, t) in [
        ("GET", "/"),
        ("GET", "/bkt"),
        ("GET", "/bkt/k"),
        ("PUT", "/bkt/n"),
        ("DELETE", "/bkt/k"),
        ("POST", "/bkt?delete"),
    ] {
        let h = [("host".to_string(), "127.0.0.1:9000".to_string())];
        let r = raw(&e.state, m, t, &h, Body::from("x")).await;
        assert_eq!(
            (r.status.as_u16(), r.code().as_str()),
            (403, "AccessDenied"),
            "{m} {t}"
        );
    }
    let host = [("host".to_string(), "127.0.0.1:9000".to_string())];
    let v2 = "/bkt/k?AWSAccessKeyId=NK&Signature=x&Expires=9999999999";
    let r = raw(&e.state, "GET", v2, &host, Body::empty()).await;
    assert_eq!(r.code(), "InvalidRequest");
    assert!(r.text().contains("s3v4"), "{}", r.text());
    let wrong = Client {
        secret: "nope".into(),
        ..c.clone()
    };
    assert_eq!(wrong.get("/bkt/k").await.code(), "SignatureDoesNotMatch");
    let unknown = Client {
        id: "NKAAAAAAAAAAAAAAAAAA".into(),
        ..c.clone()
    };
    assert_eq!(unknown.get("/bkt/k").await.code(), "InvalidAccessKeyId");
    meta_iam(
        &e,
        IamCommand::SetAccessKeyStatus {
            access_key_id: c.id.clone(),
            status: KeyStatus::Inactive,
        },
    )
    .await;
    assert_eq!(c.get("/bkt/k").await.code(), "AccessDenied");
}

#[tokio::test]
async fn damaged_uploads_leave_nothing_behind() {
    let e = env().await;
    let c = root(&e).await;
    let body = data(9 * 1024 * 1024);
    let lie = hex(&Sha256::digest(b"other"));
    let r = c.send_as("PUT", "/bkt/k", &[], body.clone(), &lie).await;
    assert_eq!(r.code(), "XAmzContentSHA256Mismatch");
    let md5 = b64(&[0; 16]);
    let r = c
        .send("PUT", "/bkt/k", &[("content-md5", &md5)], &body)
        .await;
    assert_eq!(r.code(), "BadDigest");
    let crc = b64(&[0; 4]);
    let r = c
        .send("PUT", "/bkt/k", &[("x-amz-checksum-crc32c", &crc)], &body)
        .await;
    assert_eq!(r.code(), "BadDigest");
    // aws-chunked that ends early.
    let h = [
        ("x-amz-decoded-content-length", "99"),
        ("x-amz-trailer", "x-amz-checksum-crc32"),
    ];
    let short = b"5\r\nhello\r\n0\r\nx-amz-checksum-crc32:NhCmhg==\r\n\r\n".to_vec();
    let mode = "STREAMING-UNSIGNED-PAYLOAD-TRAILER";
    let r = c.send_as("PUT", "/bkt/k", &h, short.clone(), mode).await;
    assert_eq!(r.code(), "IncompleteBody");
    assert_eq!(c.get("/bkt/k").await.code(), "NoSuchKey");
    assert_eq!((files(&e), staging(&e)), (0, 0));
    let left = e
        .state
        .meta
        .read(|v| Ok((v.open_intents(9)?.len(), v.aborted_intents(9)?.len())))
        .await;
    assert_eq!(left.unwrap(), (0, 0));
    // The same frame with the right length is accepted and its CRC returned.
    let h = [
        ("x-amz-decoded-content-length", "5"),
        h[1],
        ("content-encoding", "aws-chunked"),
    ];
    let r = c.send_as("PUT", "/bkt/k", &h, short, mode).await;
    assert_eq!(
        (r.status, r.h("x-amz-checksum-crc32")),
        (StatusCode::OK, "NhCmhg=="),
        "{}",
        r.text()
    );
    let g = c
        .send("GET", "/bkt/k", &[("x-amz-checksum-mode", "ENABLED")], b"")
        .await;
    assert_eq!(
        (g.body.as_slice(), g.h("x-amz-checksum-crc32")),
        (&b"hello"[..], "NhCmhg==")
    );
    assert_eq!(
        g.h("content-encoding"),
        "",
        "aws-chunked is not an object property"
    );
}

#[tokio::test]
async fn a_disconnected_upload_is_cleaned_up() {
    let e = env().await;
    let c = root(&e).await;
    // A body that fails after the first chunk was already written.
    let parts: Vec<Result<bytes::Bytes, std::io::Error>> = vec![
        Ok(data(9 * 1024 * 1024).into()),
        Err(std::io::Error::other("connection reset")),
    ];
    let bucket = BucketName::new("bkt").unwrap();
    let rec = e
        .state
        .meta
        .read(move |v| v.bucket(&bucket))
        .await
        .unwrap()
        .unwrap();
    let payload = noglobe_server::objects::Payload::new(
        Body::from_stream(futures_util::stream::iter(parts)),
        None,
        20 * 1024 * 1024,
        noglobe_server::objects::Verifier::new(None, None, None, None),
    );
    let r = noglobe_server::objects::put(
        e.state.clone(),
        rec,
        ObjectKey::new("k").unwrap(),
        Default::default(),
        None,
        noglobe_server::objects::Source::Client(Box::new(payload)),
    )
    .await;
    assert_eq!(r.unwrap_err().code, noglobe_s3::Code::IncompleteBody);
    assert_eq!((files(&e), staging(&e)), (0, 0));
    assert_eq!(c.get("/bkt/k").await.code(), "NoSuchKey");
}

#[tokio::test]
async fn conditional_writes() {
    let e = env().await;
    let c = root(&e).await;
    let create = [("if-none-match", "*")];
    let r = c.send("PUT", "/bkt/k", &create, b"one").await;
    assert_eq!(r.status, StatusCode::OK);
    let etag = r.h("etag").to_string();
    assert_eq!(
        c.send("PUT", "/bkt/k", &create, b"two").await.code(),
        "PreconditionFailed"
    );
    let r = c
        .send("PUT", "/bkt/k", &[("if-match", &etag)], b"two")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        c.send("PUT", "/bkt/k", &[("if-match", &etag)], b"three")
            .await
            .code(),
        "PreconditionFailed"
    );
    assert_eq!(c.get("/bkt/k").await.body, b"two");
    // Of many simultaneous creations exactly one wins.
    let jobs: Vec<_> = (0..8)
        .map(|i| {
            let c = c.clone();
            tokio::spawn(async move {
                let body = format!("writer {i}");
                (
                    c.send("PUT", "/bkt/race", &create, body.as_bytes())
                        .await
                        .status,
                    body,
                )
            })
        })
        .collect();
    let mut winners = Vec::new();
    for j in jobs {
        let (s, b) = j.await.unwrap();
        if s == StatusCode::OK {
            winners.push(b);
        }
    }
    assert_eq!(winners.len(), 1);
    assert_eq!(c.get("/bkt/race").await.text(), winners[0]);
}

#[tokio::test]
async fn multipart_and_copies() {
    let e = env().await;
    let c = root(&e).await;
    let h = [
        ("content-type", "video/mp4"),
        ("x-amz-checksum-algorithm", "CRC32"),
    ];
    let r = c.send("POST", "/bkt/v?uploads", &h, b"").await;
    let id = r.tag("UploadId");
    assert!(!id.is_empty(), "{}", r.text());
    let (one, two) = (data(5 * 1024 * 1024), data(1000));
    let mut doc = String::from("<CompleteMultipartUpload>");
    for (n, body) in [(1, &one), (2, &two)] {
        let r = c
            .put(&format!("/bkt/v?partNumber={n}&uploadId={id}"), body)
            .await;
        doc += &format!(
            "<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>",
            r.h("etag")
        );
    }
    doc += "</CompleteMultipartUpload>";
    let r = c.get(&format!("/bkt/v?uploadId={id}&max-parts=1")).await;
    assert_eq!(
        (r.tag("PartNumber"), r.tag("IsTruncated")),
        ("1".into(), "true".into())
    );
    assert_eq!(c.get("/bkt?uploads").await.tag("UploadId"), id);
    assert_eq!(c.get("/bkt/v").await.code(), "NoSuchKey");
    for _ in 0..2 {
        // The second completion is a harmless repetition.
        let r = c
            .send(
                "POST",
                &format!("/bkt/v?uploadId={id}"),
                &[],
                doc.as_bytes(),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert!(r.tag("ETag").ends_with("-2\""));
    }
    let whole = [one.as_slice(), &two].concat();
    let g = c.get("/bkt/v").await;
    assert!(g.body == whole);
    assert_eq!(g.h("content-type"), "video/mp4");

    let r = c
        .send("PUT", "/bkt/copy", &[("x-amz-copy-source", "/bkt/v")], b"")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let g = c.get("/bkt/copy").await;
    assert!(g.body == whole && g.h("content-type") == "video/mp4");
    let same = [("x-amz-copy-source", "bkt/copy")];
    assert_eq!(
        c.send("PUT", "/bkt/copy", &same, b"").await.code(),
        "InvalidRequest"
    );
    let replace = [
        same[0],
        ("x-amz-metadata-directive", "REPLACE"),
        ("content-type", "a/b"),
    ];
    assert_eq!(
        c.send("PUT", "/bkt/copy", &replace, b"").await.status,
        StatusCode::OK
    );
    assert_eq!(c.get("/bkt/copy").await.h("content-type"), "a/b");
    // UploadPartCopy of a range, then abort: parts disappear.
    let id = c
        .send("POST", "/bkt/p?uploads", &[], b"")
        .await
        .tag("UploadId");
    let part = [
        ("x-amz-copy-source", "/bkt/v"),
        ("x-amz-copy-source-range", "bytes=1-9"),
    ];
    let t = format!("/bkt/p?partNumber=1&uploadId={id}");
    let r = c.send("PUT", &t, &part, b"").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        c.send("DELETE", &format!("/bkt/p?uploadId={id}"), &[], b"")
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(c.send("PUT", &t, &part, b"").await.code(), "NoSuchUpload");
    let before = files(&e);
    let rep = maintenance::run_once(&e.state).await.unwrap();
    assert_eq!((rep.deleted_chunks, files(&e)), (1, before - 1));
}

#[tokio::test]
async fn listings() {
    let e = env().await;
    let c = root(&e).await;
    for k in ["a%26b", "d/1", "d/2", "z%20z"] {
        c.put(&format!("/bkt/{k}"), b"x").await;
    }
    let r = c.get("/bkt?list-type=2&delimiter=%2F").await;
    let t = r.text();
    assert!(
        t.contains("<Key>a&amp;b</Key>") && t.contains("<CommonPrefixes><Prefix>d/</Prefix>"),
        "{t}"
    );
    assert_eq!(r.tag("KeyCount"), "3");
    let (mut seen, mut token) = (Vec::new(), String::new());
    loop {
        let extra = if token.is_empty() {
            String::new()
        } else {
            format!("&continuation-token={}", encode(token.as_bytes(), false))
        };
        let r = c
            .get(&format!(
                "/bkt?list-type=2&max-keys=1&encoding-type=url{extra}"
            ))
            .await;
        seen.push(r.tag("Key"));
        token = r.tag("NextContinuationToken");
        if r.tag("IsTruncated") == "false" {
            break;
        }
    }
    assert_eq!(seen, ["a%26b", "d/1", "d/2", "z%20z"]);
    let r = c.get("/bkt?marker=d%2F1&prefix=d").await;
    assert!(r.text().contains("<Key>d/2</Key>") && !r.text().contains("<Key>d/1</Key>"));
    assert_eq!(c.get("/bkt?max-keys=x").await.code(), "InvalidArgument");
    let doc = "<Delete><Object><Key>d/1</Key></Object><Object><Key>ghost</Key></Object></Delete>";
    let r = c.send("POST", "/bkt?delete", &[], doc.as_bytes()).await;
    assert_eq!(r.text().matches("<Deleted>").count(), 2);
    assert_eq!(c.get("/bkt/d/1").await.code(), "NoSuchKey");
    assert_eq!(
        c.send("DELETE", "/bkt", &[], b"").await.code(),
        "BucketNotEmpty"
    );
}

#[tokio::test]
async fn policies_are_enforced() {
    let e = env().await;
    let r = root(&e).await;
    r.put("/bkt/pub/x", b"x").await;
    r.put("/bkt/priv/x", b"x").await;
    let u = user(
        &e,
        "ann",
        &allow(r#""s3:GetObject""#, r#""arn:aws:s3:::bkt/pub/*""#),
    )
    .await;
    assert_eq!(u.get("/bkt/pub/x").await.body, b"x");
    for (m, t) in [
        ("GET", "/bkt/priv/x"),
        ("PUT", "/bkt/pub/y"),
        ("DELETE", "/bkt/pub/x"),
        ("GET", "/bkt"),
        ("GET", "/"),
        ("PUT", "/new"),
        ("DELETE", "/bkt"),
        ("GET", "/bkt?policy"),
        ("GET", "/nosuchbucket/k"),
    ] {
        assert_eq!(
            u.send(m, t, &[], b"").await.code(),
            "AccessDenied",
            "{m} {t}"
        );
    }
    // Without ListBucket, a missing key is not revealed.
    assert_eq!(u.get("/bkt/pub/ghost").await.code(), "AccessDenied");
    // Copying needs read access to the source.
    let w = user(
        &e,
        "wil",
        &allow(r#""s3:PutObject""#, r#""arn:aws:s3:::bkt/*""#),
    )
    .await;
    assert_eq!(
        w.send(
            "PUT",
            "/bkt/steal",
            &[("x-amz-copy-source", "/bkt/priv/x")],
            b""
        )
        .await
        .code(),
        "AccessDenied"
    );
    // A bucket policy grants, and denies even what the identity allows.
    let doc = r#"{"Version":"2012-10-17","Statement":[
        {"Effect":"Allow","Principal":{"AWS":"arn:aws:iam:::user/ann"},"Action":"s3:GetObject","Resource":"arn:aws:s3:::bkt/priv/*"},
        {"Effect":"Deny","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::bkt/pub/*"}]}"#;
    let p = r.send("PUT", "/bkt?policy", &[], doc.as_bytes()).await;
    let doc = if p.status == StatusCode::NO_CONTENT {
        doc.to_string()
    } else {
        let d = doc.replace("arn:aws:iam:::user/ann", "arn:noglobe:iam:::user/ann");
        let p = r.send("PUT", "/bkt?policy", &[], d.as_bytes()).await;
        assert_eq!(p.status, StatusCode::NO_CONTENT, "{}", p.text());
        d
    };
    assert_eq!(r.get("/bkt?policy").await.text(), doc);
    assert_eq!(u.get("/bkt/priv/x").await.body, b"x");
    assert_eq!(u.get("/bkt/pub/x").await.code(), "AccessDenied");
    // Root is never locked out by a bucket policy.
    assert_eq!(r.get("/bkt/pub/x").await.body, b"x");
    // A service account can only narrow its owner, even root.
    let s = key(
        &e.state,
        "root",
        Some(&allow(r#""s3:GetObject""#, r#""arn:aws:s3:::bkt/*""#)),
    )
    .await;
    assert_eq!(s.get("/bkt/priv/x").await.body, b"x");
    assert_eq!(
        s.send("DELETE", "/bkt/priv/x", &[], b"").await.code(),
        "AccessDenied"
    );
    // Conditions on the listed prefix.
    let doc = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:ListBucket","Resource":"arn:aws:s3:::bkt","Condition":{"StringLike":{"s3:prefix":"home/*"}}}]}"#;
    let l = user(&e, "lee", doc).await;
    assert_eq!(l.get("/bkt?prefix=home%2Fa").await.status, StatusCode::OK);
    assert_eq!(l.get("/bkt?prefix=priv%2F").await.code(), "AccessDenied");
    assert_eq!(l.get("/bkt").await.code(), "AccessDenied");
}

#[tokio::test]
async fn unimplemented_features_are_refused_not_ignored() {
    let e = env().await;
    let c = root(&e).await;
    for h in [
        ("x-amz-server-side-encryption", "AES256"),
        ("x-amz-tagging", "a=b"),
        ("x-amz-acl", "public-read"),
        ("x-amz-object-lock-mode", "COMPLIANCE"),
        ("x-amz-storage-class", "GLACIER"),
    ] {
        assert_eq!(
            c.send("PUT", "/bkt/k", &[h], b"x").await.code(),
            "NotImplemented",
            "{h:?}"
        );
    }
    for t in [
        "/bkt?acl",
        "/bkt?lifecycle",
        "/bkt?versions",
        "/bkt/k?tagging",
        "/bkt/k?versionId=3",
    ] {
        assert_eq!(c.get(t).await.code(), "NotImplemented", "{t}");
    }
    assert_eq!(c.get("/bkt/k").await.code(), "NoSuchKey");
    assert_eq!(
        c.send("PUT", "/bkt", &[], b"").await.code(),
        "BucketAlreadyOwnedByYou"
    );
    assert_eq!(
        c.send("PUT", "/BAD_NAME", &[], b"").await.code(),
        "InvalidBucketName"
    );
    assert_eq!(
        c.send_as("PUT", "/bkt/u", &[], b"x".to_vec(), UNSIGNED)
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn deleted_data_is_reclaimed_after_the_recovery_window() {
    let e = env().await;
    let c = root(&e).await;
    c.put("/bkt/k", b"one").await;
    c.put("/bkt/k", b"two").await;
    assert_eq!(files(&e), 2);
    maintenance::run_once(&e.state).await.unwrap();
    assert_eq!(files(&e), 2, "kept for the recovery window");
    e.state.clock.advance_secs(DAY + 1);
    let r = maintenance::run_once(&e.state).await.unwrap();
    assert_eq!((r.deleted_chunks, files(&e)), (1, 1));
    assert_eq!(c.get("/bkt/k").await.body, b"two");
    assert_eq!(
        maintenance::run_once(&e.state).await.unwrap(),
        Default::default()
    );
}

#[tokio::test]
async fn abandoned_uploads_are_collected_after_a_crash() {
    let e = env().await;
    let c = root(&e).await;
    c.put("/bkt/keep", b"keep").await;
    // What a crash between chunk and commit leaves behind.
    let intent_id = noglobe_core::id::IntentId::generate();
    let (b, k) = (
        BucketName::new("bkt").unwrap(),
        ObjectKey::new("lost").unwrap(),
    );
    let begin = noglobe_meta::Command::BeginIntent {
        intent_id,
        bucket: b,
        key: k,
        expires_at: noglobe_core::time::Timestamp(i64::MAX),
    };
    e.state.meta.write(begin).await.unwrap().unwrap();
    let mut w = e.state.stores[0]
        .create(
            noglobe_core::id::ChunkId::generate(),
            noglobe_core::id::ObjectId::generate(),
            intent_id,
            100,
        )
        .unwrap();
    w.write(b"orphan").unwrap();
    w.finish().unwrap();
    assert_eq!(files(&e), 2);
    maintenance::run_once(&e.state).await.unwrap();
    assert_eq!(files(&e), 2, "an open intent protects its chunks");
    maintenance::recover(&e.state).await.unwrap();
    let r = maintenance::run_once(&e.state).await.unwrap();
    assert_eq!((r.orphans_deleted, files(&e)), (1, 1));
    assert_eq!(c.get("/bkt/keep").await.body, b"keep");
}

#[tokio::test]
async fn two_disks_survive_damage_to_one() {
    let (d1, d2, sec) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let cluster_id = ClusterId::generate();
    for d in [&d1, &d2] {
        noglobe_disk::format(
            d.path(),
            &FormatOptions {
                cluster_id,
                confirm_path: d.path().into(),
            },
        )
        .unwrap();
    }
    let toml = format!(
        "[s3]\nlisten = \"127.0.0.1:0\"\n region = \"us-east-1\"\n[admin]\nlisten = \"127.0.0.1:0\"\n[[disk]]\npath = {:?}\n[[disk]]\npath = {:?}\n[security]\nmaster_key_file = {:?}\n",
        d1.path(),
        d2.path(),
        sec.path().join("k"),
    );
    let config = Config::parse(&toml).unwrap();
    identity::bootstrap(
        &config,
        "root",
        identity::RootPassword::Given(ROOT_PW.into()),
    )
    .await
    .unwrap();
    let stores = startup::open_stores(&config).unwrap();
    let meta = identity::open_group(stores[0].disk()).await.unwrap();
    let ident = identity::load(&config, &meta).await.unwrap();
    let state = Arc::new(AppState::new(config, stores, meta, ident));
    let c = key(&state, "root", None).await;
    c.put("/bkt", b"").await;
    let body = data(3 * 1024 * 1024);
    c.put("/bkt/k", &body).await;
    let v = state
        .meta
        .read(|v| {
            v.object(
                &BucketName::new("bkt").unwrap(),
                &ObjectKey::new("k").unwrap(),
            )
        })
        .await
        .unwrap()
        .unwrap();
    let VersionBody::Data(d) = v.body else {
        panic!("data")
    };
    let id = d.manifest.parts[0].chunks[0].chunk_id;
    let paths: Vec<_> = state.stores.iter().map(|s| s.chunk_path(id)).collect();
    assert!(paths.iter().all(|p| p.is_file()), "one copy per disk");
    // Flip a byte in the middle of whichever copy is read first, then of the
    // other: either alone is survivable, both are reported as an error.
    let flip = |p: &std::path::Path| {
        let mut f = std::fs::read(p).unwrap();
        let i = f.len() / 2;
        f[i] ^= 1;
        std::fs::write(p, f).unwrap();
    };
    for p in &paths {
        flip(p);
        assert!(c.get("/bkt/k").await.body == body);
        flip(p);
    }
    std::fs::remove_file(&paths[0]).unwrap();
    assert!(c.get("/bkt/k").await.body == body);
    flip(&paths[1]);
    let r = c
        .send("GET", "/bkt/k", &[("range", "bytes=1570000-1570010")], b"")
        .await;
    assert_eq!(
        (r.status.as_u16(), r.code().as_str()),
        (500, "InternalError")
    );
    // Losing the last good copy never returns wrong bytes.
    assert!(c.get("/bkt/k").await.body.len() < body.len());
}
