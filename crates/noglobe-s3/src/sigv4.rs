//! AWS Signature Version 4 verification.
//!
//! Verification is split in two so the caller can look up the secret:
//! [`Auth::parse`] extracts and validates everything the client claims, and
//! [`Auth::verify`] recomputes the signature and compares it in constant time.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::uri::{self, Query};
use crate::{Code, S3Error};

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
/// Allowed clock difference between client and server.
pub const MAX_SKEW_SECS: i64 = 15 * 60;
/// Longest lifetime of a presigned URL (7 days).
pub const MAX_EXPIRES_SECS: i64 = 7 * 24 * 3600;
/// Longest life of a presigned address that only reads. S3 allows a week for
/// everything; the client libraries make longer ones for links in mails.
pub const MAX_READ_EXPIRES_SECS: i64 = 366 * 24 * 3600;
pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// The parts of an HTTP request that are signed.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub method: &'a str,
    /// Still percent-encoded.
    pub raw_path: &'a str,
    pub query: &'a Query,
    /// Lower-cased names; includes `host`.
    pub headers: &'a [(String, String)],
}

impl<'a> Request<'a> {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// How the payload is covered by the signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// SHA-256 of the whole body.
    Sha256([u8; 32]),
    Unsigned,
    /// `aws-chunked` with a signature per chunk.
    SignedChunks {
        trailer: bool,
    },
    /// `aws-chunked`, unsigned, checksum in the trailer.
    UnsignedChunksTrailer,
}

impl Payload {
    fn parse(v: &str) -> Result<Self, S3Error> {
        Ok(match v {
            UNSIGNED_PAYLOAD => Self::Unsigned,
            "STREAMING-AWS4-HMAC-SHA256-PAYLOAD" => Self::SignedChunks { trailer: false },
            "STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER" => Self::SignedChunks { trailer: true },
            "STREAMING-UNSIGNED-PAYLOAD-TRAILER" => Self::UnsignedChunksTrailer,
            hex => Self::Sha256(unhex(hex).ok_or_else(|| {
                S3Error::new(
                    Code::InvalidArgument,
                    "x-amz-content-sha256 must be a SHA-256 digest or a supported payload mode",
                )
            })?),
        })
    }
}

fn unhex(s: &str) -> Option<[u8; 32]> {
    data_encoding::HEXLOWER
        .decode(s.as_bytes())
        .ok()?
        .try_into()
        .ok()
}

/// The credentials a request claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Auth {
    pub access_key: String,
    pub payload: Payload,
    pub presigned: bool,
    /// `YYYYMMDDTHHMMSSZ`.
    timestamp: String,
    region: String,
    signed_headers: Vec<String>,
    signature: [u8; 32],
    payload_text: String,
}

/// Credentials for requests to another server.
#[derive(Clone)]
pub struct Credentials {
    pub access_key: String,
    pub secret: String,
    pub region: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("access_key", &self.access_key)
            .finish_non_exhaustive()
    }
}

/// Sign a request to another server. All of its headers are signed; returned
/// are those to add. `payload` is a SHA-256 in hex or [`UNSIGNED_PAYLOAD`].
pub fn sign(
    req: &Request<'_>,
    c: &Credentials,
    payload: &str,
    now: i64,
) -> Result<[(&'static str, String); 3], S3Error> {
    let timestamp = format_timestamp(now);
    let mut headers = req.headers.to_vec();
    headers.push(("x-amz-date".into(), timestamp.clone()));
    headers.push(("x-amz-content-sha256".into(), payload.into()));
    let mut names: Vec<_> = headers.iter().map(|(k, _)| k.clone()).collect();
    names.sort();
    names.dedup();
    let auth = Auth {
        access_key: c.access_key.clone(),
        payload: Payload::Unsigned,
        presigned: false,
        timestamp: timestamp.clone(),
        region: c.region.clone(),
        signed_headers: names,
        signature: [0; 32],
        payload_text: payload.into(),
    };
    let signed = Request {
        headers: &headers,
        ..*req
    };
    let to_sign = auth.to_sign(&signed)?;
    let key = signing_key(c.secret.as_bytes(), &timestamp[..8], &c.region);
    let value = format!(
        "{ALGORITHM} Credential={}/{},SignedHeaders={},Signature={}",
        c.access_key,
        auth.scope(),
        auth.signed_headers.join(";"),
        hex(&mac(&key, to_sign.as_bytes()))
    );
    Ok([
        ("x-amz-date", timestamp),
        ("x-amz-content-sha256", payload.into()),
        ("authorization", value),
    ])
}

/// Everything needed to verify the chunks that follow the headers.
#[derive(Clone)]
pub struct ChunkSigner {
    key: [u8; 32],
    timestamp: String,
    scope: String,
    previous: String,
}

impl std::fmt::Debug for ChunkSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkSigner").finish_non_exhaustive()
    }
}

