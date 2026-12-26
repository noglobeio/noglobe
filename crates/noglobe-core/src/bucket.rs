//! Settings of a bucket beyond its name: object lock and lifecycle rules.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ValidationError;
use crate::time::Timestamp;

const DAY: i64 = 24 * 3600 * 1_000_000_000;
/// Longest retention and age that settings accept (100 years).
pub const MAX_DAYS: u32 = 36_500;
pub const MAX_RULES: usize = 1000;

/// Tags of an object, encoded as in a query string, in
/// [`ObjectData::headers`](crate::manifest::ObjectData).
pub const TAGGING: &str = "x-amz-tagging";

/// Names under which a client's lock settings travel in
/// [`ObjectData::headers`](crate::manifest::ObjectData) until the object is
/// published. They are then moved to a record of their own.
pub const LOCK_MODE: &str = "x-amz-object-lock-mode";
pub const LOCK_UNTIL: &str = "x-amz-object-lock-retain-until-date";
pub const LOCK_HOLD: &str = "x-amz-object-lock-legal-hold";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetentionMode {
    /// May be shortened or bypassed with a special permission.
    Governance,
    /// Nobody can shorten it, not even an administrator.
    Compliance,
}

impl RetentionMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Governance => "GOVERNANCE",
            Self::Compliance => "COMPLIANCE",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Governance, Self::Compliance]
            .into_iter()
            .find(|m| m.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retention {
    pub mode: RetentionMode,
    pub until: Timestamp,
}

/// Protection of one object version against deletion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    pub retention: Option<Retention>,
    pub legal_hold: bool,
}

impl Lock {
    /// May the version be deleted at `now`? `bypass`: the caller may ignore
    /// governance retention and asked to.
    #[must_use]
    pub fn permits_deletion(&self, now: Timestamp, bypass: bool) -> bool {
        let retained = self
            .retention
            .is_some_and(|r| r.until > now && !(bypass && r.mode == RetentionMode::Governance));
        !self.legal_hold && !retained
    }

    /// May the retention be replaced by `next` at `now`?
    #[must_use]
    pub fn permits_retention(&self, next: Option<Retention>, now: Timestamp, bypass: bool) -> bool {
        let Some(old) = self.retention.filter(|r| r.until > now) else {
            return true;
        };
        // Extending is always allowed, weakening never for compliance.
        let stronger = next.is_some_and(|n| {
            n.until >= old.until && (n.mode == old.mode || n.mode == RetentionMode::Compliance)
        });
        stronger || (bypass && old.mode == RetentionMode::Governance)
    }

    /// Move lock settings out of an object's headers. `None`: there are none.
    pub fn take(headers: &mut BTreeMap<String, String>) -> Result<Option<Self>, ValidationError> {
        let (mode, until, hold) = (
            headers.remove(LOCK_MODE),
            headers.remove(LOCK_UNTIL),
            headers.remove(LOCK_HOLD),
        );
        if mode.is_none() && until.is_none() && hold.is_none() {
            return Ok(None);
        }
        let bad = || ValidationError::Bucket("incomplete object lock settings".into());
        let retention = match (mode, until) {
            (None, None) => None,
            (Some(m), Some(u)) => Some(Retention {
                mode: RetentionMode::parse(&m).ok_or_else(bad)?,
                until: Timestamp(u.parse().map_err(|_| bad())?),
            }),
            _ => return Err(bad()),
        };
        Ok(Some(Self {
            retention,
            legal_hold: hold.as_deref() == Some("ON"),
        }))
    }
}

/// Object lock of a bucket. Once enabled it cannot be turned off, and neither
/// can versioning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectLock {
    /// For new versions without a retention of their own.
    pub default: Option<DefaultRetention>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultRetention {
    pub mode: RetentionMode,
    pub period: u32,
    /// Is `period` in years instead of days?
    pub years: bool,
}

impl DefaultRetention {
    #[must_use]
    pub fn from(self, created: Timestamp) -> Retention {
        let days = i64::from(self.period) * if self.years { 365 } else { 1 };
        Retention {
            mode: self.mode,
            until: Timestamp(created.0.saturating_add(days.saturating_mul(DAY))),
        }
    }
}

