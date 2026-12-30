//! The policy of a browser POST upload (S3 POST uploads). The application
//! signs a Base64 JSON document with an `expiration` and `conditions` on the
//! form fields; noglobe checks the submitted fields and the file size against
//! it. See ADR-027.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::sigv4::parse_timestamp;
use crate::{Code, S3Error};

/// Check a signed policy against the submitted form `fields` (lower-cased
/// names) and the `file_size`. `now` is Unix seconds.
pub fn check(
    policy_json: &[u8],
    fields: &BTreeMap<String, String>,
    file_size: Option<u64>,
    now: i64,
) -> Result<(), S3Error> {
    let nomatch = |m: &str| {
        S3Error::new(
            Code::AccessDenied,
            format!("the upload breaks the policy: {m}"),
        )
    };
    let malformed = || S3Error::from(Code::MalformedPOSTRequest);
    let doc: Value = serde_json::from_slice(policy_json).map_err(|_| malformed())?;

    let exp = doc
        .get("expiration")
        .and_then(Value::as_str)
        .and_then(iso_to_epoch)
        .ok_or_else(malformed)?;
    if now > exp {
        return Err(nomatch("it has expired"));
    }

    let conditions = doc
        .get("conditions")
        .and_then(Value::as_array)
        .ok_or_else(malformed)?;
    let field = |name: &str| fields.get(&name.to_ascii_lowercase()).map(String::as_str);
    for cond in conditions {
        match cond {
            // {"name": "value"}: an exact match.
            Value::Object(map) => {
                for (name, want) in map {
                    let want = want.as_str().ok_or_else(malformed)?;
                    if field(name) != Some(want) {
                        return Err(nomatch(&format!("{name} must equal {want:?}")));
                    }
                }
            }
            // ["eq"|"starts-with", "$field", "value"] or
            // ["content-length-range", min, max].
            Value::Array(a) => {
                let op = a.first().and_then(Value::as_str).ok_or_else(malformed)?;
                match op {
                    "content-length-range" => {
                        let min = a.get(1).and_then(Value::as_u64).ok_or_else(malformed)?;
                        let max = a.get(2).and_then(Value::as_u64).ok_or_else(malformed)?;
                        // When the size is not known yet (a streaming upload) the
                        // range is enforced as the stream is read instead.
                        match file_size {
                            Some(size) if size < min => return Err(too_small()),
                            Some(size) if size > max => {
                                return Err(S3Error::new(
                                    Code::EntityTooLarge,
                                    "the file is larger than the policy allows",
                                ));
                            }
                            _ => {}
                        }
                    }
                    "eq" | "starts-with" => {
                        let name = a.get(1).and_then(Value::as_str).ok_or_else(malformed)?;
                        let name = name.strip_prefix('$').unwrap_or(name);
                        let want = a.get(2).and_then(Value::as_str).ok_or_else(malformed)?;
                        let got = field(name).unwrap_or("");
                        let ok = if op == "eq" {
                            got == want
                        } else {
                            got.starts_with(want)
                        };
                        if !ok {
                            return Err(nomatch(&format!("{name} does not match")));
                        }
                    }
                    _ => return Err(malformed()),
                }
            }
            _ => return Err(malformed()),
        }
    }
    Ok(())
}

/// The answer to a file below the lower bound of `content-length-range`. The
/// usual message of the code speaks of parts, which a form does not have.
#[must_use]
pub fn too_small() -> S3Error {
    S3Error::new(
        Code::EntityTooSmall,
        "the file is smaller than the policy allows",
    )
}

/// The `content-length-range` `(min, max)` of a policy, or the widest range if
/// it names none. Used to bound a streaming upload as it is read.
#[must_use]
pub fn size_range(policy_json: &[u8]) -> (u64, u64) {
    let Ok(doc) = serde_json::from_slice::<Value>(policy_json) else {
        return (0, u64::MAX);
    };
    let conds = doc.get("conditions").and_then(Value::as_array);
    for cond in conds.into_iter().flatten() {
        if let Value::Array(a) = cond
            && a.first().and_then(Value::as_str) == Some("content-length-range")
            && let (Some(min), Some(max)) = (
                a.get(1).and_then(Value::as_u64),
                a.get(2).and_then(Value::as_u64),
            )
        {
            return (min, max);
        }
    }
    (0, u64::MAX)
}

/// `2026-12-31T23:59:59.000Z` or without the fraction → Unix seconds, reusing
/// the SigV4 parser once the separators are stripped.
fn iso_to_epoch(s: &str) -> Option<i64> {
    let base = s.trim().split('.').next()?.trim_end_matches('Z');
    let compact: String = base.chars().filter(|&c| c != '-' && c != ':').collect();
    parse_timestamp(&format!("{compact}Z"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    const POLICY: &str = r#"{
        "expiration": "2027-01-01T00:00:00Z",
        "conditions": [
            {"bucket": "uploads"},
            ["starts-with", "$key", "customer-42/"],
            ["eq", "$Content-Type", "image/png"],
            ["content-length-range", 1, 1048576]
        ]
    }"#;

    #[test]
    fn accepts_a_matching_upload() {
        let f = fields(&[
            ("bucket", "uploads"),
            ("key", "customer-42/avatar.png"),
            ("content-type", "image/png"),
        ]);
        check(POLICY.as_bytes(), &f, Some(2048), 1_700_000_000).unwrap();
    }

    #[test]
    fn rejects_mismatches_and_expiry() {
        let good = fields(&[
            ("bucket", "uploads"),
            ("key", "customer-42/a.png"),
            ("content-type", "image/png"),
        ]);
        // Wrong bucket.
        let mut f = good.clone();
        f.insert("bucket".into(), "other".into());
        assert_eq!(
            check(POLICY.as_bytes(), &f, Some(10), 1_700_000_000)
                .unwrap_err()
                .code,
            Code::AccessDenied
        );
        // Key outside the allowed prefix.
        let mut f = good.clone();
        f.insert("key".into(), "someone-else/a.png".into());
        assert_eq!(
            check(POLICY.as_bytes(), &f, Some(10), 1_700_000_000)
                .unwrap_err()
                .code,
            Code::AccessDenied
        );
        // Too large.
        assert_eq!(
            check(POLICY.as_bytes(), &good, Some(2_000_000), 1_700_000_000)
                .unwrap_err()
                .code,
            Code::EntityTooLarge
        );
        // Too small.
        let e = check(POLICY.as_bytes(), &good, Some(0), 1_700_000_000).unwrap_err();
        assert_eq!(e.code, Code::EntityTooSmall);
        assert!(!e.message.contains("part"), "{}", e.message);
        // Expired.
        assert_eq!(
            check(POLICY.as_bytes(), &good, Some(10), 2_000_000_000)
                .unwrap_err()
                .code,
            Code::AccessDenied
        );
    }

    #[test]
    fn iso_dates() {
        assert_eq!(iso_to_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            iso_to_epoch("2013-05-24T00:00:00.123Z"),
            Some(1_369_353_600)
        );
        assert_eq!(iso_to_epoch("nonsense"), None);
    }
}