impl Auth {
    /// Extract the credentials, or `None` for an anonymous request.
    /// `now` is in Unix seconds.
    pub fn parse(req: &Request<'_>, region: &str, now: i64) -> Result<Option<Self>, S3Error> {
        let auth = if let Some(h) = req.header("authorization") {
            if req.query.has("X-Amz-Signature") {
                return Err(S3Error::new(
                    Code::InvalidArgument,
                    "only one authentication mechanism is allowed",
                ));
            }
            Self::from_header(req, h, region)?
        } else if req.query.has("X-Amz-Algorithm") || req.query.has("X-Amz-Signature") {
            Self::from_query(req, region, now)?
        } else if req.query.has("AWSAccessKeyId") {
            // Some SDKs still presign with V2 (HMAC-SHA1) unless told otherwise.
            return Err(S3Error::new(
                Code::InvalidRequest,
                "Signature Version 2 is not supported; configure the client to use Signature Version 4 (s3v4)",
            ));
        } else {
            return Ok(None);
        };
        // The host, and every x-amz-* header sent, must be covered: otherwise
        // whoever holds the signed request could change its meaning.
        for (name, _) in req.headers {
            let must = name == "host" || name.starts_with("x-amz-");
            if must && !auth.signed_headers.iter().any(|s| s == name) {
                return Err(S3Error::new(
                    Code::AccessDenied,
                    format!("header {name:?} is present in the request but was not signed"),
                ));
            }
        }
        if !auth.signed_headers.iter().any(|s| s == "host") {
            return Err(S3Error::new(
                Code::AccessDenied,
                "the host header must be signed",
            ));
        }
        if !auth.presigned {
            let t = parse_timestamp(&auth.timestamp).ok_or(Code::AccessDenied)?;
            if (now - t).abs() > MAX_SKEW_SECS {
                return Err(Code::RequestTimeTooSkewed.into());
            }
        }
        Ok(Some(auth))
    }

    fn from_header(req: &Request<'_>, h: &str, region: &str) -> Result<Self, S3Error> {
        let bad = |m: &str| S3Error::new(Code::AuthorizationHeaderMalformed, m);
        let rest = h.strip_prefix(ALGORITHM).ok_or_else(|| {
            S3Error::new(Code::InvalidRequest, "only AWS4-HMAC-SHA256 is supported")
        })?;
        let (mut cred, mut signed, mut sig) = (None, None, None);
        for field in rest.split(',') {
            match field.trim().split_once('=') {
                Some(("Credential", v)) => cred = Some(v),
                Some(("SignedHeaders", v)) => signed = Some(v),
                Some(("Signature", v)) => sig = Some(v),
                _ => return Err(bad("unexpected field in the authorization header")),
            }
        }
        let (Some(cred), Some(signed), Some(sig)) = (cred, signed, sig) else {
            return Err(bad("Credential, SignedHeaders and Signature are required"));
        };
        let timestamp = match (req.header("x-amz-date"), req.header("date")) {
            (Some(d), _) => d.to_string(),
            (None, Some(d)) => httpdate::parse_http_date(d)
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                .map(format_timestamp)
                .ok_or_else(|| S3Error::new(Code::AccessDenied, "invalid date header"))?,
            _ => {
                return Err(S3Error::new(
                    Code::AccessDenied,
                    "a valid x-amz-date or date header is required",
                ));
            }
        };
        let payload_text = req.header("x-amz-content-sha256").ok_or_else(|| {
            S3Error::new(
                Code::InvalidRequest,
                "missing required header x-amz-content-sha256",
            )
        })?;
        let access_key = check_scope(cred, &timestamp, region).map_err(|m| bad(&m))?;
        Ok(Self {
            access_key,
            payload: Payload::parse(payload_text)?,
            presigned: false,
            timestamp,
            region: region.to_string(),
            signed_headers: signed.split(';').map(str::to_string).collect(),
            signature: unhex(sig).ok_or_else(|| bad("malformed signature"))?,
            payload_text: payload_text.to_string(),
        })
    }

