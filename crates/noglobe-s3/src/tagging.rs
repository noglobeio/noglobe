//! Tags of objects and buckets.

use noglobe_core::bucket::{TAGGING, Tags};
use noglobe_core::manifest::ObjectData;

use crate::uri::{Query, encode};
use crate::xml::{Node, Writer, parse};
use crate::{Code, S3Error};

pub const MAX_OBJECT_TAGS: usize = 10;
pub const MAX_BUCKET_TAGS: usize = 50;

fn invalid(m: impl Into<String>) -> S3Error {
    S3Error::new(Code::InvalidTag, m)
}

fn collect(all: impl Iterator<Item = (String, String)>, max: usize) -> Result<Tags, S3Error> {
    let mut tags = Tags::new();
    for (k, v) in all {
        let bad = |c: char| c.is_control();
        if k.is_empty() || k.chars().count() > 128 || k.contains(bad) {
            return Err(invalid("a tag key has 1 to 128 characters"));
        }
        if v.chars().count() > 256 || v.contains(bad) {
            return Err(invalid("a tag value has at most 256 characters"));
        }
        if k.to_ascii_lowercase().starts_with("aws:") {
            return Err(invalid("tag keys cannot begin with aws:"));
        }
        if tags.insert(k, v).is_some() {
            return Err(invalid("a tag key is used twice"));
        }
    }
    if tags.len() > max {
        return Err(invalid(format!("at most {max} tags are possible")));
    }
    Ok(tags)
}

/// Check tags that did not come in an S3 document.
pub fn check(tags: Tags, max: usize) -> Result<Tags, S3Error> {
    collect(tags.into_iter(), max)
}

/// The header `x-amz-tagging`.
pub fn from_query(s: &str) -> Result<Tags, S3Error> {
    collect(Query::parse(s)?.0.into_iter(), MAX_OBJECT_TAGS)
}

#[must_use]
pub fn to_query(tags: &Tags) -> String {
    let pair = |(k, v): (&String, &String)| {
        format!(
            "{}={}",
            encode(k.as_bytes(), false),
            encode(v.as_bytes(), false)
        )
    };
    tags.iter().map(pair).collect::<Vec<_>>().join("&")
}

/// Tags stored with an object.
#[must_use]
pub fn of(d: &ObjectData) -> Tags {
    let q = d.headers.get(TAGGING).and_then(|t| Query::parse(t).ok());
    q.unwrap_or_default().0.into_iter().collect()
}

pub(crate) fn one(n: &Node) -> Result<(String, String), S3Error> {
    let key = n.child("Key");
    let key = key.ok_or_else(|| S3Error::new(Code::MalformedXML, "a tag needs a Key"))?;
    Ok((key.into(), n.child("Value").unwrap_or("").into()))
}

pub fn from_xml(body: &[u8], max: usize) -> Result<Tags, S3Error> {
    let doc = parse(body, "Tagging")?;
    let set = doc
        .all("TagSet")
        .next()
        .ok_or_else(|| S3Error::new(Code::MalformedXML, "TagSet is missing"))?;
    from_set(set, max)
}

/// The tags in an element that holds nothing but them.
pub(crate) fn from_set(set: &Node, max: usize) -> Result<Tags, S3Error> {
    let tags = set.all("Tag").map(one).collect::<Result<Vec<_>, _>>()?;
    collect(tags.into_iter(), max)
}

#[must_use]
pub fn to_xml(tags: &Tags) -> String {
    let mut w = Writer::new("Tagging");
    w.node("TagSet", |w| {
        for (k, v) in tags {
            w.node("Tag", |w| {
                w.leaf("Key", k).leaf("Value", v);
            });
        }
    });
    w.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn tags_survive_every_form() {
        let t = from_query("a=1&b%20c=%C3%BC%26%3D&empty=").unwrap();
        assert_eq!(t["b c"], "ü&=");
        assert_eq!(from_query(&to_query(&t)).unwrap(), t);
        assert_eq!(from_xml(to_xml(&t).as_bytes(), 10).unwrap(), t);
    }

    #[test]
    fn limits() {
        assert!(from_query("a=1&a=2").is_err());
        assert!(from_query("=1").is_err());
        assert!(from_query("AWS:x=1").is_err());
        assert!(from_query(&format!("a={}", "x".repeat(257))).is_err());
        let many = |n: usize| {
            let all: Vec<_> = (0..n).map(|i| format!("k{i}=v")).collect();
            from_query(&all.join("&"))
        };
        assert!(many(10).is_ok());
        assert!(many(11).is_err());
    }
}
