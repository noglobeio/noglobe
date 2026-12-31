//! XML: a small writer for responses and strict parsers for the few request
//! documents S3 defines. DTDs are refused, so entity expansion cannot happen.

use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use quick_xml::events::Event;

use noglobe_core::bucket::Tags;

use crate::tagging::{self, MAX_BUCKET_TAGS};
use crate::{Code, S3Error, checksum};

pub const NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";
const MAX_DEPTH: usize = 8;

/// Escape character data. Control characters, which XML 1.0 cannot carry
/// literally, are written as references like S3 does.
#[must_use]
pub fn escape(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => {
                let _ = write!(out, "&#x{:x};", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// Builds a response document.
#[derive(Debug)]
pub struct Writer {
    out: String,
    open: Vec<&'static str>,
}

impl Writer {
    #[must_use]
    pub fn new(root: &'static str) -> Self {
        Self {
            out: format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root} xmlns=\"{NAMESPACE}\">"
            ),
            open: vec![root],
        }
    }
    pub fn leaf(&mut self, name: &str, value: impl std::fmt::Display) -> &mut Self {
        let value = escape(&value.to_string());
        self.out.push_str(&format!("<{name}>{value}</{name}>"));
        self
    }
    /// A nested element filled in by `f`.
    pub fn node(&mut self, name: &'static str, f: impl FnOnce(&mut Self)) -> &mut Self {
        self.out.push_str(&format!("<{name}>"));
        self.open.push(name);
        f(self);
        self.open.pop();
        self.out.push_str(&format!("</{name}>"));
        self
    }
    #[must_use]
    pub fn finish(mut self) -> String {
        while let Some(n) = self.open.pop() {
            self.out.push_str(&format!("</{n}>"));
        }
        self.out
    }
}

/// `2026-12-26T10:00:00.000Z` from nanoseconds since the epoch.
#[must_use]
pub fn timestamp(nanos: i64) -> String {
    let (y, m, d, h, mi, s) = crate::sigv4::civil(nanos.div_euclid(1_000_000_000));
    let ms = nanos.rem_euclid(1_000_000_000) / 1_000_000;
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

#[derive(Debug, Default)]
pub(crate) struct Node {
    pub(crate) name: String,
    pub text: String,
    pub(crate) children: Vec<Node>,
}

impl Node {
    pub(crate) fn child(&self, name: &str) -> Option<&str> {
        self.children
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.text.trim())
    }
    pub(crate) fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
}

pub(crate) fn parse(body: &[u8], root: &str) -> Result<Node, S3Error> {
    let bad = || S3Error::from(Code::MalformedXML);
    let text = std::str::from_utf8(body).map_err(|_| bad())?;
    // Not even a reference can stand for it, so nothing could show it again.
    if text.contains('\0') {
        return Err(bad());
    }
    let mut reader = quick_xml::Reader::from_str(text);
    let mut stack = vec![Node::default()];
    loop {
        match reader.read_event().map_err(|_| bad())? {
            Event::Start(e) => {
                if stack.len() > MAX_DEPTH {
                    return Err(bad());
                }
                stack.push(Node {
                    name: e.local_name().into_inner().to_string(),
                    ..Node::default()
                });
            }
            Event::Empty(e) => {
                let node = Node {
                    name: e.local_name().into_inner().to_string(),
                    ..Node::default()
                };
                stack.last_mut().ok_or_else(bad)?.children.push(node);
            }
            Event::End(_) => {
                let node = stack.pop().ok_or_else(bad)?;
                stack.last_mut().ok_or_else(bad)?.children.push(node);
            }
            Event::Text(t) => {
                let t = t.xml10_content();
                stack.last_mut().ok_or_else(bad)?.text.push_str(&t);
            }
            Event::CData(t) => {
                let t = t.xml10_content();
                stack.last_mut().ok_or_else(bad)?.text.push_str(&t);
            }
            Event::GeneralRef(r) => {
                let raw = format!("&{};", r.into_inner());
                let c = quick_xml::escape::unescape(&raw).map_err(|_| bad())?;
                stack.last_mut().ok_or_else(bad)?.text.push_str(&c);
            }
            Event::DocType(_) => return Err(bad()),
            Event::Decl(_) | Event::Comment(_) | Event::PI(_) => {}
            Event::Eof => break,
        }
    }
    let mut top = stack.pop().ok_or_else(bad)?;
    if !stack.is_empty() || top.children.len() != 1 || top.children[0].name != root {
        return Err(bad());
    }
    Ok(top.children.remove(0))
}

/// One `<Part>` of a CompleteMultipartUpload request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPart {
    pub number: u32,
    pub md5: Checksum,
    pub checksum: Option<Checksum>,
}

pub fn complete_multipart(body: &[u8]) -> Result<Vec<ListedPart>, S3Error> {
    let doc = parse(body, "CompleteMultipartUpload")?;
    let mut parts: Vec<ListedPart> = Vec::new();
    for p in doc.all("Part") {
        let number = p
            .child("PartNumber")
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|n| (1..=10_000).contains(n))
            .ok_or(Code::MalformedXML)?;
        let etag = p.child("ETag").ok_or(Code::MalformedXML)?;
        // An ETag that is not an MD5 cannot belong to any part.
        let md5 = data_encoding::HEXLOWER_PERMISSIVE
            .decode(etag.trim_matches('"').as_bytes())
            .ok()
            .and_then(|d| Checksum::new(ChecksumAlgorithm::Md5, d).ok())
            .ok_or(Code::InvalidPart)?;
        let mut sum = None;
        for a in checksum::S3_ALGORITHMS {
            if let Some(v) = checksum::xml_name(a).and_then(|n| p.child(n)) {
                sum = Some(checksum::parse_base64(a, v)?);
            }
        }
        if parts.last().is_some_and(|l| l.number >= number) {
            return Err(Code::InvalidPartOrder.into());
        }
        parts.push(ListedPart {
            number,
            md5,
            checksum: sum,
        });
    }
    if parts.is_empty() || parts.len() > 10_000 {
        return Err(Code::MalformedXML.into());
    }
    Ok(parts)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteRequest {
    pub quiet: bool,
    /// Keys, and versions if given, exactly as sent; validated one by one by
    /// the caller.
    pub objects: Vec<(String, Option<String>)>,
}

