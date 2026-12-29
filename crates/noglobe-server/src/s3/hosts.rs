//! Virtual-hosted addresses: `https://BUCKET.s3.example.com/KEY`.
//!
//! For the names in `s3.domains`, the bucket is put in front of the path before
//! anything else looks at the request, so every operation sees path style. On
//! such a host everything belongs to the bucket, also keys that begin with
//! [`RESERVED_PREFIX`](super::RESERVED_PREFIX): the console is not there.

use axum::extract::Request;
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, HeaderValue, Uri, header};
use noglobe_core::name::BucketName;

/// Host name of a request without its port.
fn host<'a>(headers: &'a HeaderMap, target: &'a Uri) -> Option<&'a str> {
    let h = match headers.get(header::HOST) {
        Some(h) => h.to_str().ok()?,
        // HTTP/2 carries the host in the request target.
        None => target.authority()?.as_str(),
    };
    let name = h.rsplit_once(':').map_or(h, |(name, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            name
        } else {
            h
        }
    });
    Some(name.strip_suffix('.').unwrap_or(name))
}

/// `name` without `.domain` at its end, whatever the case.
pub(crate) fn below<'a>(name: &'a str, domain: &str) -> Option<&'a str> {
    let at = name.len().checked_sub(domain.len() + 1)?;
    let (label, rest) = (name.get(..at)?, name.get(at..)?);
    let ours = rest.strip_prefix('.')?.eq_ignore_ascii_case(domain);
    (ours && !label.is_empty()).then_some(label)
}

/// The bucket that the host of this request names.
fn bucket(domains: &[String], headers: &HeaderMap, target: &Uri) -> Option<String> {
    if domains.is_empty() {
        return None;
    }
    let name = host(headers, target)?;
    // The name of one domain can be below another one.
    if domains.iter().any(|d| d.eq_ignore_ascii_case(name)) {
        return None;
    }
    let label = domains
        .iter()
        .filter_map(|d| below(name, d))
        .min_by_key(|l| l.len())?;
    let label = label.to_ascii_lowercase();
    // Something else, such as our reserved prefix, must not become a path. This
    // is no bucket name either, and refused as one.
    Some(BucketName::new(&label).map_or_else(|_| "-".into(), |_| label))
}

/// Address of an object, or of a bucket if there is no key, on the host that
/// this request came to. `key` is encoded.
pub(super) fn address(
    domains: &[String],
    headers: &HeaderMap,
    b: &BucketName,
    key: &str,
) -> String {
    let here = bucket(domains, headers, &Uri::default()).is_some();
    match (here, key) {
        (true, _) => format!("/{key}"),
        (false, "") => format!("/{b}"),
        (false, _) => format!("/{b}/{key}"),
    }
}

/// Put the bucket of the host in front of the path.
pub(super) fn to_path_style(domains: &[String], mut req: Request) -> Request {
    let Some(b) = bucket(domains, req.headers(), req.uri()) else {
        return req;
    };
    let old = req.uri().path_and_query().map_or("/", PathAndQuery::as_str);
    let new = match old.strip_prefix('/') {
        Some(rest) => format!("/{b}/{rest}"),
        // `OPTIONS *`
        None => return req,
    };
    if !req.headers().contains_key(header::HOST)
        && let Some(a) = req.uri().authority()
        && let Ok(v) = HeaderValue::from_str(a.as_str())
    {
        req.headers_mut().insert(header::HOST, v);
    }
    let mut parts = req.uri().clone().into_parts();
    if let Ok(p) = PathAndQuery::try_from(new) {
        parts.path_and_query = Some(p);
        if let Ok(uri) = Uri::from_parts(parts) {
            *req.uri_mut() = uri;
        }
    }
    req
}

/// The path that the client sent and signed.
pub(super) fn sent_path<'a>(domains: &[String], headers: &HeaderMap, target: &'a Uri) -> &'a str {
    let path = target.path();
    bucket(domains, headers, target)
        .and_then(|b| path.strip_prefix('/')?.strip_prefix(b.as_str()))
        .unwrap_or(path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn go(host: &str, target: &str) -> (String, String) {
        let domains = ["s3.example.com".to_string(), "eu.s3.example.com".into()];
        let r = Request::builder().uri(target).header("host", host);
        let r = to_path_style(&domains, r.body(Body::empty()).unwrap());
        let sent = sent_path(&domains, r.headers(), r.uri()).to_string();
        (r.uri().to_string(), sent)
    }

    #[test]
    fn the_host_names_the_bucket() {
        for (host, target, path, sent) in [
            (
                "app.s3.example.com",
                "/a%20b?x=1",
                "/app/a%20b?x=1",
                "/a%20b",
            ),
            ("app.s3.example.com:9000", "/", "/app/", "/"),
            ("App.S3.Example.com.", "/k", "/app/k", "/k"),
            ("a.b.s3.example.com", "/k", "/a.b/k", "/k"),
            ("app.eu.s3.example.com", "/k", "/app/k", "/k"),
            // The key may look like the bucket, or like an address of ours.
            ("app.s3.example.com", "/app/app", "/app/app/app", "/app/app"),
            ("app.s3.example.com", "//k", "/app//k", "//k"),
            // No bucket names, so they must not reach anything.
            (
                "_noglobe.s3.example.com",
                "/console/",
                "/-/console/",
                "/console/",
            ),
            ("x.s3.example.com", "/k", "/-/k", "/k"),
            (
                "app.s3.example.com",
                "/_noglobe/v1",
                "/app/_noglobe/v1",
                "/_noglobe/v1",
            ),
        ] {
            assert_eq!(
                go(host, target),
                (path.into(), sent.into()),
                "{host} {target}"
            );
        }
    }

    #[test]
    fn other_hosts_stay_as_they_are() {
        for host in [
            "s3.example.com",
            "eu.s3.example.com:9000",
            ".s3.example.com",
            "xs3.example.com",
            "example.com",
            "s3.example.com.evil.test",
            "127.0.0.1:9000",
            "[::1]:9000",
            "",
        ] {
            assert_eq!(
                go(host, "/app/k"),
                ("/app/k".into(), "/app/k".into()),
                "{host}"
            );
        }
    }
}
