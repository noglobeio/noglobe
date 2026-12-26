//! Documents for versioning, object lock and lifecycle rules.
//!
//! What a document asks for and this server does not do is refused with
//! `NotImplemented`: a rule that is stored but never carried out would be
//! worse than an error.

use noglobe_core::bucket::{
    DefaultRetention, Expiration, LifecycleRule, MAX_DAYS, NoncurrentExpiration, ObjectLock,
    Retention, RetentionMode, check_rules,
};
use noglobe_core::time::Timestamp;

use crate::sigv4::days_from_civil;
use crate::xml::{Node, Writer, parse, timestamp};
use crate::{Code, S3Error, tagging};

fn malformed(m: impl Into<String>) -> S3Error {
    S3Error::new(Code::MalformedXML, m)
}

fn unsupported(m: impl Into<String>) -> S3Error {
    S3Error::new(Code::NotImplemented, m)
}

/// ISO 8601 as S3 clients write it: `2026-12-26[T10:00:00[.000]Z]`, or with
/// an offset such as `+04:00`.
#[must_use]
pub fn parse_time(s: &str) -> Option<Timestamp> {
    let n = |s: &str, len: usize| -> Option<i64> {
        (s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let (date, time) = s.split_once('T').unwrap_or((s, "00:00:00Z"));
    let mut date = date.split('-');
    let (y, m, d) = (
        n(date.next()?, 4)?,
        n(date.next()?, 2)?,
        n(date.next()?, 2)?,
    );
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + i64::from(leap),
        _ => return None,
    };
    if date.next().is_some() || !(1..=days).contains(&d) {
        return None;
    }
    let (time, offset) = time.split_at(time.find(['Z', '+', '-'])?);
    let offset = if offset == "Z" {
        0
    } else {
        let (h, mi) = offset.get(1..)?.split_once(':')?;
        let v = n(h, 2)? * 3600 + n(mi, 2)? * 60;
        if offset.starts_with('-') { -v } else { v }
    };
    let (time, fraction) = time.split_once('.').unwrap_or((time, "0"));
    if fraction.is_empty() || fraction.len() > 9 {
        return None;
    }
    let nanos = n(fraction, fraction.len())? * 10i64.pow(9 - u32::try_from(fraction.len()).ok()?);
    let mut time = time.split(':');
    let (h, mi, sec) = (
        n(time.next()?, 2)?,
        n(time.next()?, 2)?,
        n(time.next()?, 2)?,
    );
    if time.next().is_some() || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let secs = days_from_civil(y, m, d) * 86_400 + h * 3600 + mi * 60 + sec - offset;
    secs.checked_mul(1_000_000_000)?
        .checked_add(nanos)
        .map(Timestamp)
}

/// Is versioning to be enabled (or else suspended)?
pub fn versioning(body: &[u8]) -> Result<bool, S3Error> {
    let doc = parse(body, "VersioningConfiguration")?;
    if doc.child("MfaDelete").is_some_and(|v| v != "Disabled") {
        return Err(unsupported("MFA delete is not implemented"));
    }
    match doc.child("Status") {
        Some("Enabled") => Ok(true),
        Some("Suspended") => Ok(false),
        _ => Err(malformed("Status must be Enabled or Suspended")),
    }
}

fn mode(n: &Node) -> Result<RetentionMode, S3Error> {
    n.child("Mode")
        .and_then(RetentionMode::parse)
        .ok_or_else(|| malformed("Mode must be GOVERNANCE or COMPLIANCE"))
}

pub fn object_lock(body: &[u8]) -> Result<ObjectLock, S3Error> {
    let doc = parse(body, "ObjectLockConfiguration")?;
    if doc.child("ObjectLockEnabled") != Some("Enabled") {
        return Err(malformed("ObjectLockEnabled must be Enabled"));
    }
    let Some(rule) = doc.all("Rule").next() else {
        return Ok(ObjectLock::default());
    };
    let r = rule
        .all("DefaultRetention")
        .next()
        .ok_or_else(|| malformed("Rule needs a DefaultRetention"))?;
    let (value, years) = match (r.child("Days"), r.child("Years")) {
        (Some(d), None) => (d, false),
        (None, Some(y)) => (y, true),
        _ => return Err(malformed("give either Days or Years")),
    };
    let max = if years { MAX_DAYS / 365 } else { MAX_DAYS };
    let period = value
        .parse()
        .ok()
        .filter(|n| (1..=max).contains(n))
        .ok_or_else(|| {
            S3Error::new(
                Code::InvalidArgument,
                format!("the default retention must be 1 to {max}"),
            )
        })?;
    Ok(ObjectLock {
        default: Some(DefaultRetention {
            mode: mode(r)?,
            period,
            years,
        }),
    })
}

#[must_use]
pub fn write_object_lock(l: &ObjectLock) -> String {
    let mut w = Writer::new("ObjectLockConfiguration");
    w.leaf("ObjectLockEnabled", "Enabled");
    if let Some(d) = &l.default {
        w.node("Rule", |w| {
            w.node("DefaultRetention", |w| {
                w.leaf("Mode", d.mode.as_str())
                    .leaf(if d.years { "Years" } else { "Days" }, d.period);
            });
        });
    }
    w.finish()
}

/// `None` (an empty document) removes the retention.
pub fn retention(body: &[u8]) -> Result<Option<Retention>, S3Error> {
    let doc = parse(body, "Retention")?;
    if doc.children.is_empty() {
        return Ok(None);
    }
    let until = doc
        .child("RetainUntilDate")
        .and_then(parse_time)
        .ok_or_else(|| malformed("RetainUntilDate is missing or not a date"))?;
    Ok(Some(Retention {
        mode: mode(&doc)?,
        until,
    }))
}

pub fn legal_hold(body: &[u8]) -> Result<bool, S3Error> {
    match parse(body, "LegalHold")?.child("Status") {
        Some("ON") => Ok(true),
        Some("OFF") => Ok(false),
        _ => Err(malformed("Status must be ON or OFF")),
    }
}

/// Only encryption with keys of this server is known.
pub fn encryption(body: &[u8]) -> Result<(), S3Error> {
    let doc = parse(body, "ServerSideEncryptionConfiguration")?;
    let rule = doc.all("Rule").next();
    let by_default = rule.and_then(|r| r.all("ApplyServerSideEncryptionByDefault").next());
    match by_default.and_then(|d| d.child("SSEAlgorithm")) {
        Some("AES256") => Ok(()),
        Some(a) => Err(unsupported(format!(
            "encryption with {a} is not implemented"
        ))),
        None => Err(malformed("SSEAlgorithm is missing")),
    }
}

#[must_use]
pub fn write_encryption() -> String {
    let mut w = Writer::new("ServerSideEncryptionConfiguration");
    w.node("Rule", |w| {
        w.node("ApplyServerSideEncryptionByDefault", |w| {
            w.leaf("SSEAlgorithm", "AES256");
        });
        w.leaf("BucketKeyEnabled", false);
    });
    w.finish()
}

fn number<T: std::str::FromStr>(n: &Node, name: &str) -> Result<Option<T>, S3Error> {
    n.child(name)
        .map(|v| {
            v.parse()
                .map_err(|_| malformed(format!("{name} must be a whole number")))
        })
        .transpose()
}

/// Refuse elements that are not in `known`.
fn only(n: &Node, known: &[&str]) -> Result<(), S3Error> {
    match n.children.iter().find(|c| !known.contains(&&*c.name)) {
        Some(c) => Err(unsupported(format!(
            "{} in {} of a lifecycle rule is not implemented",
            c.name, n.name
        ))),
        None => Ok(()),
    }
}

fn rule(r: &Node, id: String) -> Result<LifecycleRule, S3Error> {
    only(
        r,
        &[
            "ID",
            "Status",
            "Prefix",
            "Filter",
            "Expiration",
            "NoncurrentVersionExpiration",
            "AbortIncompleteMultipartUpload",
        ],
    )?;
    let enabled = match r.child("Status") {
        Some("Enabled") => true,
        Some("Disabled") => false,
        _ => return Err(malformed("Status must be Enabled or Disabled")),
    };
    // The conditions are in the rule (old), in Filter, or in Filter/And.
    let mut conditions = r;
    if let Some(f) = r.all("Filter").next() {
        if r.child("Prefix").is_some() {
            return Err(malformed("give either Prefix or Filter"));
        }
        conditions = f;
        let known = [
            "Prefix",
            "ObjectSizeGreaterThan",
            "ObjectSizeLessThan",
            "Tag",
            "And",
        ];
        only(f, &known)?;
        if f.children.len() > 1 {
            return Err(malformed("several conditions must be inside And"));
        }
        if let Some(and) = f.all("And").next() {
            only(and, &known[..4])?;
            conditions = and;
        }
    }
    let expiration = match r.all("Expiration").next() {
        None => None,
        Some(e) => {
            only(e, &["Days", "Date", "ExpiredObjectDeleteMarker"])?;
            let marker = e.child("ExpiredObjectDeleteMarker") == Some("true");
            Some(match (number(e, "Days")?, e.child("Date"), marker) {
                (Some(d), None, false) => Expiration::Days(d),
                (None, Some(d), false) => Expiration::Date(
                    parse_time(d).ok_or_else(|| malformed("Date is not a valid date"))?,
                ),
                (None, None, true) => Expiration::DeleteMarker,
                _ => {
                    return Err(malformed(
                        "Expiration needs one of Days, Date or ExpiredObjectDeleteMarker",
                    ));
                }
            })
        }
    };
    let noncurrent = match r.all("NoncurrentVersionExpiration").next() {
        None => None,
        Some(n) => Some(NoncurrentExpiration {
            days: number(n, "NoncurrentDays")?
                .ok_or_else(|| malformed("NoncurrentDays is missing"))?,
            keep: number(n, "NewerNoncurrentVersions")?.unwrap_or(0),
        }),
    };
    let abort_uploads = match r.all("AbortIncompleteMultipartUpload").next() {
        None => None,
        Some(a) => Some(
            number(a, "DaysAfterInitiation")?
                .ok_or_else(|| malformed("DaysAfterInitiation is missing"))?,
        ),
    };
    let rule = LifecycleRule {
        id,
        enabled,
        prefix: conditions.child("Prefix").unwrap_or("").to_string(),
        larger_than: number(conditions, "ObjectSizeGreaterThan")?,
        smaller_than: number(conditions, "ObjectSizeLessThan")?,
        expiration,
        noncurrent,
        abort_uploads,
        tags: {
            let all = conditions.all("Tag").map(tagging::one);
            let all = all.collect::<Result<Vec<_>, _>>()?;
            let n = all.len();
            let tags = tagging::check(all.into_iter().collect(), tagging::MAX_OBJECT_TAGS)?;
            if tags.len() < n {
                return Err(malformed("a tag key is used twice"));
            }
            tags
        },
    };
    // An upload has no size yet, so the rule could not be followed.
    if rule.abort_uploads.is_some()
        && (rule.larger_than.or(rule.smaller_than).is_some() || !rule.tags.is_empty())
    {
        return Err(S3Error::new(
            Code::InvalidRequest,
            "AbortIncompleteMultipartUpload cannot be combined with object sizes or tags",
        ));
    }
    Ok(rule)
}

pub fn lifecycle(body: &[u8]) -> Result<Vec<LifecycleRule>, S3Error> {
    let doc = parse(body, "LifecycleConfiguration")?;
    let given = |r: &Node| r.child("ID").filter(|i| !i.is_empty()).map(str::to_string);
    let taken: Vec<_> = doc.all("Rule").filter_map(given).collect();
    let mut free = (1..)
        .map(|i| format!("rule-{i}"))
        .filter(|i| !taken.contains(i));
    let mut rules = Vec::new();
    for r in doc.all("Rule") {
        let Some(id) = given(r).or_else(|| free.next()) else {
            continue;
        };
        rules.push(rule(r, id)?);
    }
    check_rules(&rules).map_err(|e| S3Error::new(Code::InvalidArgument, e.to_string()))?;
    Ok(rules)
}

#[must_use]
pub fn write_lifecycle(rules: &[LifecycleRule]) -> String {
    let mut w = Writer::new("LifecycleConfiguration");
    for r in rules {
        w.node("Rule", |w| {
            w.leaf("ID", &r.id);
            w.node("Filter", |w| {
                let sizes = [
                    ("ObjectSizeGreaterThan", r.larger_than),
                    ("ObjectSizeLessThan", r.smaller_than),
                ];
                let given = sizes.iter().filter(|(_, v)| v.is_some()).count() + r.tags.len();
                let conditions = |w: &mut Writer| {
                    if !r.prefix.is_empty() || given == 0 {
                        w.leaf("Prefix", &r.prefix);
                    }
                    for (k, v) in &r.tags {
                        w.node("Tag", |w| {
                            w.leaf("Key", k).leaf("Value", v);
                        });
                    }
                    for (name, v) in sizes {
                        if let Some(v) = v {
                            w.leaf(name, v);
                        }
                    }
                };
                if given + usize::from(!r.prefix.is_empty()) > 1 {
                    w.node("And", conditions);
                } else {
                    conditions(w);
                }
            });
            w.leaf("Status", if r.enabled { "Enabled" } else { "Disabled" });
            if let Some(e) = &r.expiration {
                w.node("Expiration", |w| {
                    match e {
                        Expiration::Days(d) => w.leaf("Days", d),
                        Expiration::Date(t) => w.leaf("Date", timestamp(t.0)),
                        Expiration::DeleteMarker => w.leaf("ExpiredObjectDeleteMarker", true),
                    };
                });
            }
            if let Some(n) = &r.noncurrent {
                w.node("NoncurrentVersionExpiration", |w| {
                    w.leaf("NoncurrentDays", n.days);
                    if n.keep > 0 {
                        w.leaf("NewerNoncurrentVersions", n.keep);
                    }
                });
            }
            if let Some(d) = r.abort_uploads {
                w.node("AbortIncompleteMultipartUpload", |w| {
                    w.leaf("DaysAfterInitiation", d);
                });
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
    fn times() {
        let t = |s: &str| parse_time(s).map(|t| t.0);
        let day = 1_798_243_200_000_000_000;
        assert_eq!(timestamp(day), "2026-12-26T00:00:00.000Z");
        for s in [
            "2026-12-26",
            "2026-12-26T00:00:00Z",
            "2026-12-26T00:00:00.000Z",
            "2026-12-26T04:00:00+04:00",
            "2026-12-25T23:30:00-00:30",
        ] {
            assert_eq!(t(s), Some(day), "{s}");
        }
        assert_eq!(t("2026-12-26T00:00:00.25Z"), Some(day + 250_000_000));
        assert!(t("2028-02-29").is_some());
        for s in [
            "",
            "2026",
            "2026-02-29",
            "2026-13-01",
            "2026-12-26T00:00:00",
            "2026-12-26T25:00:00Z",
            "2026-12-26T00:00:00.Z",
            "2026-12-26T00:00:00+",
            "9999-12-31",
            "2026-12-26T00:00:00é",
        ] {
            assert_eq!(t(s), None, "{s}");
        }
    }

    #[test]
    fn versioning_and_locks() {
        let v = |s: &str| {
            versioning(format!("<VersioningConfiguration>{s}</VersioningConfiguration>").as_bytes())
        };
        assert!(v("<Status>Enabled</Status>").unwrap());
        assert!(!v("<Status>Suspended</Status>").unwrap());
        assert!(v("").is_err());
        let mfa = v("<Status>Enabled</Status><MfaDelete>Enabled</MfaDelete>");
        assert_eq!(mfa.unwrap_err().code, Code::NotImplemented);

        for (period, years) in [(30, false), (7, true)] {
            let l = ObjectLock {
                default: Some(DefaultRetention {
                    mode: RetentionMode::Compliance,
                    period,
                    years,
                }),
            };
            assert_eq!(object_lock(write_object_lock(&l).as_bytes()).unwrap(), l);
        }
        let l = ObjectLock::default();
        assert_eq!(object_lock(write_object_lock(&l).as_bytes()).unwrap(), l);
        assert!(object_lock(b"<ObjectLockConfiguration/>").is_err());

        assert_eq!(retention(b"<Retention/>").unwrap(), None);
        let r = b"<Retention><Mode>GOVERNANCE</Mode><RetainUntilDate>1970-01-01T00:00:01Z</RetainUntilDate></Retention>";
        assert_eq!(retention(r).unwrap().unwrap().until.0, 1_000_000_000);
        assert!(retention(b"<Retention><Mode>GOVERNANCE</Mode></Retention>").is_err());
        assert!(legal_hold(b"<LegalHold><Status>ON</Status></LegalHold>").unwrap());
        assert!(legal_hold(b"<LegalHold/>").is_err());

        encryption(write_encryption().as_bytes()).unwrap();
        let kms = write_encryption().replace("AES256", "aws:kms");
        let e = encryption(kms.as_bytes()).unwrap_err();
        assert_eq!(e.code, Code::NotImplemented);
        assert!(encryption(b"<ServerSideEncryptionConfiguration/>").is_err());
    }

    #[test]
    fn lifecycle_documents() {
        let doc = |r: &str| {
            let d = format!("<LifecycleConfiguration>{r}</LifecycleConfiguration>");
            lifecycle(d.as_bytes())
        };
        let on = "<Status>Enabled</Status>";
        let days = "<Expiration><Days>3</Days></Expiration>";
        let rules = doc(&format!(
            "<Rule><ID>rule-1</ID><Filter><Prefix>logs/</Prefix></Filter>{on}{days}</Rule>\
             <Rule><Filter><And><Prefix>a</Prefix><ObjectSizeGreaterThan>5</ObjectSizeGreaterThan></And></Filter>{on}\
             <Expiration><ExpiredObjectDeleteMarker>true</ExpiredObjectDeleteMarker></Expiration></Rule>\
             <Rule><Prefix></Prefix><Status>Disabled</Status><NoncurrentVersionExpiration><NoncurrentDays>9</NoncurrentDays>\
             <NewerNoncurrentVersions>2</NewerNoncurrentVersions></NoncurrentVersionExpiration>\
             <AbortIncompleteMultipartUpload><DaysAfterInitiation>1</DaysAfterInitiation></AbortIncompleteMultipartUpload></Rule>\
             <Rule><Filter><ObjectSizeLessThan>9</ObjectSizeLessThan></Filter>{on}<Expiration><Date>2030-01-01</Date></Expiration></Rule>"
        ))
        .unwrap();
        let ids: Vec<_> = rules.iter().map(|r| &*r.id).collect();
        assert_eq!(ids, ["rule-1", "rule-2", "rule-3", "rule-4"]);
        assert_eq!(rules[1].larger_than, Some(5));
        assert!(!rules[2].enabled);
        // What is written can be read again.
        let again = lifecycle(write_lifecycle(&rules).as_bytes()).unwrap();
        assert_eq!(again, rules);

        let code = |r: String| doc(&r).unwrap_err().code;
        let rule = |r: &str| format!("<Rule>{on}{r}</Rule>");
        assert_eq!(code(String::new()), Code::InvalidArgument);
        assert_eq!(code(rule("")), Code::InvalidArgument);
        assert_eq!(code(format!("<Rule>{days}</Rule>")), Code::MalformedXML);
        for r in [
            "<Transition><Days>3</Days></Transition>",
            "<NoncurrentVersionTransition><NoncurrentDays>3</NoncurrentDays></NoncurrentVersionTransition>",
        ] {
            assert_eq!(code(rule(&format!("{r}{days}"))), Code::NotImplemented);
        }
        // Rules by tag, alone and together with a prefix.
        let tag = "<Tag><Key>a</Key><Value>b</Value></Tag>";
        for f in [
            tag.to_string(),
            format!("<And><Prefix>p</Prefix>{tag}</And>"),
        ] {
            let rules = doc(&rule(&format!("<Filter>{f}</Filter>{days}"))).unwrap();
            assert_eq!(rules[0].tags.get("a").map(String::as_str), Some("b"));
            let again = lifecycle(write_lifecycle(&rules).as_bytes()).unwrap();
            assert_eq!(again, rules);
        }
        // A tag without a key must not turn into a rule for everything.
        assert!(
            doc(&rule(&format!(
                "<Filter><And><Prefix>a</Prefix><Tag/></And></Filter>{days}"
            )))
            .is_err()
        );
        for r in [
            "<Expiration/>",
            "<Expiration><Days>-1</Days></Expiration>",
            "<Expiration><Days>1</Days><Date>2030-01-01</Date></Expiration>",
        ] {
            assert_eq!(code(rule(r)), Code::MalformedXML);
        }
    }
}
