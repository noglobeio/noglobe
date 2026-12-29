//! A minimal S3 client: signs requests and sends them through a node's router.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use noglobe_iam::model::{ACCESS_KEY_PURPOSE, AccessKeyRecord, KeyStatus};
use noglobe_meta::iam::IamCommand;
use noglobe_s3::uri::{Query, encode};
use noglobe_server::{AppState, s3};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

pub fn hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(b)
}

pub fn mac(k: &[u8], d: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(k).unwrap();
    m.update(d.as_bytes());
    m.finalize().into_bytes().to_vec()
}

#[derive(Clone)]
pub struct Client {
    pub state: Arc<AppState>,
    pub id: String,
    pub secret: String,
    /// Host name that requests are sent to.
    pub host: String,
}

#[derive(Debug)]
pub struct R {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl R {
    pub fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
    pub fn code(&self) -> String {
        self.tag("Code")
    }
    pub fn tag(&self, name: &str) -> String {
        let t = self.text();
        t.split_once(&format!("<{name}>"))
            .and_then(|(_, r)| r.split_once(&format!("</{name}>")))
            .map(|(v, _)| v.replace("&quot;", "\""))
            .unwrap_or_default()
    }
    pub fn h(&self, n: &str) -> &str {
        self.headers.get(n).map_or("", |v| v.to_str().unwrap())
    }
}

impl Client {
    /// `target` is path and query, already encoded.
    pub async fn send(&self, method: &str, target: &str, extra: &[(&str, &str)], body: &[u8]) -> R {
        let hash = hex(&Sha256::digest(body));
        self.send_as(method, target, extra, body.to_vec(), &hash)
            .await
    }

    pub async fn send_as(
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
            ("host".into(), self.host.clone()),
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

    /// An address that does one thing for whoever has it.
    pub fn presign(&self, m: &str, path: &str, seconds: i64, extra: &str) -> String {
        let secs = self.state.clock.now().0 / 1_000_000_000;
        let (y, mo, d, h, mi, s) = noglobe_s3::sigv4::civil(secs);
        let day = format!("{y:04}{mo:02}{d:02}");
        let date = format!("{day}T{h:02}{mi:02}{s:02}Z");
        let scope = format!("{day}/us-east-1/s3/aws4_request");
        let query = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={date}&X-Amz-Expires={seconds}&X-Amz-SignedHeaders=host{extra}",
            encode(format!("{}/{scope}", self.id).as_bytes(), false)
        );
        let canonical = format!(
            "{m}\n{path}\n{query}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
            self.host
        );
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let mut k = mac(format!("AWS4{}", self.secret).as_bytes(), &day);
        for part in ["us-east-1", "s3", "aws4_request"] {
            k = mac(&k, part);
        }
        format!("{path}?{query}&X-Amz-Signature={}", hex(&mac(&k, &to_sign)))
    }

    pub async fn put(&self, path: &str, body: &[u8]) -> R {
        let r = self.send("PUT", path, &[], body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        r
    }
    pub async fn get(&self, path: &str) -> R {
        self.send("GET", path, &[], b"").await
    }
}

pub async fn raw(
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
    let mut req = b.body(body).unwrap();
    // Keys of the client are only taken over a private connection.
    let has = |n: &str| headers.iter().any(|(k, _)| k.contains(n));
    let ip = match has("x-test-network") {
        true => "192.0.2.1:5555",
        false => "127.0.0.1:5555",
    };
    if has("encryption-customer") {
        let ip: std::net::SocketAddr = ip.parse().unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(ip));
    }
    let r = s3::router(state.clone()).oneshot(req).await.unwrap();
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

pub async fn key(state: &Arc<AppState>, owner: &str, session: Option<&str>) -> Client {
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
        host: super::HOST.into(),
    }
}
