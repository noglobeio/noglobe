//! OpenID Connect relying party (ADR-015): discovery, code exchange and
//! ID-token verification. HTTP handlers live in [`crate::sso`].
//!
//! * Authorization Code flow with PKCE (S256), `state` and `nonce`.
//! * Outbound requests: HTTPS only (plain HTTP just for a loopback issuer),
//!   no redirects, short timeouts, bounded bodies, bounded concurrency.
//! * ID tokens: asymmetric algorithms only, RSA keys of at least 2048 bits,
//!   and every claim check required by OIDC Core §3.1.3.7.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use jsonwebtoken::jwk::{AlgorithmParameters, Jwk, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Semaphore;

const TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BODY: usize = 1024 * 1024;
const MAX_CONCURRENT: usize = 16;
/// How long discovery documents and keys are reused.
const CACHE_SECS: i64 = 3600;
/// An unknown key id refetches the keys at most this often.
const REFETCH_SECS: i64 = 30;
/// Tolerated clock difference to the provider.
const LEEWAY_SECS: i64 = 60;
const MIN_RSA_BITS: usize = 2048;

/// Accepted ID-token signatures. HMAC and `none` are never accepted.
pub const ALGORITHMS: &[(&str, Algorithm)] = &[
    ("EdDSA", Algorithm::EdDSA),
    ("ES384", Algorithm::ES384),
    ("ES256", Algorithm::ES256),
    ("PS512", Algorithm::PS512),
    ("PS384", Algorithm::PS384),
    ("PS256", Algorithm::PS256),
    ("RS512", Algorithm::RS512),
    ("RS384", Algorithm::RS384),
    ("RS256", Algorithm::RS256),
];

#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    /// Network failure, timeout or a non-success answer.
    #[error("provider unavailable: {0}")]
    Unavailable(String),
    /// The provider answered with something unusable.
    #[error("provider misconfigured: {0}")]
    Provider(String),
    /// The ID token (or userinfo answer) failed a check.
    #[error("token rejected: {0}")]
    Token(String),
}

type Result<T> = std::result::Result<T, OidcError>;

fn provider(m: impl Into<String>) -> OidcError {
    OidcError::Provider(m.into())
}
fn token(m: impl Into<String>) -> OidcError {
    OidcError::Token(m.into())
}

// ---------------------------------------------------------------- URLs

fn is_loopback(u: &Url) -> bool {
    u.host_str().is_some_and(|h| {
        h == "localhost"
            || h.trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

/// HTTPS, or plain HTTP to this machine. No credentials or fragment.
pub fn check_url(s: &str) -> std::result::Result<Url, String> {
    let u = Url::parse(s).map_err(|e| format!("{s:?} is not a valid URL: {e}"))?;
    match u.scheme() {
        "https" => {}
        "http" if is_loopback(&u) => {}
        _ => return Err(format!("{s:?} must use https")),
    }
    if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
        return Err(format!("{s:?} must not contain credentials or a fragment"));
    }
    Ok(u)
}

pub fn check_issuer(s: &str) -> std::result::Result<Url, String> {
    let u = check_url(s)?;
    if s.len() > 512 || u.query().is_some() {
        return Err("the issuer must be a URL without a query (512 characters max)".into());
    }
    Ok(u)
}

/// An origin such as `https://storage.example.com` (no path, no query).
pub fn check_origin(s: &str) -> std::result::Result<String, String> {
    let u = check_url(s)?;
    if u.path() != "/" || u.query().is_some() {
        return Err(format!("{s:?} must be an origin without a path"));
    }
    Ok(u.origin().ascii_serialization())
}

// ---------------------------------------------------------------- provider metadata

#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub id_token_signing_alg_values_supported: Vec<String>,
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
    pub code_challenge_methods_supported: Option<Vec<String>>,
    pub scopes_supported: Option<Vec<String>>,
    #[serde(default)]
    pub authorization_response_iss_parameter_supported: bool,
}

#[derive(Debug, Clone)]
pub struct Metadata {
    pub discovery: Discovery,
    keys: Vec<Jwk>,
    fetched_at: i64,
}

impl Metadata {
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }
}

#[derive(Debug, Deserialize)]
pub struct TokenResponse {
    pub id_token: String,
    #[serde(default)]
    pub access_token: String,
}