    fn from_query(req: &Request<'_>, region: &str, now: i64) -> Result<Self, S3Error> {
        let bad = |m: &str| S3Error::new(Code::AuthorizationQueryParametersError, m);
        let q = |name: &str| {
            let mut found = req.query.0.iter().filter(|(k, _)| k == name);
            match (found.next(), found.next()) {
                (Some((_, v)), None) => Ok(v.as_str()),
                _ => Err(bad(&format!("{name} must be given exactly once"))),
            }
        };
        if q("X-Amz-Algorithm")? != ALGORITHM {
            return Err(bad("X-Amz-Algorithm must be AWS4-HMAC-SHA256"));
        }
        if req.query.has("X-Amz-Security-Token") {
            return Err(S3Error::new(
                Code::NotImplemented,
                "temporary security credentials are not implemented",
            ));
        }
        let timestamp = q("X-Amz-Date")?.to_string();
        let t = parse_timestamp(&timestamp).ok_or_else(|| bad("malformed X-Amz-Date"))?;
        let longest = match req.method {
            "GET" | "HEAD" => MAX_READ_EXPIRES_SECS,
            _ => MAX_EXPIRES_SECS,
        };
        let expires = q("X-Amz-Expires")?
            .parse::<i64>()
            .ok()
            .filter(|e| (1..=longest).contains(e))
            .ok_or_else(|| {
                bad(&format!(
                    "X-Amz-Expires must be between 1 and {longest} seconds"
                ))
            })?;
        if t - now > MAX_SKEW_SECS {
            return Err(S3Error::new(Code::AccessDenied, "Request is not valid yet"));
        }
        if now >= t + expires {
            return Err(S3Error::new(Code::AccessDenied, "Request has expired"));
        }
        let access_key =
            check_scope(q("X-Amz-Credential")?, &timestamp, region).map_err(|m| bad(&m))?;
        let payload_text = req
            .header("x-amz-content-sha256")
            .or_else(|| req.query.get("X-Amz-Content-Sha256"))
            .unwrap_or(UNSIGNED_PAYLOAD);
        Ok(Self {
            access_key,
            payload: Payload::parse(payload_text)?,
            presigned: true,
            timestamp,
            region: region.to_string(),
            signed_headers: q("X-Amz-SignedHeaders")?
                .split(';')
                .map(str::to_string)
                .collect(),
            signature: unhex(q("X-Amz-Signature")?).ok_or_else(|| bad("malformed signature"))?,
            payload_text: payload_text.to_string(),
        })
    }

    fn scope(&self) -> String {
        format!("{}/{}/s3/aws4_request", &self.timestamp[..8], self.region)
    }

    /// Check the signature against the secret of [`Self::access_key`].
    pub fn verify(&self, req: &Request<'_>, secret: &[u8]) -> Result<ChunkSigner, S3Error> {
        let to_sign = self.to_sign(req)?;
        let scope = self.scope();
        let key = signing_key(secret, &self.timestamp[..8], &self.region);
        let expected = mac(&key, to_sign.as_bytes());
        if !bool::from(expected.ct_eq(&self.signature)) {
            return Err(Code::SignatureDoesNotMatch.into());
        }
        Ok(ChunkSigner {
            key,
            timestamp: self.timestamp.clone(),
            scope,
            previous: hex(&self.signature),
        })
    }

    fn to_sign(&self, req: &Request<'_>) -> Result<String, S3Error> {
        let canonical = self.canonical_request(req)?;
        Ok(format!(
            "{ALGORITHM}\n{}\n{}\n{}",
            self.timestamp,
            self.scope(),
            hex(&Sha256::digest(canonical.as_bytes()))
        ))
    }

