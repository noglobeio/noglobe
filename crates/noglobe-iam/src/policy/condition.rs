//! Condition operators and keys.
//!
//! Semantics (as in AWS): within one operator block every key must match;
//! within one key, any request value matching any policy value matches.
//! A missing key never satisfies a positive operator and always satisfies a
//! negated one (`...Not...`, `NotIpAddress`). `Null` tests key presence.

use std::net::IpAddr;

use ipnet::IpNet;

use super::glob;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    StringEquals,
    StringNotEquals,
    StringEqualsIgnoreCase,
    StringNotEqualsIgnoreCase,
    StringLike,
    StringNotLike,
    NumericEquals,
    NumericNotEquals,
    NumericLessThan,
    NumericLessThanEquals,
    NumericGreaterThan,
    NumericGreaterThanEquals,
    DateEquals,
    DateNotEquals,
    DateLessThan,
    DateLessThanEquals,
    DateGreaterThan,
    DateGreaterThanEquals,
    Bool,
    IpAddress,
    NotIpAddress,
    Null,
}

const OPERATORS: &[(&str, Operator)] = &[
    ("StringEquals", Operator::StringEquals),
    ("StringNotEquals", Operator::StringNotEquals),
    ("StringEqualsIgnoreCase", Operator::StringEqualsIgnoreCase),
    (
        "StringNotEqualsIgnoreCase",
        Operator::StringNotEqualsIgnoreCase,
    ),
    ("StringLike", Operator::StringLike),
    ("StringNotLike", Operator::StringNotLike),
    ("NumericEquals", Operator::NumericEquals),
    ("NumericNotEquals", Operator::NumericNotEquals),
    ("NumericLessThan", Operator::NumericLessThan),
    ("NumericLessThanEquals", Operator::NumericLessThanEquals),
    ("NumericGreaterThan", Operator::NumericGreaterThan),
    (
        "NumericGreaterThanEquals",
        Operator::NumericGreaterThanEquals,
    ),
    ("DateEquals", Operator::DateEquals),
    ("DateNotEquals", Operator::DateNotEquals),
    ("DateLessThan", Operator::DateLessThan),
    ("DateLessThanEquals", Operator::DateLessThanEquals),
    ("DateGreaterThan", Operator::DateGreaterThan),
    ("DateGreaterThanEquals", Operator::DateGreaterThanEquals),
    ("Bool", Operator::Bool),
    ("IpAddress", Operator::IpAddress),
    ("NotIpAddress", Operator::NotIpAddress),
    ("Null", Operator::Null),
];

/// Condition keys the server supplies, in display case (matched ignoring case).
/// Those with a slash at the end are followed by the key of a tag.
pub const KEYS: &[&str] = &[
    "aws:CurrentTime",
    "aws:EpochTime",
    "aws:MultiFactorAuthPresent",
    "aws:Referer",
    "aws:SecureTransport",
    "aws:SourceIp",
    "aws:UserAgent",
    "aws:username",
    "s3:delimiter",
    "s3:ExistingObjectTag/",
    "s3:max-keys",
    "s3:prefix",
    "s3:RequestObjectTag/",
    "s3:RequestObjectTagKeys",
    "s3:VersionId",
    "s3:x-amz-server-side-encryption",
];

/// Names of all supported operators, for editors.
pub fn operator_names() -> impl Iterator<Item = &'static str> {
    OPERATORS.iter().map(|(n, _)| *n)
}

impl Operator {
    pub fn parse(name: &str) -> Result<Self, String> {
        if name.ends_with("IfExists") {
            return Err(format!(
                "condition operator {name:?}: ...IfExists is not supported"
            ));
        }
        OPERATORS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, o)| *o)
            .ok_or_else(|| format!("unknown condition operator {name:?}"))
    }

    fn negated(self) -> bool {
        matches!(
            self,
            Self::StringNotEquals
                | Self::StringNotEqualsIgnoreCase
                | Self::StringNotLike
                | Self::NumericNotEquals
                | Self::DateNotEquals
                | Self::NotIpAddress
        )
    }
}

/// One `operator: { key: values }` entry, after validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub operator: Operator,
    /// Lower case.
    pub key: String,
    pub values: Vec<String>,
}