/// What a code exchange needs.
#[derive(Debug)]
pub struct Exchange<'a> {
    pub client_id: &'a str,
    pub client_secret: Option<&'a str>,
    pub code: &'a str,
    pub redirect_uri: &'a str,
    pub verifier: &'a str,
}

#[derive(Debug)]
pub struct Oidc {
    https: OnceLock<Client>,
    loopback: OnceLock<Client>,
    cache: Mutex<HashMap<String, Arc<Metadata>>>,
    slots: Semaphore,
}

impl Default for Oidc {
    fn default() -> Self {
        Self {
            https: OnceLock::new(),
            loopback: OnceLock::new(),
            cache: Mutex::default(),
            slots: Semaphore::new(MAX_CONCURRENT),
        }
    }
}

impl Oidc {
    fn client(&self, url: &Url) -> Result<&Client> {
        let plain = url.scheme() == "http";
        let cell = if plain { &self.loopback } else { &self.https };
        if let Some(c) = cell.get() {
            return Ok(c);
        }
        let mut b = Client::builder()
            .user_agent("noglobe")
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT);
        b = if plain {
            b.no_proxy()
        } else {
            b.https_only(true)
        };
        let c = crate::net::client(b)
            .map_err(|e| OidcError::Unavailable(format!("HTTP client: {e:#}")))?;
        Ok(cell.get_or_init(|| c))
    }

    /// Send a request and read a JSON answer of at most [`MAX_BODY`] bytes.
    async fn json(&self, req: reqwest::RequestBuilder) -> Result<Value> {
        let net = |e: reqwest::Error| OidcError::Unavailable(describe(&e));
        let _slot = tokio::time::timeout(TIMEOUT, self.slots.acquire())
            .await
            .map_err(|_| OidcError::Unavailable("too many requests in progress".into()))?
            .map_err(|e| OidcError::Unavailable(e.to_string()))?;
        let mut r = req
            .header("accept", "application/json")
            .send()
            .await
            .map_err(net)?;
        let status = r.status();
        let mut body = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(net)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(provider("answer larger than 1 MiB"));
            }
            body.extend_from_slice(&chunk);
        }
        let json = serde_json::from_slice::<Value>(&body);
        if !status.is_success() {
            // OAuth error codes are safe to log; free text is not used.
            let code = json
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(clean))
                .unwrap_or_default();
            return Err(OidcError::Unavailable(format!("HTTP {status} {code}")));
        }
        json.map_err(|_| provider("answer is not JSON"))
    }

    async fn get(&self, url: &str, bearer: Option<&str>) -> Result<Value> {
        let u = check_url(url).map_err(provider)?;
        let mut req = self.client(&u)?.get(u);
        if let Some(t) = bearer {
            req = req.bearer_auth(t);
        }
        self.json(req).await
    }

    async fn keys(&self, uri: &str) -> Result<Vec<Jwk>> {
        let v = self.get(uri, None).await?;
        let keys = v
            .get("keys")
            .and_then(Value::as_array)
            .ok_or_else(|| provider("jwks_uri did not return a key set"))?;
        // Keys of unknown kinds are normal in a key set; skip them.
        Ok(keys
            .iter()
            .filter_map(|k| serde_json::from_value::<Jwk>(k.clone()).ok())
            .filter(|k| usable(k).is_ok())
            .collect())
    }

    /// Fetch and check the provider's discovery document and keys.
    pub async fn fetch(&self, issuer: &str, now: i64) -> Result<Metadata> {
        let base = check_issuer(issuer).map_err(provider)?;
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let d: Discovery = serde_json::from_value(self.get(&url, None).await?)
            .map_err(|e| provider(format!("discovery document: {e}")))?;
        if d.issuer != issuer {
            return Err(provider(format!(
                "the provider calls itself {:?}; use exactly that as the issuer",
                clean(&d.issuer)
            )));
        }
        for u in [
            Some(&d.authorization_endpoint),
            Some(&d.token_endpoint),
            Some(&d.jwks_uri),
            d.userinfo_endpoint.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let u = check_url(u).map_err(provider)?;
            if base.scheme() == "https" && u.scheme() != "https" {
                return Err(provider("an https issuer must use https endpoints"));
            }
        }
        if d.code_challenge_methods_supported
            .as_ref()
            .is_some_and(|m| !m.iter().any(|m| m == "S256"))
        {
            return Err(provider("the provider does not support PKCE with S256"));
        }
        let keys = self.keys(&d.jwks_uri).await?;
        if keys.is_empty() {
            return Err(provider("the provider publishes no usable signing key"));
        }
        Ok(Metadata {
            discovery: d,
            keys,
            fetched_at: now,
        })
    }

    pub async fn metadata(&self, issuer: &str, now: i64) -> Result<Arc<Metadata>> {
        if let Some(m) = self.cached(issuer)
            && now - m.fetched_at < CACHE_SECS
        {
            return Ok(m);
        }
        let m = Arc::new(self.fetch(issuer, now).await?);
        self.store(issuer, m.clone());
        Ok(m)
    }

    fn cached(&self, issuer: &str) -> Option<Arc<Metadata>> {
        self.cache.lock().ok()?.get(issuer).cloned()
    }

    fn store(&self, issuer: &str, m: Arc<Metadata>) {
        if let Ok(mut c) = self.cache.lock() {
            if c.len() >= 64 {
                c.clear();
            }
            c.insert(issuer.to_string(), m);
        }
    }

    /// Exchange the authorization code for tokens.
    pub async fn exchange(&self, m: &Metadata, x: &Exchange<'_>) -> Result<TokenResponse> {
        let u = check_url(&m.discovery.token_endpoint).map_err(provider)?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", x.code),
            ("redirect_uri", x.redirect_uri),
            ("code_verifier", x.verifier),
        ];
        let mut req = self.client(&u)?.post(u);
        match x.client_secret {
            // client_secret_basic is the default (OIDC Discovery §3).
            Some(s)
                if m.discovery
                    .token_endpoint_auth_methods_supported
                    .as_ref()
                    .is_none_or(|v| v.iter().any(|v| v == "client_secret_basic")) =>
            {
                req = req.basic_auth(encode(x.client_id), Some(encode(s)));
            }
            Some(s) => form.extend([("client_id", x.client_id), ("client_secret", s)]),
            None => form.push(("client_id", x.client_id)),
        }
        let body = form
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let v = self
            .json(
                req.header("content-type", "application/x-www-form-urlencoded")
                    .body(body),
            )
            .await?;
        serde_json::from_value(v).map_err(|_| provider("the token answer has no id_token"))
    }

    /// Verify an ID token and return its claims.
    pub async fn verify(
        &self,
        issuer: &str,
        id_token: &str,
        client_id: &str,
        nonce: &str,
        now: i64,
    ) -> Result<Value> {
        let header =
            jsonwebtoken::decode_header(id_token).map_err(|_| token("malformed header"))?;
        let mut m = self.metadata(issuer, now).await?;
        // Key rotation: an unknown key id refetches the key set once.
        if candidates(&m.keys, &header).is_empty() && now - m.fetched_at >= REFETCH_SECS {
            let keys = self.keys(&m.discovery.jwks_uri).await?;
            m = Arc::new(Metadata {
                discovery: m.discovery.clone(),
                keys,
                fetched_at: now,
            });
            self.store(issuer, m.clone());
        }
        let claims = verify_signature(&m.keys, &header, id_token)?;
        check_claims(&claims, issuer, client_id, nonce, now)?;
        Ok(claims)
    }

    /// Claims from the userinfo endpoint; `sub` must match the ID token.
    pub async fn userinfo(&self, m: &Metadata, access_token: &str, sub: &str) -> Result<Value> {
        let Some(url) = m
            .discovery
            .userinfo_endpoint
            .as_deref()
            .filter(|_| !access_token.is_empty())
        else {
            return Ok(Value::Null);
        };
        let v = self.get(url, Some(access_token)).await?;
        if v.get("sub").and_then(Value::as_str) != Some(sub) {
            return Err(token("userinfo is for a different subject"));
        }
        Ok(v)
    }
}