    fn canonical_request(&self, req: &Request<'_>) -> Result<String, S3Error> {
        let path = uri::decode(req.raw_path, false).ok_or(Code::InvalidURI)?;
        let mut query: Vec<_> = req
            .query
            .0
            .iter()
            .filter(|(k, _)| !(self.presigned && k == "X-Amz-Signature"))
            .map(|(k, v)| {
                (
                    uri::encode(k.as_bytes(), false),
                    uri::encode(v.as_bytes(), false),
                )
            })
            .collect();
        query.sort();
        let query: Vec<_> = query.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut headers = String::new();
        for name in &self.signed_headers {
            let values: Vec<_> = req
                .headers
                .iter()
                .filter(|(k, _)| k == name)
                .map(|(_, v)| v.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect();
            if values.is_empty() {
                return Err(S3Error::new(
                    Code::SignatureDoesNotMatch,
                    format!("signed header {name:?} is missing from the request"),
                ));
            }
            headers.push_str(&format!("{name}:{}\n", values.join(",")));
        }
        Ok(format!(
            "{}\n{}\n{}\n{headers}\n{}\n{}",
            req.method,
            uri::encode(&path, true),
            query.join("&"),
            self.signed_headers.join(";"),
            self.payload_text
        ))
    }
}

impl ChunkSigner {
    /// Verify the signature of the next chunk given the SHA-256 of its data.
    pub fn verify_chunk(&mut self, data_sha256: &[u8], signature: &str) -> Result<(), S3Error> {
        let to_sign = format!(
            "AWS4-HMAC-SHA256-PAYLOAD\n{}\n{}\n{}\n{}\n{}",
            self.timestamp,
            self.scope,
            self.previous,
            hex(&Sha256::digest(b"")),
            hex(data_sha256)
        );
        self.advance(&to_sign, signature)
    }

