//! Path, query and headers of a request that nobody has checked yet.
#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use noglobe_s3::semantics::parse_range;
use noglobe_s3::sigv4::{Auth, Credentials, Request, UNSIGNED_PAYLOAD, sign};
use noglobe_s3::uri::{self, Query, Target};

const NOW: i64 = 1_798_761_600;
const DATE: &str = "20270101T000000Z";

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    path: &'a str,
    query: &'a str,
    authorization: Option<&'a str>,
    signed: &'a str,
    /// Correct dates and scopes, so that more than the first check is reached.
    helped: bool,
    headers: Vec<(&'a str, &'a str)>,
    range: &'a str,
    size: u64,
}

fuzz_target!(|i: Input<'_>| {
    let _ = Target::parse(i.path);
    let _ = uri::copy_source(i.path);
    if let Ok(Some(r)) = parse_range(i.range, i.size) {
        assert!(r.len > 0 && r.start.checked_add(r.len).is_some_and(|end| end <= i.size));
    }
    let Ok(query) = Query::parse(i.query) else {
        return;
    };
    let mut headers: Vec<(String, String)> = i
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
        .collect();
    if let Some(a) = i.authorization {
        headers.push(("authorization".into(), a.into()));
    } else if i.helped {
        headers.push(("host".into(), "s3.example.com".into()));
        headers.push(("x-amz-date".into(), DATE.into()));
        headers.push(("x-amz-content-sha256".into(), UNSIGNED_PAYLOAD.into()));
        headers.push((
            "authorization".into(),
            format!(
                "AWS4-HMAC-SHA256 Credential=K/20270101/us-east-1/s3/aws4_request, SignedHeaders={}, Signature={}",
                i.signed,
                "0".repeat(64)
            ),
        ));
    }
    let request = Request {
        method: "GET",
        raw_path: i.path,
        query: &query,
        headers: &headers,
    };
    if let Ok(Some(auth)) = Auth::parse(&request, "us-east-1", NOW) {
        assert!(
            auth.verify(&request, b"secret").is_err(),
            "a guessed signature"
        );
    }

    // What we sign ourselves is accepted.
    if query.has("X-Amz-Signature") || query.has("X-Amz-Algorithm") || query.has("AWSAccessKeyId") {
        return;
    }
    let mut headers = vec![("host".to_string(), "s3.example.com".to_string())];
    let c = Credentials {
        access_key: "K".into(),
        secret: "secret".into(),
        region: "us-east-1".into(),
    };
    let request = Request {
        headers: &headers,
        ..request
    };
    if let Ok(more) = sign(&request, &c, UNSIGNED_PAYLOAD, NOW) {
        headers.extend(more.map(|(k, v)| (k.to_string(), v)));
        let request = Request {
            method: "GET",
            raw_path: i.path,
            query: &query,
            headers: &headers,
        };
        let auth = Auth::parse(&request, "us-east-1", NOW).unwrap().unwrap();
        assert!(auth.verify(&request, b"secret").is_ok());
        assert!(auth.verify(&request, b"another").is_err());
    }
});
