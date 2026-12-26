//! Encryption at rest through the S3 API.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::http::StatusCode;
use common::client::*;
use common::*;
use noglobe_core::manifest::SEALED_KEY;

const SSE: (&str, &str) = ("x-amz-server-side-encryption", "AES256");
/// Easy to find on a disk.
const LINE: &[u8] = b"TOP-SECRET-LINE-THAT-MUST-NOT-BE-READABLE\n";

fn secret(len: usize) -> Vec<u8> {
    LINE.iter().copied().cycle().take(len).collect()
}

async fn root(e: &Env) -> Client {
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    c
}

/// Does any file of the server contain the secret line?
fn readable(e: &Env) -> bool {
    fn search(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir).unwrap().any(|f| {
            let f = f.unwrap();
            if f.file_type().unwrap().is_dir() {
                return search(&f.path());
            }
            let data = std::fs::read(f.path()).unwrap();
            data.windows(LINE.len()).any(|w| w == LINE)
        })
    }
    search(e._dirs.0.path())
}

fn assert_hidden(r: &R) {
    assert!(r.headers.get(SEALED_KEY).is_none());
    assert!(!String::from_utf8_lossy(&r.body).contains("sealed"));
}

#[tokio::test]
async fn nothing_readable_reaches_the_disk() {
    let e = env().await;
    let c = root(&e).await;
    // Around the borders between metadata, packs and files of their own.
    let sizes = [
        0, 1, 100, 16_368, 16_369, 16_384, 65_536, 65_537, 1_048_320, 1_048_321, 1_048_576,
        3_000_000,
    ];
    for n in sizes {
        let (path, body) = (format!("/bkt/k{n}"), secret(n));
        let r = c.send("PUT", &path, &[SSE], &body).await;
        assert_eq!(
            (r.status, r.h(SSE.0)),
            (StatusCode::OK, "AES256"),
            "{}",
            r.text()
        );
        assert_hidden(&r);
        let r = c.get(&path).await;
        assert_eq!((r.status, r.h(SSE.0)), (StatusCode::OK, "AES256"));
        assert_eq!(r.h("content-length"), n.to_string());
        assert!(r.body == body, "{n}");
        assert_hidden(&r);
        if n > 100 {
            for (a, b) in [(0, 0), (n / 2, n - 1), (n - 1, n - 1), (n / 3, n / 2)] {
                let range = format!("bytes={a}-{b}");
                let r = c.send("GET", &path, &[("range", &range)], b"").await;
                assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
                assert!(r.body == body[a..=b], "{n} {range}");
            }
        }
    }
    let list = c.get("/bkt?list-type=2").await;
    for n in sizes {
        assert!(list.text().contains(&format!("<Size>{n}</Size>")), "{n}");
    }
    assert_hidden(&list);
    assert!(!readable(&e));
    // The search does find what is not encrypted.
    c.put("/bkt/plain", &secret(100)).await;
    assert!(readable(&e));
}