    /// Verify the trailer signature; `canonical` is `name:value\n` per line.
    pub fn verify_trailer(&mut self, canonical: &str, signature: &str) -> Result<(), S3Error> {
        let to_sign = format!(
            "AWS4-HMAC-SHA256-TRAILER\n{}\n{}\n{}\n{}",
            self.timestamp,
            self.scope,
            self.previous,
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        self.advance(&to_sign, signature)
    }

    fn advance(&mut self, to_sign: &str, signature: &str) -> Result<(), S3Error> {
        let expected = mac(&self.key, to_sign.as_bytes());
        let given = unhex(signature).ok_or(Code::SignatureDoesNotMatch)?;
        if !bool::from(expected.ct_eq(&given)) {
            return Err(Code::SignatureDoesNotMatch.into());
        }
        self.previous = hex(&expected);
        Ok(())
    }
}

/// Validate `KEY/DATE/REGION/s3/aws4_request`; returns the access key.
fn check_scope(cred: &str, timestamp: &str, region: &str) -> Result<String, String> {
    let mut it = cred.rsplitn(5, '/');
    let (Some(term), Some(service), Some(r), Some(date), Some(key)) =
        (it.next(), it.next(), it.next(), it.next(), it.next())
    else {
        return Err("malformed credential scope".into());
    };
    if term != "aws4_request" || service != "s3" {
        return Err("the credential scope must end in s3/aws4_request".into());
    }
    if r != region {
        return Err(format!("the region {r:?} is wrong; expecting {region:?}"));
    }
    if parse_timestamp(timestamp).is_none() || date != &timestamp[..8] {
        return Err("the credential date does not match the request date".into());
    }
    Ok(key.to_string())
}

fn mac(key: &[u8], data: &[u8]) -> [u8; 32] {
    // HMAC accepts keys of any length; an empty tag never matches anything.
    match Hmac::<Sha256>::new_from_slice(key) {
        Ok(mut m) => {
            m.update(data);
            m.finalize().into_bytes().into()
        }
        Err(_) => unreachable!("HMAC accepts any key length"),
    }
}

fn signing_key(secret: &[u8], date: &str, region: &str) -> [u8; 32] {
    let k = mac(&[b"AWS4", secret].concat(), date.as_bytes());
    let k = mac(&k, region.as_bytes());
    let k = mac(&k, b"s3");
    mac(&k, b"aws4_request")
}

fn hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(b)
}

/// The access key, date (`YYYYMMDD`) and region of an `x-amz-credential`
/// value (`key/date/region/s3/aws4_request`).
#[must_use]
pub fn parse_credential(cred: &str) -> Option<(String, String, String)> {
    let mut it = cred.rsplitn(5, '/');
    let (term, service, region, date, key) =
        (it.next()?, it.next()?, it.next()?, it.next()?, it.next()?);
    (term == "aws4_request"
        && service == "s3"
        && date.len() == 8
        && date.bytes().all(|b| b.is_ascii_digit()))
    .then(|| (key.to_string(), date.to_string(), region.to_string()))
}

/// Verify a browser POST upload: the client signs the Base64 policy document
/// with the ordinary signing key (HMAC-SHA256) and sends the hex signature.
pub fn verify_post_policy(
    secret: &[u8],
    date8: &str,
    region: &str,
    policy_base64: &str,
    signature_hex: &str,
) -> Result<(), S3Error> {
    let key = signing_key(secret, date8, region);
    let expected = hex(&mac(&key, policy_base64.as_bytes()));
    if expected.len() != signature_hex.len()
        || !bool::from(expected.as_bytes().ct_eq(signature_hex.as_bytes()))
    {
        return Err(Code::SignatureDoesNotMatch.into());
    }
    Ok(())
}

/// `YYYYMMDDTHHMMSSZ` → Unix seconds.
pub(crate) fn parse_timestamp(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| {
        let d = &s.as_bytes()[r];
        d.iter()
            .all(u8::is_ascii_digit)
            .then(|| d.iter().fold(0i64, |acc, c| acc * 10 + i64::from(c - b'0')))
    };
    let (y, m, d) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let (h, mi, sec) = (n(9..11)?, n(11..13)?, n(13..15)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    Some(days_from_civil(y, m, d) * 86_400 + h * 3600 + mi * 60 + sec)
}

/// Days since the epoch (Howard Hinnant's algorithm).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil date and time of Unix seconds: `(y, m, d, h, min, s)`.
#[must_use]
pub fn civil(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let d = doy - (153 * mp + 2) / 5 + 1;
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

fn format_timestamp(secs: i64) -> String {
    let (y, m, d, h, mi, s) = civil(secs);
    format!("{y:04}{m:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // Examples from the AWS documentation ("Authenticating Requests",
    // Amazon S3 API Reference).
    const KEY: &str = "AKIAIOSFODNN7EXAMPLE";
    const SECRET: &[u8] = b"wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const HOST: &str = "examplebucket.s3.amazonaws.com";
    const DATE: &str = "20130524T000000Z";

    fn now() -> i64 {
        parse_timestamp(DATE).unwrap()
    }

    fn headers(h: &[(&str, &str)]) -> Vec<(String, String)> {
        h.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }

    fn check(
        method: &str,
        path: &str,
        query: &str,
        h: &[(&str, &str)],
        signed: &str,
        sig: &str,
        now: i64,
    ) -> Result<ChunkSigner, S3Error> {
        let mut h = headers(h);
        h.push((
            "authorization".into(),
            format!("AWS4-HMAC-SHA256 Credential={KEY}/20130524/us-east-1/s3/aws4_request,SignedHeaders={signed},Signature={sig}"),
        ));
        let query = Query::parse(query).unwrap();
        let req = Request {
            method,
            raw_path: path,
            query: &query,
            headers: &h,
        };
        let a = Auth::parse(&req, "us-east-1", now)?.unwrap();
        assert_eq!(a.access_key, KEY);
        a.verify(&req, SECRET)
    }

    const BASE: [(&str, &str); 3] = [
        ("host", HOST),
        ("x-amz-content-sha256", EMPTY),
        ("x-amz-date", DATE),
    ];
    const LIST_SIG: &str = "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7";

    #[test]
    fn aws_header_examples() {
        let get = [&BASE[..], &[("range", "bytes=0-9")]].concat();
        check(
            "GET",
            "/test.txt",
            "",
            &get,
            "host;range;x-amz-content-sha256;x-amz-date",
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
            now(),
        )
        .unwrap();
        let put = [
            ("date", "Fri, 24 May 2013 00:00:00 GMT"),
            ("host", HOST),
            (
                "x-amz-content-sha256",
                "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072",
            ),
            ("x-amz-date", DATE),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
        ];
        check(
            "PUT",
            "/test%24file.text",
            "",
            &put,
            "date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class",
            "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd",
            now(),
        )
        .unwrap();
        let s = "host;x-amz-content-sha256;x-amz-date";
        check(
            "GET",
            "/",
            "lifecycle",
            &BASE,
            s,
            "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543",
            now(),
        )
        .unwrap();
        check("GET", "/", "max-keys=2&prefix=J", &BASE, s, LIST_SIG, now()).unwrap();
        // The order of query parameters is irrelevant.
        check("GET", "/", "prefix=J&max-keys=2", &BASE, s, LIST_SIG, now()).unwrap();
    }

    #[test]
    fn signed_requests_verify() {
        let query = Query::parse("tagging&x=a b").unwrap();
        let h = headers(&[("host", "s3.example.com"), ("x-amz-meta-a", "1  2")]);
        let c = Credentials {
            access_key: "AK".into(),
            secret: "secret".into(),
            region: "r1".into(),
        };
        let request = |h| Request {
            method: "PUT",
            raw_path: "/b/a%20b%C3%BC",
            query: &query,
            headers: h,
        };
        let add = sign(&request(&h), &c, UNSIGNED_PAYLOAD, now()).unwrap();
        let mut h = h.clone();
        h.extend(add.map(|(k, v)| (k.to_string(), v)));
        let a = Auth::parse(&request(&h), "r1", now()).unwrap().unwrap();
        assert!(a.verify(&request(&h), b"secret").is_ok());
        assert!(a.verify(&request(&h), b"other").is_err());
    }

    #[test]
    fn any_change_breaks_the_signature() {
        let s = "host;x-amz-content-sha256;x-amz-date";
        let code = |m: &str, p: &str, q: &str, h: &[(&str, &str)], now| {
            check(m, p, q, h, s, LIST_SIG, now).unwrap_err().code
        };
        let q = "max-keys=2&prefix=J";
        let mismatch = Code::SignatureDoesNotMatch;
        assert_eq!(code("PUT", "/", q, &BASE, now()), mismatch);
        assert_eq!(code("GET", "/x", q, &BASE, now()), mismatch);
        assert_eq!(
            code("GET", "/", "max-keys=3&prefix=J", &BASE, now()),
            mismatch
        );
        assert_eq!(
            code("GET", "/", &format!("{q}&policy"), &BASE, now()),
            mismatch
        );
        let host = [("host", "evil"), BASE[1], BASE[2]];
        assert_eq!(code("GET", "/", q, &host, now()), mismatch);
        // An extra x-amz-* header that was not signed is refused outright.
        let extra = [&BASE[..], &[("x-amz-copy-source", "/a/b")]].concat();
        assert_eq!(code("GET", "/", q, &extra, now()), Code::AccessDenied);
        for skew in [-901, 901] {
            assert_eq!(
                code("GET", "/", q, &BASE, now() + skew),
                Code::RequestTimeTooSkewed
            );
        }
        check("GET", "/", q, &BASE, s, LIST_SIG, now() + 900).unwrap();
        // An unsigned host is refused.
        let e = check(
            "GET",
            "/",
            q,
            &BASE,
            "x-amz-content-sha256;x-amz-date",
            LIST_SIG,
            now(),
        );
        assert_eq!(e.unwrap_err().code, Code::AccessDenied);
    }

    #[test]
    fn aws_presigned_example() {
        let base = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={KEY}%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date={DATE}&X-Amz-SignedHeaders=host"
        );
        let sig = "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404";
        let h = headers(&[("host", HOST)]);
        let run = |query: String, now: i64| {
            let query = Query::parse(&query).unwrap();
            let req = Request {
                method: "GET",
                raw_path: "/test.txt",
                query: &query,
                headers: &h,
            };
            let a = Auth::parse(&req, "us-east-1", now)?.unwrap();
            assert!(a.presigned);
            assert_eq!(a.payload, Payload::Unsigned);
            a.verify(&req, SECRET)
        };
        let url = |e: &str| format!("{base}&X-Amz-Expires={e}&X-Amz-Signature={sig}");
        run(url("86400"), now()).unwrap();
        run(url("86400"), now() + 86_399).unwrap();
        let code = |q: String, now| run(q, now).unwrap_err().code;
        assert_eq!(code(url("86400"), now() + 86_400), Code::AccessDenied);
        assert_eq!(code(url("86400"), now() - 901), Code::AccessDenied);
        // A client cannot extend the lifetime.
        assert_eq!(code(url("604800"), now()), Code::SignatureDoesNotMatch);
        for e in ["0", "-1", "31622401", "x"] {
            assert_eq!(code(url(e), now()), Code::AuthorizationQueryParametersError);
        }
        assert_eq!(
            code(format!("{}&X-Amz-Expires=5", url("86400")), now()),
            Code::AuthorizationQueryParametersError
        );
    }

    #[test]
    fn malformed_credentials() {
        let q = Query::default();
        let parse = |auth: &str| {
            let mut h = headers(&BASE);
            h.push(("authorization".into(), auth.into()));
            let req = Request {
                method: "GET",
                raw_path: "/",
                query: &q,
                headers: &h,
            };
            Auth::parse(&req, "us-east-1", now()).unwrap_err().code
        };
        let with = |scope: &str| {
            format!(
                "AWS4-HMAC-SHA256 Credential={KEY}/{scope}, SignedHeaders=host, Signature={EMPTY}"
            )
        };
        for a in [
            with("20130524/eu-west-1/s3/aws4_request"),
            with("20130525/us-east-1/s3/aws4_request"),
            with("20130524/us-east-1/ec2/aws4_request"),
            with("s3/aws4_request"),
            "AWS4-HMAC-SHA256 Credential=x".into(),
            "AWS4-HMAC-SHA256".into(),
        ] {
            assert_eq!(parse(&a), Code::AuthorizationHeaderMalformed, "{a}");
        }
        assert_eq!(parse("AWS AKIA:sig"), Code::InvalidRequest);
        let h = headers(&BASE);
        let req = Request {
            method: "GET",
            raw_path: "/",
            query: &q,
            headers: &h,
        };
        assert_eq!(Auth::parse(&req, "us-east-1", now()), Ok(None));
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("19700101T000000Z"), Some(0));
        assert_eq!(parse_timestamp("20130524T000000Z"), Some(1_369_353_600));
        for t in [0, 951_782_400, 1_709_164_800, 1_798_243_199] {
            assert_eq!(parse_timestamp(&format_timestamp(t)), Some(t));
        }
        for bad in [
            "",
            "20130524",
            "20131324T000000Z",
            "2013052aT000000Z",
            "20130524T000000+",
        ] {
            assert_eq!(parse_timestamp(bad), None);
        }
        // Multi-byte characters must not split a slice.
        assert_eq!(parse_timestamp("2013052éT00000Z"), None);
    }

    #[test]
    fn post_policy_signature_and_credential() {
        let secret = b"wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let (date, region) = ("20261231", "us-east-1");
        let policy = "eyJleHBpcmF0aW9uIjoiMjAyNy0wMS0wMVQwMDowMDowMFoifQ";
        let key = signing_key(secret, date, region);
        let sig = hex(&mac(&key, policy.as_bytes()));
        verify_post_policy(secret, date, region, policy, &sig).unwrap();
        // A wrong signature or a changed policy is rejected.
        assert!(verify_post_policy(secret, date, region, policy, "deadbeef").is_err());
        assert!(verify_post_policy(secret, date, region, "tampered", &sig).is_err());

        assert_eq!(
            parse_credential("AKIAEXAMPLE/20261231/us-east-1/s3/aws4_request"),
            Some(("AKIAEXAMPLE".into(), "20261231".into(), "us-east-1".into()))
        );
        assert_eq!(
            parse_credential("AKIA/20261231/us-east-1/iam/aws4_request"),
            None
        );
        assert_eq!(parse_credential("nope"), None);
    }
}
