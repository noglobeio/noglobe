//! The S3 API end to end over the router: real signatures, real disks.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::StatusCode;
use common::client::*;
use common::*;
use noglobe_core::id::ClusterId;
use noglobe_core::manifest::VersionBody;
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_disk::FormatOptions;
use noglobe_iam::model::KeyStatus;
use noglobe_meta::iam::IamCommand;
use noglobe_s3::uri::encode;
use noglobe_server::{AppState, Config, identity, maintenance, startup};
use sha2::{Digest, Sha256};

const DAY: i64 = 24 * 3600;
const UNSIGNED: &str = "UNSIGNED-PAYLOAD";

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
async fn uploads_wait_for_their_turn() {
    let e = env().await;
    let c = root(&e).await;
    let mut busy = Vec::new();
    for s in [&c.state.uploads, &c.state.small_uploads] {
        let all = u32::try_from(s.available_permits()).unwrap();
        busy.push(s.clone().acquire_many_owned(all).await.unwrap());
    }
    let small = tokio::spawn({
        let c = c.clone();
        async move { c.put("/bkt/small", b"x").await.status }
    });
    let large = tokio::spawn({
        let c = c.clone();
        async move { c.put("/bkt/large", &data(2_000_000)).await.status }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!small.is_finished() && !large.is_finished());
    // Reading does not need a turn.
    assert_eq!(c.get("/bkt/none").await.status, StatusCode::NOT_FOUND);
    drop(busy);
    assert_eq!(small.await.unwrap(), StatusCode::OK);
    assert_eq!(large.await.unwrap(), StatusCode::OK);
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
        ("x-amz-server-side-encryption", "aws:kms"),
        ("x-amz-acl", "public-read"),
        ("x-amz-storage-class", "GLACIER"),
    ] {
        assert_eq!(
            c.send("PUT", "/bkt/k", &[h], b"x").await.code(),
            "NotImplemented",
            "{h:?}"
        );
    }
    for t in ["/bkt?acl", "/bkt?website", "/bkt/k?torrent"] {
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
    // Too large to be stored inside the metadata.
    let (one, two) = (data(20_000), data(30_000));
    c.put("/bkt/k", &one).await;
    c.put("/bkt/k", &two).await;
    assert_eq!(files(&e), 2);
    maintenance::run_once(&e.state).await.unwrap();
    assert_eq!(files(&e), 2, "kept for the recovery window");
    e.state.clock.advance_secs(DAY + 1);
    let r = maintenance::run_once(&e.state).await.unwrap();
    assert_eq!((r.deleted_chunks, files(&e)), (1, 1));
    assert!(c.get("/bkt/k").await.body == two);
    assert_eq!(
        maintenance::run_once(&e.state).await.unwrap(),
        Default::default()
    );
}

#[tokio::test]
async fn deleted_data_can_be_kept_for_a_shorter_time() {
    let e = env_with(
        "[auth]\nip_threshold = 1000\n[storage]\nkeep_deleted_hours = 1\n",
        true,
    )
    .await;
    let c = root(&e).await;
    c.put("/bkt/small", &data(20_000)).await;
    c.put("/bkt/large", &data(2_000_000)).await;
    c.send("DELETE", "/bkt/small", &[], b"").await;
    c.send("DELETE", "/bkt/large", &[], b"").await;
    e.state.clock.advance_secs(3500);
    maintenance::run_once(&e.state).await.unwrap();
    assert_eq!(files(&e), 2, "kept for the configured hour");
    e.state.clock.advance_secs(200);
    let r = maintenance::run_once(&e.state).await.unwrap();
    assert_eq!((r.deleted_chunks, files(&e)), (2, 0));
}

#[tokio::test]
async fn small_objects_live_in_the_metadata() {
    let e = env().await;
    let c = root(&e).await;
    let limit = usize::try_from(noglobe_server::objects::INLINE_MAX).unwrap();
    for (i, len) in [0, 1, 4096, limit].into_iter().enumerate() {
        let body = data(len);
        let path = format!("/bkt/small-{i}");
        let put = c.put(&path, &body).await;
        let got = c.get(&path).await;
        assert!(got.body == body, "{len}");
        assert_eq!(got.h("etag"), put.h("etag"));
    }
    assert_eq!(files(&e), 0, "no chunk files");
    let r = c
        .send("GET", "/bkt/small-2", &[("range", "bytes=100-199")], b"")
        .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert!(r.body == data(4096)[100..200]);
    // Crossing the limit in both directions replaces the payload cleanly.
    let big = data(limit + 1);
    c.put("/bkt/small-1", &big).await;
    assert_eq!(files(&e), 1);
    assert!(c.get("/bkt/small-1").await.body == big);
    c.put("/bkt/small-1", b"tiny").await;
    assert_eq!(c.get("/bkt/small-1").await.body, b"tiny");
    let copy = [("x-amz-copy-source", "/bkt/small-3")];
    let r = c.send("PUT", "/bkt/copy", &copy, b"").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(c.get("/bkt/copy").await.body == data(limit));
    // A bucket is empty once its objects are gone: no payload stays behind.
    for k in ["small-0", "small-1", "small-2", "small-3", "copy"] {
        let r = c.send("DELETE", &format!("/bkt/{k}"), &[], b"").await;
        assert_eq!(r.status, StatusCode::NO_CONTENT);
    }
    let r = c.send("DELETE", "/bkt", &[], b"").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
}

#[tokio::test]
async fn abandoned_uploads_are_collected_after_a_crash() {
    let e = env().await;
    let c = root(&e).await;
    let keep = data(20_000);
    c.put("/bkt/keep", &keep).await;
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
    assert!(c.get("/bkt/keep").await.body == keep);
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
    // While it is still open here, a deleted file keeps its (good) data.
    state.stores[0].forget(id);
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

    // The same for an object inside a pack.
    let body = data(200_000);
    c.put("/bkt/small", &body).await;
    let id = state.stores[0]
        .list()
        .unwrap()
        .into_iter()
        .find(|x| *x != id);
    let places = [0, 1].map(|i| state.stores[i].locate(id.unwrap()).unwrap());
    let flip = |(path, at): &(std::path::PathBuf, u64)| {
        use std::os::unix::fs::FileExt;
        let f = std::fs::File::options()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut b = [0];
        f.read_exact_at(&mut b, at + 70_000).unwrap();
        f.write_all_at(&[b[0] ^ 1], at + 70_000).unwrap();
    };
    for p in &places {
        flip(p);
        assert!(c.get("/bkt/small").await.body == body);
        flip(p);
    }
    places.iter().for_each(flip);
    let r = c.get("/bkt/small").await;
    assert!(r.status != StatusCode::OK || r.body.len() < body.len());
}

#[tokio::test]
async fn a_full_disk_refuses_uploads_but_not_deletions() {
    // More than any disk has: every disk counts as full.
    let e = env_with(
        "[auth]\nip_threshold = 1000\n[storage]\nkeep_free_gib = 4000000000\n",
        true,
    )
    .await;
    let c = root(&e).await;
    let r = c.send("POST", "/bkt/up?uploads", &[], b"").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let part = format!("/bkt/up?partNumber=1&uploadId={}", r.tag("UploadId"));
    for (path, len) in [
        ("/bkt/tiny", 1),
        ("/bkt/small", 20_000),
        ("/bkt/large", 2_000_000),
        (&*part, 2_000_000),
    ] {
        let r = c.send("PUT", path, &[], &data(len)).await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{path}");
        assert_eq!(r.code(), "InsufficientStorage");
    }
    assert_eq!(files(&e), 0);
    for (method, path, status) in [
        ("GET", "/bkt", StatusCode::OK),
        ("DELETE", "/bkt/tiny", StatusCode::NO_CONTENT),
        (
            "DELETE",
            part.split_once("partNumber=1&").unwrap().1,
            StatusCode::NO_CONTENT,
        ),
    ] {
        let path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/bkt/up?{path}")
        };
        let r = c.send(method, &path, &[], b"").await;
        assert_eq!(r.status, status, "{method} {path}: {}", r.text());
    }
}