#[tokio::test]
async fn parts_and_copies_are_encrypted() {
    let e = env().await;
    let c = root(&e).await;
    let r = c.send("POST", "/bkt/big?uploads", &[SSE], b"").await;
    assert_eq!(r.h(SSE.0), "AES256");
    let id = r.tag("UploadId");
    let parts = [secret(6_000_001), secret(5_242_880), secret(77)];
    let mut doc = String::from("<CompleteMultipartUpload>");
    for (i, p) in parts.iter().enumerate() {
        let n = i + 1;
        let path = format!("/bkt/big?uploadId={id}&partNumber={n}");
        // Uploaded twice: the second one counts.
        c.put(&path, &secret(5_300_000)).await;
        let etag = c.put(&path, p).await.h("etag").to_string();
        doc += &format!("<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>");
    }
    doc += "</CompleteMultipartUpload>";
    let list = c.get(&format!("/bkt/big?uploadId={id}")).await.text();
    for p in &parts {
        assert!(list.contains(&format!("<Size>{}</Size>", p.len())));
    }
    let path = format!("/bkt/big?uploadId={id}");
    let r = c.send("POST", &path, &[], doc.as_bytes()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let all = parts.concat();
    let r = c.get("/bkt/big").await;
    assert_eq!(r.h("content-length"), all.len().to_string());
    assert!(r.body == all);
    // Across the border of two parts.
    let range = [("range", "bytes=5999990-11242890")];
    let r = c.send("GET", "/bkt/big", &range, b"").await;
    assert!(r.body == all[5_999_990..=11_242_890]);

    // A copy stays encrypted, under a key of its own.
    let from = [("x-amz-copy-source", "/bkt/big")];
    let r = c.send("PUT", "/bkt/copy", &from, b"").await;
    assert_eq!(
        (r.status, r.h(SSE.0)),
        (StatusCode::OK, "AES256"),
        "{}",
        r.text()
    );
    c.send("DELETE", "/bkt/big", &[], b"").await;
    assert!(c.get("/bkt/copy").await.body == all);
    assert!(!readable(&e));
}

#[tokio::test]
async fn buckets_and_servers_can_require_it() {
    let e = env().await;
    let c = root(&e).await;
    let none = "ServerSideEncryptionConfigurationNotFoundError";
    assert_eq!(c.get("/bkt?encryption").await.code(), none);
    c.put("/bkt/old", b"plain").await;
    let doc = "<ServerSideEncryptionConfiguration><Rule><ApplyServerSideEncryptionByDefault>\
        <SSEAlgorithm>AES256</SSEAlgorithm></ApplyServerSideEncryptionByDefault></Rule></ServerSideEncryptionConfiguration>";
    c.put("/bkt?encryption", doc.as_bytes()).await;
    assert_eq!(c.get("/bkt?encryption").await.tag("SSEAlgorithm"), "AES256");
    c.put("/bkt/small", &secret(500)).await;
    c.put("/bkt/large", &secret(500_000)).await;
    assert!(!readable(&e));
    assert_eq!(c.get("/bkt/small").await.h(SSE.0), "AES256");
    assert_eq!(c.get("/bkt/old").await.h(SSE.0), "", "as it was written");
    let r = c.send("POST", "/bkt/up?uploads", &[], b"").await;
    assert_eq!(r.h(SSE.0), "AES256");
    let r = c.send("DELETE", "/bkt?encryption", &[], b"").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(c.put("/bkt/new", b"x").await.h(SSE.0), "");
    assert_eq!(c.get("/bkt/large").await.body, secret(500_000));

    // Keys that this server does not have are refused, not ignored.
    for h in [
        (SSE.0, "aws:kms"),
        ("x-amz-server-side-encryption-aws-kms-key-id", "k"),
    ] {
        let r = c.send("PUT", "/bkt/k", &[h], b"x").await;
        assert_eq!(r.code(), "NotImplemented", "{h:?}");
    }

    let e = env_with(
        "[auth]\nip_threshold = 1000\n[storage]\nencrypt = true\n",
        true,
    )
    .await;
    let c = root(&e).await;
    assert_eq!(c.get("/bkt?encryption").await.tag("SSEAlgorithm"), "AES256");
    assert_eq!(c.put("/bkt/k", &secret(50_000)).await.h(SSE.0), "AES256");
    assert!(!readable(&e));
}

struct Own {
    key: String,
    md5: String,
}

impl Own {
    fn new(byte: u8) -> Self {
        let mut m = noglobe_s3::checksum::Hasher::md5();
        m.update(&[byte; 32]);
        Self {
            key: data_encoding::BASE64.encode(&[byte; 32]),
            md5: noglobe_s3::checksum::to_base64(&m.finish()),
        }
    }
    fn headers(&self) -> [(&str, &str); 3] {
        [
            ("x-amz-server-side-encryption-customer-algorithm", "AES256"),
            ("x-amz-server-side-encryption-customer-key", &self.key),
            ("x-amz-server-side-encryption-customer-key-md5", &self.md5),
        ]
    }
    fn source(&self) -> [(&str, &str); 3] {
        let p = "x-amz-copy-source-server-side-encryption-customer-";
        let name = |n: &str| &*Box::leak(format!("{p}{n}").into_boxed_str());
        [
            (name("algorithm"), "AES256"),
            (name("key"), &self.key),
            (name("key-md5"), &self.md5),
        ]
    }
}

#[tokio::test]
async fn keys_of_the_client() {
    let e = env().await;
    let c = root(&e).await;
    let (own, other) = (Own::new(7), Own::new(8));
    let h = own.headers();
    for n in [0, 100, 50_000, 3_000_000] {
        let (path, body) = (format!("/bkt/k{n}"), secret(n));
        let r = c.send("PUT", &path, &h, &body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!((r.h(h[0].0), r.h(h[2].0)), ("AES256", &*own.md5));
        assert_eq!(r.h(SSE.0), "", "not a key of the server");
        let etag = r.h("etag").to_string();
        let mut sum = noglobe_s3::checksum::Hasher::md5();
        sum.update(&body);
        let plain = hex(&sum.finish().digest);
        assert_ne!(
            etag.trim_matches('"'),
            plain,
            "says nothing about the content"
        );

        for m in ["GET", "HEAD"] {
            let r = c.send(m, &path, &[], b"").await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST);
            let r = c.send(m, &path, &other.headers(), b"").await;
            assert_eq!(r.status, StatusCode::FORBIDDEN);
            let r = c.send(m, &path, &h, b"").await;
            assert_eq!((r.status, r.h("etag")), (StatusCode::OK, &*etag));
            assert_eq!(r.h("content-length"), n.to_string());
            assert_hidden(&r);
            assert!(r.headers.iter().all(|(_, v)| v != own.key.as_str()));
        }
        assert!(c.send("GET", &path, &h, b"").await.body == body);
    }
    assert!(!readable(&e));
    let mut ranged = h.to_vec();
    ranged.push(("range", "bytes=70000-70099"));
    let r = c.send("GET", "/bkt/k3000000", &ranged, b"").await;
    assert_eq!(r.body, &secret(3_000_000)[70_000..70_100]);

    // An object of the server does not take one.
    c.send("PUT", "/bkt/server", &[SSE], b"x").await;
    let r = c.send("GET", "/bkt/server", &h, b"").await;
    assert_eq!(r.code(), "InvalidRequest");

    // Mistakes are refused, not ignored.
    let short = data_encoding::BASE64.encode(&[7; 16]);
    for bad in [
        vec![h[0], h[1]],
        vec![h[1], h[2]],
        vec![
            ("x-amz-server-side-encryption-customer-algorithm", "aws:kms"),
            h[1],
            h[2],
        ],
        vec![h[0], (h[1].0, &*short), h[2]],
        vec![h[0], h[1], (h[2].0, &*other.md5)],
        vec![SSE, h[0], h[1], h[2]],
    ] {
        let r = c.send("PUT", "/bkt/bad", &bad, b"x").await;
        assert_eq!(r.code(), "InvalidArgument", "{bad:?}");
    }
    let mut open = h.to_vec();
    open.push(("x-test-network", "1"));
    let r = c.send("PUT", "/bkt/bad", &open, b"x").await;
    assert!(r.text().contains("only be sent over HTTPS"), "{}", r.text());
    assert_eq!(c.get("/bkt/bad").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn copies_and_parts_with_keys_of_the_client() {
    let e = env().await;
    let c = root(&e).await;
    let (own, other) = (Own::new(7), Own::new(8));
    let body = secret(200_000);
    c.send("PUT", "/bkt/a", &own.headers(), &body).await;
    let from = ("x-amz-copy-source", "/bkt/a");
    let r = c.send("PUT", "/bkt/b", &[from], b"").await;
    assert_eq!(r.code(), "InvalidRequest", "the key is needed");
    // To another key, and to one of the server.
    let mut h = vec![from];
    h.extend(own.source());
    assert_eq!(c.send("PUT", "/bkt/b", &h, b"").await.h(SSE.0), "AES256");
    assert!(c.get("/bkt/b").await.body == body);
    h.extend(other.headers());
    let r = c.send("PUT", "/bkt/c", &h, b"").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(c.send("GET", "/bkt/c", &other.headers(), b"").await.body == body);
    let r = c.send("GET", "/bkt/c", &own.headers(), b"").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let up = c.send("POST", "/bkt/m?uploads", &own.headers(), b"").await;
    assert_eq!(up.h(own.headers()[2].0), own.md5);
    let part = |n: u32| format!("/bkt/m?partNumber={n}&uploadId={}", up.tag("UploadId"));
    let big = secret(5 << 20);
    let r = c.send("PUT", &part(1), &[], &big).await;
    assert_eq!(r.code(), "InvalidRequest");
    let r = c.send("PUT", &part(1), &other.headers(), &big).await;
    assert_eq!(r.code(), "AccessDenied");
    let mut doc = String::from("<CompleteMultipartUpload>");
    let mut copy = own.headers().to_vec();
    copy.push(from);
    copy.extend(own.source());
    let one = c
        .send("PUT", &part(1), &own.headers(), &big)
        .await
        .h("etag")
        .to_string();
    let two = c.send("PUT", &part(2), &copy, b"").await.tag("ETag");
    for (n, t) in [(1, one), (2, two)] {
        doc += &format!("<Part><PartNumber>{n}</PartNumber><ETag>{t}</ETag></Part>");
    }
    doc += "</CompleteMultipartUpload>";
    let path = format!("/bkt/m?uploadId={}", up.tag("UploadId"));
    let r = c.send("POST", &path, &[], doc.as_bytes()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = c.send("GET", "/bkt/m", &own.headers(), b"").await;
    assert!(r.body == [big, body].concat());
    assert!(!readable(&e));
}