/// Category of a network error, without URLs or peer-supplied text.
fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect (network, DNS or TLS certificate)"
    } else {
        "request failed"
    }
    .into()
}

/// Peer-supplied text made safe for logs and messages.
fn clean(s: &str) -> String {
    s.chars().filter(char::is_ascii_graphic).take(200).collect()
}

/// Percent-encode for a query or form value.
pub fn encode(s: &str) -> String {
    use std::fmt::Write;
    s.bytes().fold(String::new(), |mut o, b| {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(char::from(b));
        } else {
            let _ = write!(o, "%{b:02X}");
        }
        o
    })
}

// ---------------------------------------------------------------- tokens

/// Is this a public signature key we are willing to use?
fn usable(k: &Jwk) -> std::result::Result<(), &'static str> {
    if k.common
        .public_key_use
        .as_ref()
        .is_some_and(|u| *u != PublicKeyUse::Signature)
    {
        return Err("not a signature key");
    }
    match &k.algorithm {
        AlgorithmParameters::RSA(p) => {
            let n = data_encoding::BASE64URL_NOPAD
                .decode(p.n.trim_end_matches('=').as_bytes())
                .map_err(|_| "malformed RSA modulus")?;
            let lead = n.iter().take_while(|b| **b == 0).count();
            let bits = (n.len() - lead) * 8 - n.get(lead).map_or(0, |b| b.leading_zeros() as usize);
            if bits < MIN_RSA_BITS {
                return Err("RSA key shorter than 2048 bits");
            }
            Ok(())
        }
        AlgorithmParameters::EllipticCurve(_) | AlgorithmParameters::OctetKeyPair(_) => Ok(()),
        _ => Err("not a public key"),
    }
}