impl Condition {
    /// Validate key and value formats for the operator.
    pub fn new(operator: Operator, key: &str, values: Vec<String>) -> Result<Self, String> {
        let lkey = key.to_ascii_lowercase();
        let known = |k: &&str| {
            let named = key
                .get(..k.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(k));
            named && (key.len() > k.len()) == k.ends_with('/')
        };
        if !KEYS.iter().any(known) {
            return Err(format!("unknown condition key {key:?}"));
        }
        if values.is_empty() {
            return Err(format!("condition key {key:?} has no values"));
        }
        for v in &values {
            glob::check_variables(v)?;
            let ok = match operator {
                Operator::Bool | Operator::Null => matches!(v.as_str(), "true" | "false"),
                Operator::IpAddress | Operator::NotIpAddress => parse_net(v).is_some(),
                Operator::NumericEquals
                | Operator::NumericNotEquals
                | Operator::NumericLessThan
                | Operator::NumericLessThanEquals
                | Operator::NumericGreaterThan
                | Operator::NumericGreaterThanEquals => v.parse::<f64>().is_ok_and(f64::is_finite),
                Operator::DateEquals
                | Operator::DateNotEquals
                | Operator::DateLessThan
                | Operator::DateLessThanEquals
                | Operator::DateGreaterThan
                | Operator::DateGreaterThanEquals => parse_date(v).is_some(),
                _ => true,
            };
            if !ok {
                return Err(format!("invalid value {v:?} for {operator:?} on {key:?}"));
            }
        }
        Ok(Self {
            operator,
            key: lkey,
            values,
        })
    }

    /// Evaluate against the request's values for this key.
    pub fn eval(&self, request: Option<&[String]>, var: &dyn Fn(&str) -> Option<String>) -> bool {
        if self.operator == Operator::Null {
            let want_absent = self.values.iter().any(|v| v == "true");
            return request.is_none_or(<[String]>::is_empty) == want_absent;
        }
        let Some(req) = request.filter(|r| !r.is_empty()) else {
            return self.operator.negated();
        };
        let any = req
            .iter()
            .any(|r| self.values.iter().any(|p| self.positive_match(p, r, var)));
        if self.operator.negated() { !any } else { any }
    }

    fn positive_match(
        &self,
        policy: &str,
        req: &str,
        var: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        // Variables are substituted literally; an unresolvable variable never matches.
        let Some(toks) = glob::compile(policy, var) else {
            return false;
        };
        let literal: String = toks
            .iter()
            .map(|t| match t {
                glob::Tok::Lit(c) => *c,
                glob::Tok::Star => '*',
                glob::Tok::One => '?',
            })
            .collect();
        use Operator::*;
        match self.operator {
            StringEquals | StringNotEquals => literal == req,
            StringEqualsIgnoreCase | StringNotEqualsIgnoreCase => {
                literal.to_lowercase() == req.to_lowercase()
            }
            StringLike | StringNotLike => glob::matches(&toks, req, false),
            Bool => literal.eq_ignore_ascii_case(req),
            IpAddress | NotIpAddress => match (parse_net(&literal), req.parse::<IpAddr>()) {
                (Some(net), Ok(ip)) => net.contains(&ip),
                _ => false,
            },
            NumericEquals
            | NumericNotEquals
            | NumericLessThan
            | NumericLessThanEquals
            | NumericGreaterThan
            | NumericGreaterThanEquals => match (req.parse::<f64>(), literal.parse::<f64>()) {
                (Ok(r), Ok(p)) => cmp(self.operator, r.partial_cmp(&p)),
                _ => false,
            },
            DateEquals
            | DateNotEquals
            | DateLessThan
            | DateLessThanEquals
            | DateGreaterThan
            | DateGreaterThanEquals => match (parse_date(req), parse_date(&literal)) {
                (Some(r), Some(p)) => cmp(self.operator, Some(r.cmp(&p))),
                _ => false,
            },
            Null => false,
        }
    }
}

fn cmp(op: Operator, o: Option<std::cmp::Ordering>) -> bool {
    use Operator::*;
    use std::cmp::Ordering::*;
    let Some(o) = o else { return false };
    match op {
        NumericEquals | NumericNotEquals | DateEquals | DateNotEquals => o == Equal,
        NumericLessThan | DateLessThan => o == Less,
        NumericLessThanEquals | DateLessThanEquals => o != Greater,
        NumericGreaterThan | DateGreaterThan => o == Greater,
        NumericGreaterThanEquals | DateGreaterThanEquals => o != Less,
        _ => false,
    }
}

fn parse_net(s: &str) -> Option<IpNet> {
    s.parse::<IpNet>()
        .ok()
        .or_else(|| s.parse::<IpAddr>().ok().map(IpNet::from))
}

