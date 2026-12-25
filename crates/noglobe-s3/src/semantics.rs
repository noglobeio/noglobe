//! Byte ranges and conditional requests (RFC 9110, as S3 applies them).

use std::time::{Duration, SystemTime};

use crate::{Code, S3Error};

/// A satisfiable byte range: `start..start + len`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub len: u64,
}

/// Evaluate a `Range` header against an object of `size` bytes. `Ok(None)`
/// means "serve the whole object": malformed and multi-range headers are
/// ignored, as RFC 9110 permits and S3 does.
pub fn parse_range(header: &str, size: u64) -> Result<Option<ByteRange>, S3Error> {
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    let Some((a, b)) = spec.split_once('-') else {
        return Ok(None);
    };
    let num = |s: &str| {
        let ok = !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
        // Numbers beyond u64 are valid and simply past the end.
        ok.then(|| s.parse::<u64>().unwrap_or(u64::MAX))
    };
    let (start, end) = match (a.is_empty(), num(a), b.is_empty(), num(b)) {
        (true, _, _, Some(suffix)) => {
            if suffix == 0 || size == 0 {
                return Err(Code::InvalidRange.into());
            }
            (size - suffix.min(size), size)
        }
        (_, Some(s), true, _) => (s, size),
        (_, Some(s), _, Some(e)) if s <= e => (s, e.saturating_add(1).min(size)),
        _ => return Ok(None),
    };
    if start >= size {
        return Err(Code::InvalidRange.into());
    }
    Ok(Some(ByteRange {
        start,
        len: end - start,
    }))
}

/// Conditional headers of a read (or of a copy source).
#[derive(Debug, Clone, Copy, Default)]
pub struct Conditions<'a> {
    pub if_match: Option<&'a str>,
    pub if_none_match: Option<&'a str>,
    pub if_modified_since: Option<&'a str>,
    pub if_unmodified_since: Option<&'a str>,
}

/// Does an `If-Match`/`If-None-Match` list name `etag` (stored with quotes)?
#[must_use]
pub fn etag_matches(list: &str, etag: &str) -> bool {
    let bare = |s: &str| {
        let s = s.trim();
        s.strip_prefix("W/")
            .unwrap_or(s)
            .trim_matches('"')
            .to_string()
    };
    let etag = bare(etag);
    list.split(',').any(|e| e.trim() == "*" || bare(e) == etag)
}

/// Truncate to whole seconds, the resolution of HTTP dates.
fn whole(t: SystemTime) -> SystemTime {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => SystemTime::UNIX_EPOCH + Duration::from_secs(d.as_secs()),
        Err(_) => t,
    }
}

impl Conditions<'_> {
    /// Check in the order RFC 9110 §13.2.2 prescribes. Unparsable dates are
    /// ignored.
    pub fn check(&self, etag: &str, modified: SystemTime) -> Result<(), S3Error> {
        let modified = whole(modified);
        let date = |v: Option<&str>| v.and_then(|v| httpdate::parse_http_date(v).ok());
        if let Some(list) = self.if_match {
            if !etag_matches(list, etag) {
                return Err(Code::PreconditionFailed.into());
            }
        } else if date(self.if_unmodified_since).is_some_and(|d| modified > d) {
            return Err(Code::PreconditionFailed.into());
        }
        if let Some(list) = self.if_none_match {
            if etag_matches(list, etag) {
                return Err(Code::NotModified.into());
            }
        } else if date(self.if_modified_since).is_some_and(|d| modified <= d) {
            return Err(Code::NotModified.into());
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let r = |h: &str, size| parse_range(h, size).map(|r| r.map(|r| (r.start, r.len)));
        assert_eq!(r("bytes=0-0", 10).unwrap(), Some((0, 1)));
        assert_eq!(r("bytes=2-5", 10).unwrap(), Some((2, 4)));
        assert_eq!(r("bytes=5-", 10).unwrap(), Some((5, 5)));
        assert_eq!(r("bytes=5-99", 10).unwrap(), Some((5, 5)));
        assert_eq!(r("bytes=-3", 10).unwrap(), Some((7, 3)));
        assert_eq!(r("bytes=-30", 10).unwrap(), Some((0, 10)));
        assert_eq!(
            r("bytes=0-99999999999999999999", 10).unwrap(),
            Some((0, 10))
        );
        for ignored in [
            "bytes=5-2",
            "items=0-1",
            "bytes=a-b",
            "bytes=0-1,3-4",
            "bytes=-",
            "bytes=+1-2",
        ] {
            assert_eq!(r(ignored, 10).unwrap(), None, "{ignored}");
        }
        for (bad, size) in [
            ("bytes=10-", 10),
            ("bytes=-0", 10),
            ("bytes=0-", 0),
            ("bytes=-1", 0),
        ] {
            assert_eq!(r(bad, size).unwrap_err().code, Code::InvalidRange, "{bad}");
        }
    }

    #[test]
    fn conditions() {
        let t = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        let modified = t + Duration::from_millis(700);
        let (same, before) = (
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 08:49:36 GMT",
        );
        let check = |c: Conditions<'_>| c.check("\"abc\"", modified).map_err(|e| e.code);
        let d = Conditions::default();
        assert_eq!(check(d), Ok(()));
        for ok in ["\"abc\"", "abc", "*", "\"x\", \"abc\"", "W/\"abc\""] {
            assert_eq!(
                check(Conditions {
                    if_match: Some(ok),
                    ..d
                }),
                Ok(())
            );
            assert_eq!(
                check(Conditions {
                    if_none_match: Some(ok),
                    ..d
                }),
                Err(Code::NotModified)
            );
        }
        assert_eq!(
            check(Conditions {
                if_match: Some("\"x\""),
                ..d
            }),
            Err(Code::PreconditionFailed)
        );
        // Sub-second precision must not make an unchanged object "modified".
        assert_eq!(
            check(Conditions {
                if_modified_since: Some(same),
                ..d
            }),
            Err(Code::NotModified)
        );
        assert_eq!(
            check(Conditions {
                if_modified_since: Some(before),
                ..d
            }),
            Ok(())
        );
        assert_eq!(
            check(Conditions {
                if_unmodified_since: Some(same),
                ..d
            }),
            Ok(())
        );
        assert_eq!(
            check(Conditions {
                if_unmodified_since: Some(before),
                ..d
            }),
            Err(Code::PreconditionFailed)
        );
        // Entity tags take precedence over dates.
        assert_eq!(
            check(Conditions {
                if_match: Some("abc"),
                if_unmodified_since: Some(before),
                if_none_match: Some("x"),
                if_modified_since: Some(same),
            }),
            Ok(())
        );
    }
}