#[tokio::test]
async fn public_access_block_and_policy_status() {
    let e = env().await;
    let r = root(&e).await;
    r.put("/bkt/x", b"x").await;
    // No configuration yet.
    assert_eq!(
        r.get("/bkt?publicAccessBlock").await.code(),
        "NoSuchPublicAccessBlockConfiguration"
    );
    // A bucket nobody shared is not public.
    let s = r.get("/bkt?policyStatus").await;
    assert!(
        s.text().contains("<IsPublic>false</IsPublic>"),
        "{}",
        s.text()
    );
    // Put a configuration and read it back, with the unset flags as false.
    let cfg = concat!(
        "<PublicAccessBlockConfiguration>",
        "<BlockPublicPolicy>true</BlockPublicPolicy>",
        "<RestrictPublicBuckets>true</RestrictPublicBuckets>",
        "</PublicAccessBlockConfiguration>"
    );
    assert_eq!(
        r.send("PUT", "/bkt?publicAccessBlock", &[], cfg.as_bytes())
            .await
            .status,
        StatusCode::OK
    );
    let got = r.get("/bkt?publicAccessBlock").await.text();
    assert!(
        got.contains("<RestrictPublicBuckets>true</RestrictPublicBuckets>"),
        "{got}"
    );
    assert!(
        got.contains("<BlockPublicAcls>false</BlockPublicAcls>"),
        "{got}"
    );
    // Delete it.
    assert_eq!(
        r.send("DELETE", "/bkt?publicAccessBlock", &[], b"")
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.get("/bkt?publicAccessBlock").await.code(),
        "NoSuchPublicAccessBlockConfiguration"
    );
}

