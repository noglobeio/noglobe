//! A key management service that keeps the master key: the transit engine of
//! HashiCorp Vault or OpenBao. The key file then has only what the service
//! has encrypted, and is worth nothing without it.
//!
//! The service is asked once, when a node starts. It may be away while the
//! nodes run.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use data_encoding::BASE64;
use reqwest::Url;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::config::KmsConfig;
use crate::keyfile::read_private;

/// A service that restarts together with the node gets some time.
const TRIES: u32 = 6;

pub struct Vault {
    http: reqwest::Client,
    base: Url,
    mount: String,
    key: String,
    token: Zeroizing<String>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vault({} {}/{})", self.base, self.mount, self.key)
    }
}

impl Vault {
    pub fn new(c: &KmsConfig) -> anyhow::Result<Self> {
        let mut http = reqwest::Client::builder()
            .user_agent("noglobe")
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10));
        if let Some(ca) = &c.ca_file {
            let pem = std::fs::read(ca).with_context(|| format!("reading {}", ca.display()))?;
            for cert in reqwest::Certificate::from_pem_bundle(&pem)? {
                http = http.add_root_certificate(cert);
            }
        }
        let token = read_private(&c.token_file, "token file")?;
        Ok(Self {
            http: crate::net::client(http)?,
            base: c.url.parse().context("security.kms.url")?,
            mount: c.mount.clone(),
            key: c.key.clone(),
            token: Zeroizing::new(token.trim().to_string()),
        })
    }

    async fn call(&self, what: &str, body: &Value, answer: &str) -> anyhow::Result<String> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("security.kms.url cannot have a path"))?
            .pop_if_empty()
            .push("v1")
            .extend(self.mount.split('/'))
            .push(what)
            .push(&self.key);
        let mut wait = Duration::from_millis(250);
        for t in 1.. {
            let r = self
                .http
                .post(url.clone())
                .header("x-vault-token", self.token.as_str())
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .await;
            let why = match r {
                Ok(r) if r.status().is_success() => {
                    let v: Value = serde_json::from_slice(&r.bytes().await?)?;
                    let v = v["data"][answer].as_str();
                    return Ok(v.context("unexpected answer")?.to_string());
                }
                Ok(r) if !r.status().is_server_error() => {
                    let status = r.status();
                    let v = r.bytes().await.unwrap_or_default();
                    let v: Value = serde_json::from_slice(&v).unwrap_or_default();
                    bail!(
                        "the key management service refuses to {what}: {status} {}",
                        v["errors"]
                    );
                }
                Ok(r) => r.status().to_string(),
                Err(e) => format!("{:#}", anyhow::Error::from(e)),
            };
            ensure!(
                t < TRIES,
                "the key management service does not answer: {why}"
            );
            tracing::warn!(error = %why, "the key management service does not answer; trying again");
            tokio::time::sleep(wait).await;
            wait *= 2;
        }
        unreachable!()
    }

    pub async fn wrap(&self, key: &[u8; 32]) -> anyhow::Result<String> {
        let body = json!({ "plaintext": BASE64.encode(key) });
        let v = self.call("encrypt", &body, "ciphertext").await?;
        let sound = !v.is_empty() && !v.contains(char::is_whitespace);
        ensure!(sound, "unexpected answer of the key management service");
        Ok(v)
    }

    pub async fn unwrap(&self, wrapped: &str) -> anyhow::Result<Zeroizing<[u8; 32]>> {
        let body = json!({ "ciphertext": wrapped });
        let v = Zeroizing::new(self.call("decrypt", &body, "plaintext").await?);
        let raw = Zeroizing::new(BASE64.decode(v.as_bytes())?);
        let key = <[u8; 32]>::try_from(raw.as_slice());
        Ok(Zeroizing::new(key.context("the key has not 32 bytes")?))
    }
}

/// The configured service, if any.
pub fn of(config: &crate::Config) -> anyhow::Result<Option<Vault>> {
    config.security.kms.as_ref().map(Vault::new).transpose()
}