/// Keys that may have signed a token with this header.
fn candidates<'a>(keys: &'a [Jwk], h: &jsonwebtoken::Header) -> Vec<&'a Jwk> {
    keys.iter()
        .filter(|k| usable(k).is_ok())
        .filter(|k| match (&h.kid, &k.common.key_id) {
            (Some(a), Some(b)) => a == b,
            (Some(_), None) => false,
            // A token without a key id is accepted only if one key fits.
            (None, _) => true,
        })
        .filter(|k| match (h.alg, &k.algorithm) {
            (Algorithm::EdDSA, AlgorithmParameters::OctetKeyPair(_))
            | (Algorithm::ES256 | Algorithm::ES384, AlgorithmParameters::EllipticCurve(_))
            | (
                Algorithm::RS256
                | Algorithm::RS384
                | Algorithm::RS512
                | Algorithm::PS256
                | Algorithm::PS384
                | Algorithm::PS512,
                AlgorithmParameters::RSA(_),
            ) => k
                .common
                .key_algorithm
                .is_none_or(|a| a.to_string() == format!("{:?}", h.alg)),
            _ => false,
        })
        .collect()
}

fn verify_signature(keys: &[Jwk], h: &jsonwebtoken::Header, id_token: &str) -> Result<Value> {
    if !ALGORITHMS.iter().any(|(_, a)| *a == h.alg) {
        return Err(token("signature algorithm not allowed"));
    }
    let [key] = candidates(keys, h)[..] else {
        return Err(token("no single matching key"));
    };
    let key = DecodingKey::from_jwk(key).map_err(|_| token("unusable key"))?;
    // Claims are checked in `check_claims`, against the server's clock.
    let mut v = Validation::new(h.alg);
    v.required_spec_claims.clear();
    v.validate_exp = false;
    v.validate_nbf = false;
    v.validate_aud = false;
    jsonwebtoken::decode::<Value>(id_token, &key, &v)
        .map(|d| d.claims)
        .map_err(|_| token("invalid signature"))
}