#[tokio::test]
async fn browser_post_upload() {
    let e = env().await;
    let r = root(&e).await; // Client with .id/.secret; /bkt exists
    let (region, date) = ("us-east-1", "20260101");
    let policy = r#"{"expiration":"2099-01-01T00:00:00Z","conditions":[{"bucket":"bkt"},["starts-with","$key","up/"],["content-length-range",1,1048576]]}"#;
    let policy_b64 = data_encoding::BASE64.encode(policy.as_bytes());
    let k = mac(format!("AWS4{}", r.secret).as_bytes(), date);
    let k = mac(&k, region);
    let k = mac(&k, "s3");
    let k = mac(&k, "aws4_request");
    let signature = hex(&mac(&k, &policy_b64));
    let credential = format!("{}/{date}/{region}/s3/aws4_request", r.id);

    let boundary = "ABC123boundary";
    let f = |name: &str, value: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
    };
    let mut body = String::new();
    body.push_str(&f("key", "up/${filename}"));
    body.push_str(&f("x-amz-credential", &credential));
    body.push_str(&f("policy", &policy_b64));
    body.push_str(&f("x-amz-signature", &signature));
    body.push_str(&f("Content-Type", "text/plain"));
    body.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"hello.txt\"\r\nContent-Type: text/plain\r\n\r\nhello POST\r\n--{boundary}--\r\n"
    ));
    let headers = vec![(
        "content-type".to_string(),
        format!("multipart/form-data; boundary={boundary}"),
    )];
    let resp = raw(&e.state, "POST", "/bkt", &headers, Body::from(body.clone())).await;
    assert_eq!(resp.status, StatusCode::NO_CONTENT, "{}", resp.text());
    assert_eq!(r.get("/bkt/up/hello.txt").await.body, b"hello POST");
    assert_eq!(
        r.get("/bkt/up/hello.txt").await.h("content-type"),
        "text/plain"
    );

    // A tampered signature is refused.
    let bad = body.replace(&signature, &"0".repeat(signature.len()));
    let resp = raw(&e.state, "POST", "/bkt", &headers, Body::from(bad)).await;
    assert_eq!(resp.status, StatusCode::FORBIDDEN, "{}", resp.text());
}