/// Seconds since the Unix epoch from `YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`,
/// `YYYY-MM-DD`, or an integer number of epoch seconds.
#[must_use]
pub fn parse_date(s: &str) -> Option<i64> {
    if let Ok(n) = s.parse::<i64>() {
        return Some(n);
    }
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(r)?;
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
        return None;
    }
    let days = days_from_civil(y, mo, d);
    if b.len() == 10 {
        return Some(days * 86_400);
    }
    if b.len() < 20 || !(b[10] == b'T' || b[10] == b't') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    if b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let offset = match b.get(i)? {
        b'Z' | b'z' if i + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if i + 6 == b.len() && b[i + 3] == b':' => {
            let (oh, om) = (num(i + 1..i + 3)?, num(i + 4..i + 6)?);
            if oh > 23 || om > 59 {
                return None;
            }
            let o = oh * 3600 + om * 60;
            if *sign == b'+' { o } else { -o }
        }
        _ => return None,
    };
    Some(days * 86_400 + h * 3600 + mi * 60 + sec - offset)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(op: &str, key: &str, vals: &[&str]) -> Condition {
        Condition::new(
            Operator::parse(op).unwrap(),
            key,
            vals.iter().map(|s| s.to_string()).collect(),
        )
        .unwrap()
    }
    fn v(vals: &[&str]) -> Vec<String> {
        vals.iter().map(|s| s.to_string()).collect()
    }
    const NOVAR: &dyn Fn(&str) -> Option<String> = &|_| None;

    #[test]
    fn dates() {
        assert_eq!(parse_date("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_date("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(
            parse_date("2026-12-25T10:00:00+02:00"),
            parse_date("2026-12-25T08:00:00Z")
        );
        assert_eq!(
            parse_date("2026-12-25T08:00:00.123Z"),
            parse_date("2026-12-25T08:00:00Z")
        );
        assert_eq!(parse_date("2024-02-29"), Some(1_709_164_800));
        assert_eq!(parse_date("2023-02-29"), None);
        assert_eq!(parse_date("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_date("2026-12-25T08:00:00"), None);
        assert_eq!(parse_date("1700000000"), Some(1_700_000_000));
    }

    #[test]
    fn operators() {
        let ip = c("IpAddress", "aws:SourceIp", &["10.0.0.0/8", "192.168.1.5"]);
        assert!(ip.eval(Some(&v(&["10.1.2.3"])), NOVAR));
        assert!(ip.eval(Some(&v(&["192.168.1.5"])), NOVAR));
        assert!(!ip.eval(Some(&v(&["11.0.0.1"])), NOVAR));
        assert!(!ip.eval(None, NOVAR));
        let nip = c("NotIpAddress", "aws:SourceIp", &["10.0.0.0/8"]);
        assert!(nip.eval(Some(&v(&["11.0.0.1"])), NOVAR));
        assert!(
            nip.eval(None, NOVAR),
            "negated operator with missing key is true"
        );

        let b = c("Bool", "aws:SecureTransport", &["true"]);
        assert!(b.eval(Some(&v(&["true"])), NOVAR));
        assert!(!b.eval(Some(&v(&["false"])), NOVAR));

        let like = c("StringLike", "s3:prefix", &["home/${aws:username}/*"]);
        let alice = |n: &str| (n == "aws:username").then(|| "alice".to_string());
        assert!(like.eval(Some(&v(&["home/alice/docs"])), &alice));
        assert!(!like.eval(Some(&v(&["home/bob/docs"])), &alice));
        assert!(
            !like.eval(Some(&v(&["home/alice/docs"])), NOVAR),
            "unresolved variable never matches"
        );

        let n = c("NumericLessThanEquals", "s3:max-keys", &["100"]);
        assert!(n.eval(Some(&v(&["100"])), NOVAR));
        assert!(!n.eval(Some(&v(&["101"])), NOVAR));
        assert!(!n.eval(Some(&v(&["abc"])), NOVAR));

        let d = c("DateLessThan", "aws:CurrentTime", &["2027-01-01T00:00:00Z"]);
        assert!(d.eval(Some(&v(&["2026-12-25T00:00:00Z"])), NOVAR));
        assert!(!d.eval(Some(&v(&["2027-06-01T00:00:00Z"])), NOVAR));

        let null = c("Null", "s3:prefix", &["true"]);
        assert!(null.eval(None, NOVAR));
        assert!(!null.eval(Some(&v(&["x"])), NOVAR));

        let ne = c("StringNotEquals", "aws:username", &["root"]);
        assert!(ne.eval(Some(&v(&["alice"])), NOVAR));
        assert!(!ne.eval(Some(&v(&["root"])), NOVAR));
    }

    #[test]
    fn validation() {
        assert!(Operator::parse("StringEqualsIfExists").is_err());
        assert!(Operator::parse("ForAnyValue:StringEquals").is_err());
        assert!(Operator::parse("Strin").is_err());
        let p = |op, k, vals: &[&str]| Condition::new(op, k, v(vals));
        assert!(p(Operator::Bool, "aws:SecureTransport", &["yes"]).is_err());
        assert!(p(Operator::IpAddress, "aws:SourceIp", &["10.0.0.0/33"]).is_err());
        assert!(p(Operator::NumericLessThan, "s3:max-keys", &["ten"]).is_err());
        assert!(p(Operator::DateLessThan, "aws:CurrentTime", &["tomorrow"]).is_err());
        assert!(p(Operator::StringEquals, "aws:PrincipalTag/x", &["a"]).is_err());
        assert!(p(Operator::StringEquals, "aws:username", &[]).is_err());
        assert!(
            p(Operator::StringEquals, "AWS:UserName", &["a"]).is_ok(),
            "keys are case-insensitive"
        );
    }
}