fn check_claims(c: &Value, issuer: &str, client_id: &str, nonce: &str, now: i64) -> Result<()> {
    let s = |k: &str| c.get(k).and_then(Value::as_str);
    // NumericDate may be fractional.
    #[allow(clippy::cast_possible_truncation)]
    let t = |k: &str| c.get(k).and_then(Value::as_f64).map(|f| f as i64);
    if s("iss") != Some(issuer) {
        return Err(token("wrong issuer"));
    }
    let aud: Vec<&str> = match c.get("aud") {
        Some(Value::String(a)) => vec![a],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    if !aud.contains(&client_id) {
        return Err(token("issued for a different client"));
    }
    let azp = s("azp");
    if (aud.len() > 1 && azp.is_none()) || azp.is_some_and(|a| a != client_id) {
        return Err(token("authorized party is a different client"));
    }
    if t("exp").is_none_or(|e| e <= now - LEEWAY_SECS) {
        return Err(token("expired"));
    }
    if t("iat").is_none_or(|i| i > now + LEEWAY_SECS)
        || t("nbf").is_some_and(|n| n > now + LEEWAY_SECS)
    {
        return Err(token("not valid yet (check the server clock)"));
    }
    if !s("nonce").is_some_and(|n| noglobe_iam::token::str_eq(n, nonce)) {
        return Err(token("wrong nonce"));
    }
    if !s("sub").is_some_and(|s| !s.is_empty() && s.len() <= 255) {
        return Err(token("missing subject"));
    }
    Ok(())
}

/// A claim by literal name, else as a dotted path (`realm_access.roles`).
pub fn claim<'a>(claims: &'a Value, name: &str) -> Option<&'a Value> {
    claims
        .get(name)
        .or_else(|| name.split('.').try_fold(claims, |v, part| v.get(part)))
        .filter(|v| !v.is_null())
}

/// Group names from a claim holding one string or a list of strings.
pub fn group_names(v: &Value) -> BTreeSet<String> {
    match v {
        Value::String(s) => BTreeSet::from([s.clone()]),
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => BTreeSet::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        for ok in [
            "https://id.example.com",
            "https://id.example.com/realms/x",
            "http://127.0.0.1:8080",
            "http://localhost:1",
            "http://[::1]:1",
        ] {
            assert!(check_issuer(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://id.example.com",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com",
            "ftp://127.0.0.1",
            "file:///etc/passwd",
            "https://user:pw@id.example.com",
            "https://id.example.com/#x",
            "https://id.example.com/?a=b",
            "id.example.com",
            "",
        ] {
            assert!(check_issuer(bad).is_err(), "{bad}");
        }
        assert_eq!(
            check_origin("https://s.example/").unwrap(),
            "https://s.example"
        );
        assert!(check_origin("https://s.example/console").is_err());
    }

    #[test]
    fn claims_are_checked() {
        let good = json!({"iss":"https://i","aud":"c","sub":"s","nonce":"n","iat":1000,"exp":2000});
        let check = |v: &Value| check_claims(v, "https://i", "c", "n", 1000);
        check(&good).unwrap();
        for (k, v) in [
            ("iss", json!("https://i/")),
            ("aud", json!("other")),
            ("aud", json!(["c", "other"])),
            ("aud", json!([])),
            ("azp", json!("other")),
            ("exp", json!(940)),
            ("exp", json!("2000")),
            ("iat", json!(1061)),
            ("nbf", json!(1061)),
            ("nonce", json!("x")),
            ("sub", json!("")),
            ("sub", json!("a".repeat(256))),
        ] {
            let mut c = good.clone();
            c[k] = v.clone();
            assert!(check(&c).is_err(), "{k} = {v}");
        }
        for k in ["iss", "aud", "exp", "iat", "nonce", "sub"] {
            let mut c = good.clone();
            c.as_object_mut().unwrap().remove(k);
            assert!(check(&c).is_err(), "missing {k}");
        }
        let mut multi = good.clone();
        multi["aud"] = json!(["c", "other"]);
        multi["azp"] = json!("c");
        check(&multi).unwrap();
    }

    #[test]
    fn claim_paths() {
        let c =
            json!({"https://x.y/groups": ["a"], "realm_access": {"roles": ["b", 1]}, "g": "one"});
        assert_eq!(
            group_names(claim(&c, "https://x.y/groups").unwrap()),
            BTreeSet::from(["a".into()])
        );
        assert_eq!(
            group_names(claim(&c, "realm_access.roles").unwrap()),
            BTreeSet::from(["b".into()])
        );
        assert_eq!(
            group_names(claim(&c, "g").unwrap()),
            BTreeSet::from(["one".into()])
        );
        assert!(claim(&c, "realm_access.nothing").is_none());
    }

    #[test]
    fn encoding() {
        assert_eq!(encode("a b&c=/é~"), "a%20b%26c%3D%2F%C3%A9~");
    }
}