/// A signed form with one file, for a policy that allows 5 to 10 bytes.
async fn post_file(e: &Env, c: &Client, key: &str, file: &str) -> R {
    let (region, date) = ("us-east-1", "20260101");
    let policy = r#"{"expiration":"2099-01-01T00:00:00Z","conditions":[{"bucket":"bkt"},["starts-with","$key",""],["content-length-range",5,10]]}"#;
    let policy = data_encoding::BASE64.encode(policy.as_bytes());
    let mut k = mac(format!("AWS4{}", c.secret).as_bytes(), date);
    for part in [region, "s3", "aws4_request"] {
        k = mac(&k, part);
    }
    let credential = format!("{}/{date}/{region}/s3/aws4_request", c.id);
    let mut body = String::new();
    for (name, value) in [
        ("key", key),
        ("x-amz-credential", &credential),
        ("policy", &policy),
        ("x-amz-signature", &hex(&mac(&k, &policy))),
        ("file\"; filename=\"f", file),
    ] {
        body.push_str(&format!(
            "--XX\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str("--XX--\r\n");
    let headers = vec![(
        "content-type".to_string(),
        "multipart/form-data; boundary=XX".to_string(),
    )];
    raw(&e.state, "POST", "/bkt", &headers, Body::from(body)).await
}

#[tokio::test]
async fn browser_post_upload_says_if_a_file_is_too_small_or_too_large() {
    let e = env().await;
    let c = root(&e).await;
    // Streamed first, then buffered, as encryption needs it.
    for encrypted in [false, true] {
        if encrypted {
            let doc = "<ServerSideEncryptionConfiguration><Rule><ApplyServerSideEncryptionByDefault><SSEAlgorithm>AES256</SSEAlgorithm></ApplyServerSideEncryptionByDefault></Rule></ServerSideEncryptionConfiguration>";
            let r = c.send("PUT", "/bkt?encryption", &[], doc.as_bytes()).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        }
        for (file, code) in [
            ("", "EntityTooSmall"),
            ("1234", "EntityTooSmall"),
            ("12345678901", "EntityTooLarge"),
        ] {
            let r = post_file(&e, &c, "refused", file).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
            assert_eq!(r.code(), code, "{encrypted} {file:?}");
            assert!(!r.text().contains("part"), "{}", r.text());
            assert_eq!(c.get("/bkt/refused").await.code(), "NoSuchKey");
        }
        for file in ["12345", "1234567890"] {
            let r = post_file(&e, &c, "taken", file).await;
            assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
            assert_eq!(c.get("/bkt/taken").await.body, file.as_bytes());
        }
    }
}

#[tokio::test]
async fn object_attributes() {
    let e = env().await;
    let c = root(&e).await;
    c.put("/bkt/k", b"hello world").await; // 11 bytes
    // The header naming the attributes is required.
    assert_eq!(c.get("/bkt/k?attributes").await.code(), "InvalidRequest");
    let r = c
        .send(
            "GET",
            "/bkt/k?attributes",
            &[(
                "x-amz-object-attributes",
                "ETag,ObjectSize,StorageClass,ObjectParts",
            )],
            b"",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let t = r.text();
    assert!(t.contains("<ObjectSize>11</ObjectSize>"), "{t}");
    assert!(t.contains("<StorageClass>STANDARD</StorageClass>"), "{t}");
    assert!(t.contains("<TotalPartsCount>1</TotalPartsCount>"), "{t}");
    // The ETag is returned without the quotes the header form has.
    assert!(t.contains("<ETag>") && !t.contains("<ETag>&quot;"), "{t}");
    // Only the asked-for attributes appear.
    let only_size = c
        .send(
            "GET",
            "/bkt/k?attributes",
            &[("x-amz-object-attributes", "ObjectSize")],
            b"",
        )
        .await;
    assert!(only_size.text().contains("<ObjectSize>11</ObjectSize>"));
    assert!(
        !only_size.text().contains("StorageClass"),
        "{}",
        only_size.text()
    );
}

#[tokio::test]
async fn browser_post_upload_large_streams() {
    let e = env().await;
    let r = root(&e).await;
    let (region, date) = ("us-east-1", "20260101");
    let policy = r#"{"expiration":"2099-01-01T00:00:00Z","conditions":[{"bucket":"bkt"},["starts-with","$key","big/"],["content-length-range",1,20971520]]}"#;
    let policy_b64 = data_encoding::BASE64.encode(policy.as_bytes());
    let k = mac(format!("AWS4{}", r.secret).as_bytes(), date);
    let k = mac(&k, region);
    let k = mac(&k, "s3");
    let k = mac(&k, "aws4_request");
    let signature = hex(&mac(&k, &policy_b64));
    let credential = format!("{}/{date}/{region}/s3/aws4_request", r.id);
    let boundary = "BIGboundary";
    let f = |name: &str, value: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
    };
    // 9 MiB — larger than the 8 MiB streaming chunk, so it is written in pieces.
    let file: Vec<u8> = (0..9 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let mut body = Vec::new();
    body.extend_from_slice(f("key", "big/${filename}").as_bytes());
    body.extend_from_slice(f("x-amz-credential", &credential).as_bytes());
    body.extend_from_slice(f("policy", &policy_b64).as_bytes());
    body.extend_from_slice(f("x-amz-signature", &signature).as_bytes());
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(&file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let headers = vec![(
        "content-type".to_string(),
        format!("multipart/form-data; boundary={boundary}"),
    )];
    let resp = raw(&e.state, "POST", "/bkt", &headers, Body::from(body)).await;
    assert_eq!(resp.status, StatusCode::NO_CONTENT, "{}", resp.text());
    let got = r.get("/bkt/big/big.bin").await;
    assert_eq!(got.body.len(), file.len());
    assert_eq!(got.body, file);
}