pub fn delete_objects(body: &[u8]) -> Result<DeleteRequest, S3Error> {
    let doc = parse(body, "Delete")?;
    let mut objects = Vec::new();
    for o in doc.all("Object") {
        let version = o.child("VersionId").filter(|v| !v.is_empty());
        // Not trimmed: whitespace is significant in keys.
        let key = o.all("Key").next().ok_or(Code::MalformedXML)?;
        objects.push((key.text.clone(), version.map(str::to_string)));
    }
    if objects.is_empty() || objects.len() > 1000 {
        return Err(Code::MalformedXML.into());
    }
    Ok(DeleteRequest {
        quiet: doc.child("Quiet") == Some("true"),
        objects,
    })
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NewBucket {
    /// The `LocationConstraint`, if any.
    pub region: Option<String>,
    pub tags: Tags,
}

/// The body of a CreateBucket request, which may be empty.
pub fn create_bucket(body: &[u8]) -> Result<NewBucket, S3Error> {
    if body.is_empty() {
        return Ok(NewBucket::default());
    }
    let doc = parse(body, "CreateBucketConfiguration")?;
    let region = doc.child("LocationConstraint").filter(|l| !l.is_empty());
    Ok(NewBucket {
        region: region.map(str::to_string),
        tags: match doc.all("Tags").next() {
            Some(set) => tagging::from_set(set, MAX_BUCKET_TAGS)?,
            None => Tags::new(),
        },
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn writer_escapes_and_nests() {
        let mut w = Writer::new("R");
        w.leaf("K", "a<b>&\r\u{1}").node("N", |w| {
            w.leaf("X", 1);
        });
        let s = w.finish();
        assert!(
            s.ends_with("<K>a&lt;b&gt;&amp;&#xd;&#x1;</K><N><X>1</X></N></R>"),
            "{s}"
        );
        assert_eq!(
            timestamp(1_369_353_600_123_000_000),
            "2013-05-24T00:00:00.123Z"
        );
    }

    #[test]
    fn delete_documents() {
        let d = delete_objects(
            br#"<?xml version="1.0"?><Delete xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Quiet>true</Quiet><Object><Key>a &amp; b&#x20;</Key></Object><Object><Key><![CDATA[<c>]]></Key></Object></Delete>"#,
        )
        .unwrap();
        assert!(d.quiet);
        assert_eq!(
            d.objects,
            [("a & b ".to_string(), None), ("<c>".to_string(), None)]
        );
        for bad in [
            "",
            "<Delete/>",
            "<Delete><Object/></Delete>",
            "<Delete><Object><Key>a</Key></Object>",
            "<Other><Object><Key>a</Key></Object></Other>",
            "<!DOCTYPE x [<!ENTITY a \"b\">]><Delete><Object><Key>&a;</Key></Object></Delete>",
            "<Delete><Object><Key>&unknown;</Key></Object></Delete>",
        ] {
            assert_eq!(
                delete_objects(bad.as_bytes()).unwrap_err().code,
                Code::MalformedXML,
                "{bad}"
            );
        }
        let deep = "<a>".repeat(100);
        assert!(delete_objects(deep.as_bytes()).is_err());
        let many = format!(
            "<Delete>{}</Delete>",
            "<Object><Key>k</Key></Object>".repeat(1001)
        );
        assert!(delete_objects(many.as_bytes()).is_err());
        let version = b"<Delete><Object><Key>a</Key><VersionId>7</VersionId></Object></Delete>";
        assert_eq!(
            delete_objects(version).unwrap().objects,
            [("a".to_string(), Some("7".to_string()))]
        );
    }

    #[test]
    fn complete_documents() {
        let part = |n: &str, etag: &str| {
            format!("<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>")
        };
        let doc = |p: &str| format!("<CompleteMultipartUpload>{p}</CompleteMultipartUpload>");
        let e = "&quot;25f9e794323b453885f5181f1b624d0b&quot;";
        let ok = complete_multipart(doc(&(part("1", e) + &part("3", e))).as_bytes()).unwrap();
        assert_eq!(ok.iter().map(|p| p.number).collect::<Vec<_>>(), [1, 3]);
        let code = |p: String| complete_multipart(doc(&p).as_bytes()).unwrap_err().code;
        assert_eq!(code(part("2", e) + &part("1", e)), Code::InvalidPartOrder);
        assert_eq!(code(part("1", e) + &part("1", e)), Code::InvalidPartOrder);
        assert_eq!(code(part("1", "nope")), Code::InvalidPart);
        for p in [part("0", e), part("10001", e), part("x", e), String::new()] {
            assert_eq!(code(p), Code::MalformedXML);
        }
    }

    #[test]
    fn create_bucket_documents() {
        assert_eq!(create_bucket(b"").unwrap(), NewBucket::default());
        let d = b"<CreateBucketConfiguration><LocationConstraint>eu-west-1</LocationConstraint></CreateBucketConfiguration>";
        assert_eq!(
            create_bucket(d).unwrap().region.as_deref(),
            Some("eu-west-1")
        );
        assert!(create_bucket(b"junk").is_err());
        let d = b"<CreateBucketConfiguration>\0</CreateBucketConfiguration>";
        assert!(create_bucket(d).is_err());
    }
}
