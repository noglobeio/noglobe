//! Which web pages may use a bucket from a browser.

use serde::{Deserialize, Serialize};

use crate::xml::{Node, Writer, parse};
use crate::{Code, S3Error};

pub const MAX_RULES: usize = 100;
const METHODS: &[&str] = &["GET", "PUT", "POST", "DELETE", "HEAD"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CorsRule {
    pub id: String,
    /// Such as `https://example.com`; one `*` stands for any text.
    pub origins: Vec<String>,
    pub methods: Vec<String>,
    /// Request headers a page may send, with one `*` each.
    pub headers: Vec<String>,
    /// Response headers a page may read.
    pub expose: Vec<String>,
    /// How long a browser may remember the answer.
    pub max_age: Option<u32>,
}

/// `pattern` contains at most one `*`.
fn matches(pattern: &str, s: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == s,
        Some((a, b)) => s.len() >= a.len() + b.len() && s.starts_with(a) && s.ends_with(b),
    }
}

impl CorsRule {
    /// Does the rule cover a request with these headers (lower case)?
    #[must_use]
    pub fn allows(&self, origin: &str, method: &str, headers: &[String]) -> bool {
        self.origins.iter().any(|o| matches(o, origin))
            && self.methods.iter().any(|m| m == method)
            && headers.iter().all(|h| {
                let known = |p: &String| matches(&p.to_ascii_lowercase(), h);
                self.headers.iter().any(known)
            })
    }

    /// The origin to name in the answer.
    #[must_use]
    pub fn origin<'a>(&self, origin: &'a str) -> &'a str {
        if self.origins.iter().any(|o| o == "*") {
            "*"
        } else {
            origin
        }
    }
}

pub fn check(rules: &[CorsRule]) -> Result<(), S3Error> {
    let bad = |m: String| Err(S3Error::new(Code::InvalidRequest, m));
    if rules.is_empty() || rules.len() > MAX_RULES {
        return bad(format!("give 1 to {MAX_RULES} CORS rules"));
    }
    for r in rules {
        if r.origins.is_empty() || r.methods.is_empty() {
            return bad("a CORS rule needs an origin and a method".into());
        }
        if let Some(m) = r.methods.iter().find(|m| !METHODS.contains(&m.as_str())) {
            return bad(format!("{m} is not a method CORS rules can allow"));
        }
        let texts = || r.origins.iter().chain(&r.headers).chain(&r.expose);
        let printable = |t: &String| t.bytes().all(|b| b.is_ascii_graphic());
        if texts().any(|t| t.is_empty() || t.len() > 255 || !printable(t)) {
            return bad("CORS rules consist of plain text without spaces".into());
        }
        if texts().any(|t| t.matches('*').count() > 1) || r.expose.iter().any(|t| t.contains('*')) {
            return bad("origins and allowed headers can contain one *".into());
        }
        if r.id.len() > 255 {
            return bad("a rule id has at most 255 characters".into());
        }
    }
    Ok(())
}

pub fn from_xml(body: &[u8]) -> Result<Vec<CorsRule>, S3Error> {
    let doc = parse(body, "CORSConfiguration")?;
    let texts = |r: &Node, name: &'static str| -> Vec<String> {
        r.all(name).map(|n| n.text.trim().to_string()).collect()
    };
    let rule = |r: &Node| -> Result<CorsRule, S3Error> {
        let max_age = r.child("MaxAgeSeconds").map(str::parse).transpose();
        Ok(CorsRule {
            id: r.child("ID").unwrap_or("").into(),
            origins: texts(r, "AllowedOrigin"),
            methods: texts(r, "AllowedMethod"),
            headers: texts(r, "AllowedHeader"),
            expose: texts(r, "ExposeHeader"),
            max_age: max_age.map_err(|_| Code::MalformedXML)?,
        })
    };
    let rules = doc
        .all("CORSRule")
        .map(rule)
        .collect::<Result<Vec<_>, _>>()?;
    check(&rules)?;
    Ok(rules)
}

#[must_use]
pub fn to_xml(rules: &[CorsRule]) -> String {
    let mut w = Writer::new("CORSConfiguration");
    for r in rules {
        w.node("CORSRule", |w| {
            if !r.id.is_empty() {
                w.leaf("ID", &r.id);
            }
            for (name, all) in [
                ("AllowedOrigin", &r.origins),
                ("AllowedMethod", &r.methods),
                ("AllowedHeader", &r.headers),
                ("ExposeHeader", &r.expose),
            ] {
                for v in all {
                    w.leaf(name, v);
                }
            }
            if let Some(s) = r.max_age {
                w.leaf("MaxAgeSeconds", s);
            }
        });
    }
    w.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        let r = CorsRule {
            origins: vec!["https://*.example.com".into()],
            methods: vec!["PUT".into()],
            headers: vec!["x-amz-*".into(), "Content-Type".into()],
            max_age: Some(60),
            ..CorsRule::default()
        };
        check(std::slice::from_ref(&r)).unwrap();
        let h = |s: &str| vec![s.to_string()];
        assert!(r.allows("https://a.example.com", "PUT", &h("content-type")));
        assert!(r.allows("https://a.example.com", "PUT", &h("x-amz-date")));
        assert!(!r.allows("https://a.example.com", "PUT", &h("authorization")));
        assert!(!r.allows("https://a.example.com", "GET", &[]));
        assert!(!r.allows("https://example.com", "PUT", &[]));
        assert!(!r.allows("https://a.example.com.evil.net", "PUT", &[]));
        assert_eq!(
            from_xml(to_xml(std::slice::from_ref(&r)).as_bytes()).unwrap(),
            [r]
        );
        let bad = CorsRule {
            origins: vec!["*".into()],
            methods: vec!["PATCH".into()],
            ..CorsRule::default()
        };
        assert!(check(&[bad]).is_err());
    }
}
