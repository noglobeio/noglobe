//! Percent-encoding, query strings and path-style addressing.

use noglobe_core::name::{BucketName, ObjectKey};

use crate::{Code, S3Error};

/// AWS canonical encoding: everything but unreserved characters is escaped;
/// `/` is kept when `keep_slash`.
#[must_use]
pub fn encode(s: &[u8], keep_slash: bool) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len());
    for &b in s {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'.' | b'_' | b'~')
            || (keep_slash && b == b'/')
        {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Decode percent-escapes; `None` for truncated or non-hex escapes.
#[must_use]
pub fn decode(s: &str, plus_is_space: bool) -> Option<Vec<u8>> {
    let hex = |b: u8| {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                out.push(hex(*b.get(i + 1)?)? << 4 | hex(*b.get(i + 2)?)?);
                i += 3;
                continue;
            }
            b'+' if plus_is_space => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    Some(out)
}

/// Decoded query parameters in request order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query(pub Vec<(String, String)>);

impl Query {
    pub fn parse(raw: &str) -> Result<Self, S3Error> {
        let text = |s: &str| {
            decode(s, true)
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or_else(|| S3Error::from(Code::InvalidURI))
        };
        raw.split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                Ok((text(k)?, text(v)?))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// First value of `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
}

/// What a path-style request addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Service,
    Bucket(BucketName),
    Object(BucketName, ObjectKey),
}

impl Target {
    /// Parse the raw (still encoded) request path. Nothing is normalized:
    /// `a//b` and `a/../b` are legitimate, distinct object keys.
    pub fn parse(raw_path: &str) -> Result<Self, S3Error> {
        let path = decode(raw_path, false)
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(|| S3Error::from(Code::InvalidURI))?;
        let path = path.strip_prefix('/').ok_or(Code::InvalidURI)?;
        if path.is_empty() {
            return Ok(Self::Service);
        }
        let (bucket, key) = path.split_once('/').unwrap_or((path, ""));
        let bucket = BucketName::new(bucket).map_err(|_| Code::InvalidBucketName)?;
        if key.is_empty() {
            return Ok(Self::Bucket(bucket));
        }
        Ok(Self::Object(bucket, object_key(key)?))
    }
}

pub fn object_key(key: &str) -> Result<ObjectKey, S3Error> {
    if key.len() > ObjectKey::MAX_LEN {
        return Err(Code::KeyTooLongError.into());
    }
    ObjectKey::new(key).map_err(|e| S3Error::new(Code::InvalidArgument, e.to_string()))
}

/// Parse `x-amz-copy-source`: `[/]bucket/key[?versionId=id]`, percent-encoded.
pub fn copy_source(v: &str) -> Result<(BucketName, ObjectKey, Option<String>), S3Error> {
    let (path, query) = v.split_once('?').unwrap_or((v, ""));
    let version = Query::parse(query)?.get("versionId").map(str::to_string);
    let path = format!("/{}", path.strip_prefix('/').unwrap_or(path));
    match Target::parse(&path)? {
        Target::Object(b, k) => Ok((b, k, version)),
        _ => Err(S3Error::new(
            Code::InvalidArgument,
            "x-amz-copy-source must be /bucket/key",
        )),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn targets() {
        let obj = |p: &str| match Target::parse(p).unwrap() {
            Target::Object(b, k) => (b.to_string(), k.as_str().to_string()),
            t => panic!("{t:?}"),
        };
        assert_eq!(Target::parse("/").unwrap(), Target::Service);
        for p in ["/bkt", "/bkt/"] {
            assert!(matches!(Target::parse(p).unwrap(), Target::Bucket(_)));
        }
        assert_eq!(obj("/bkt/a//b/../c"), ("bkt".into(), "a//b/../c".into()));
        assert_eq!(obj("/bkt//x"), ("bkt".into(), "/x".into()));
        assert_eq!(obj("/bkt/a%2Fb%20c+d"), ("bkt".into(), "a/b c+d".into()));
        let code = |p: &str| Target::parse(p).unwrap_err().code;
        assert_eq!(code("/BAD_/x"), Code::InvalidBucketName);
        assert_eq!(code("/bkt/%zz"), Code::InvalidURI);
        assert_eq!(code("/bkt/%ff"), Code::InvalidURI);
        assert_eq!(code("/bkt/a%00"), Code::InvalidArgument);
        assert_eq!(
            code(&format!("/bkt/{}", "a".repeat(1025))),
            Code::KeyTooLongError
        );
    }

    #[test]
    fn queries_and_copy_sources() {
        let q = Query::parse("list-type=2&prefix=a%2Bb+c&acl&x=1&x=2").unwrap();
        assert_eq!(q.get("prefix"), Some("a+b c"));
        assert!(q.has("acl") && !q.has("policy"));
        assert_eq!(q.get("x"), Some("1"));
        let (b, k, v) = copy_source("bkt/a%20b").unwrap();
        assert_eq!(v, None);
        assert_eq!((b.as_str(), k.as_str()), ("bkt", "a b"));
        assert!(copy_source("/bkt").is_err());
        assert_eq!(
            copy_source("/bkt/k?versionId=7").unwrap().2.as_deref(),
            Some("7")
        );
    }

    proptest! {
        #[test]
        fn encode_decode_roundtrip(b in proptest::collection::vec(any::<u8>(), 0..64)) {
            prop_assert_eq!(decode(&encode(&b, false), true).unwrap(), b.clone());
            prop_assert_eq!(decode(&encode(&b, true), false).unwrap(), b);
        }
        #[test]
        fn parsing_never_panics(s in ".{0,64}") {
            let _ = Target::parse(&s);
            let _ = Query::parse(&s);
            let _ = copy_source(&s);
        }
    }
}