/// When current versions expire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expiration {
    Days(u32),
    Date(Timestamp),
    /// Only delete markers behind which no version is left.
    DeleteMarker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoncurrentExpiration {
    /// Days since a newer version took its place.
    pub days: u32,
    /// Keep this many of the newest noncurrent versions regardless of age.
    pub keep: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleRule {
    pub id: String,
    pub enabled: bool,
    pub prefix: String,
    /// Only objects larger, or smaller, than this many bytes.
    pub larger_than: Option<u64>,
    pub smaller_than: Option<u64>,
    pub expiration: Option<Expiration>,
    pub noncurrent: Option<NoncurrentExpiration>,
    /// Abort multipart uploads this many days after they began.
    pub abort_uploads: Option<u32>,
    /// Only objects with all of these tags. Not in the binary form, which
    /// cannot grow; see [`rules_to_json`].
    #[serde(skip)]
    pub tags: Tags,
}

pub type Tags = BTreeMap<String, String>;

pub fn rules_to_json(rules: &[LifecycleRule]) -> Result<String, ValidationError> {
    let all: Vec<_> = rules.iter().map(|r| (r, &r.tags)).collect();
    serde_json::to_string(&all).map_err(|e| ValidationError::Bucket(e.to_string()))
}

pub fn rules_from_json(s: &str) -> Result<Vec<LifecycleRule>, ValidationError> {
    let all: Vec<(LifecycleRule, Tags)> =
        serde_json::from_str(s).map_err(|e| ValidationError::Bucket(e.to_string()))?;
    let with = |(r, tags)| LifecycleRule { tags, ..r };
    Ok(all.into_iter().map(with).collect())
}

/// Midnight (UTC) that follows `days` days after `from`, as in S3.
#[must_use]
pub fn days_after(from: Timestamp, days: u32) -> Timestamp {
    let t = from.0.saturating_add(i64::from(days).saturating_mul(DAY));
    Timestamp(t.div_euclid(DAY).saturating_add(1).saturating_mul(DAY))
}

impl LifecycleRule {
    #[must_use]
    pub fn applies_to(&self, key: &str, size: u64, tags: &Tags) -> bool {
        self.enabled
            && self.tags.iter().all(|(k, v)| tags.get(k) == Some(v))
            && key.starts_with(&self.prefix)
            && self.larger_than.is_none_or(|n| size > n)
            && self.smaller_than.is_none_or(|n| size < n)
    }

    /// Has a current version from `created` expired?
    #[must_use]
    pub fn has_expired(&self, created: Timestamp, now: Timestamp) -> bool {
        match self.expiration {
            Some(Expiration::Days(d)) => days_after(created, d) <= now,
            Some(Expiration::Date(d)) => d <= now,
            Some(Expiration::DeleteMarker) | None => false,
        }
    }
}

/// Reject rules that make no sense, or that would do nothing.
pub fn check_rules(rules: &[LifecycleRule]) -> Result<(), ValidationError> {
    let bad = |m: String| Err(ValidationError::Bucket(m));
    if rules.is_empty() || rules.len() > MAX_RULES {
        return bad(format!("a lifecycle needs 1 to {MAX_RULES} rules"));
    }
    for (i, r) in rules.iter().enumerate() {
        let name = &r.id;
        if name.is_empty() || name.len() > 255 {
            return bad("a rule id has 1 to 255 characters".into());
        }
        if rules[..i].iter().any(|o| o.id == *name) {
            return bad(format!("rule id {name:?} is used twice"));
        }
        if r.expiration.is_none() && r.noncurrent.is_none() && r.abort_uploads.is_none() {
            return bad(format!("rule {name:?} has no action"));
        }
        let days = [
            match r.expiration {
                Some(Expiration::Days(d)) => Some(d),
                _ => None,
            },
            r.noncurrent.map(|n| n.days),
            r.abort_uploads,
        ];
        if days.iter().flatten().any(|d| !(1..=MAX_DAYS).contains(d)) {
            return bad(format!("rule {name:?}: days must be 1 to {MAX_DAYS}"));
        }
        if let Some(Expiration::Date(t)) = r.expiration
            && t.0.rem_euclid(DAY) != 0
        {
            return bad(format!("rule {name:?}: the date must be midnight UTC"));
        }
        if let (Some(a), Some(b)) = (r.larger_than, r.smaller_than)
            && a.saturating_add(1) >= b
        {
            return bad(format!("rule {name:?}: no size fits both limits"));
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn until(mode: RetentionMode, t: i64) -> Option<Retention> {
        Some(Retention {
            mode,
            until: Timestamp(t),
        })
    }

    #[test]
    fn locks_protect_until_they_end() {
        use RetentionMode::{Compliance, Governance};
        let lock = |retention, legal_hold| Lock {
            retention,
            legal_hold,
        };
        let now = Timestamp(100);
        assert!(Lock::default().permits_deletion(now, false));
        assert!(!lock(None, true).permits_deletion(now, true));
        assert!(lock(until(Compliance, 100), false).permits_deletion(now, false));
        assert!(!lock(until(Compliance, 101), false).permits_deletion(now, true));
        assert!(!lock(until(Governance, 101), false).permits_deletion(now, false));
        assert!(lock(until(Governance, 101), false).permits_deletion(now, true));

        let c = lock(until(Compliance, 200), false);
        assert!(c.permits_retention(until(Compliance, 201), now, false));
        assert!(!c.permits_retention(until(Compliance, 199), now, true));
        assert!(!c.permits_retention(until(Governance, 300), now, true));
        assert!(!c.permits_retention(None, now, true));
        let g = lock(until(Governance, 200), false);
        assert!(g.permits_retention(until(Compliance, 200), now, false));
        assert!(!g.permits_retention(None, now, false));
        assert!(g.permits_retention(None, now, true));
    }

    #[test]
    fn lock_settings_leave_the_headers() {
        let mut h: BTreeMap<_, _> = [
            ("cache-control", "no-store"),
            (LOCK_MODE, "COMPLIANCE"),
            (LOCK_UNTIL, "7"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        let l = Lock::take(&mut h).unwrap().unwrap();
        assert_eq!(l.retention, until(RetentionMode::Compliance, 7));
        assert_eq!(h.len(), 1);
        assert_eq!(Lock::take(&mut h).unwrap(), None);
        h.insert(LOCK_MODE.into(), "COMPLIANCE".into());
        assert!(Lock::take(&mut h).is_err());
    }

    #[test]
    fn days_end_at_midnight() {
        assert_eq!(days_after(Timestamp(0), 1).0, 2 * DAY);
        assert_eq!(days_after(Timestamp(DAY - 1), 1).0, 2 * DAY);
        assert_eq!(days_after(Timestamp(DAY + 1), 3).0, 5 * DAY);
    }

    #[test]
    fn senseless_rules_are_rejected() {
        let ok = LifecycleRule {
            id: "a".into(),
            enabled: true,
            prefix: "logs/".into(),
            larger_than: None,
            smaller_than: None,
            expiration: Some(Expiration::Days(3)),
            noncurrent: None,
            abort_uploads: None,
            tags: Tags::default(),
        };
        assert!(check_rules(std::slice::from_ref(&ok)).is_ok());
        assert!(check_rules(&[]).is_err());
        assert!(check_rules(&[ok.clone(), ok.clone()]).is_err());
        let with = |f: fn(&mut LifecycleRule)| {
            let mut r = ok.clone();
            f(&mut r);
            check_rules(&[r])
        };
        assert!(with(|r| r.expiration = None).is_err());
        assert!(with(|r| r.expiration = Some(Expiration::Days(0))).is_err());
        assert!(with(|r| r.expiration = Some(Expiration::Date(Timestamp(5)))).is_err());
        assert!(with(|r| (r.larger_than, r.smaller_than) = (Some(9), Some(10))).is_err());
        let none = Tags::default();
        assert!(ok.applies_to("logs/x", 1, &none));
        let mut tagged = ok.clone();
        tagged.tags.insert("tier".into(), "cold".into());
        assert!(!tagged.applies_to("logs/x", 1, &none));
        assert!(tagged.applies_to("logs/x", 1, &tagged.tags));
        let json = rules_to_json(std::slice::from_ref(&tagged)).unwrap();
        assert_eq!(rules_from_json(&json).unwrap(), [tagged]);
        assert!(!ok.applies_to("log", 1, &none));
        assert!(!ok.has_expired(Timestamp(0), Timestamp(4 * DAY - 1)));
        assert!(ok.has_expired(Timestamp(0), Timestamp(4 * DAY)));
    }
}
