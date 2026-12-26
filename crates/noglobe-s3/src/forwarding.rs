//! Documents that say which events and objects of a bucket go elsewhere.

use serde::{Deserialize, Serialize};

use crate::xml::{Node, Writer, parse};
use crate::{Code, S3Error};

/// Names a target for notifications, as in `arn:noglobe:sqs:::orders`.
const NOTIFY_ARN: &str = "arn:noglobe:sqs:::";
/// Names a bucket at a target, as in `arn:noglobe:replication:::site-b/photos`.
const REPLICATE_ARN: &str = "arn:noglobe:replication:::";
pub const MAX_RULES: usize = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationRule {
    pub id: String,
    pub target: String,
    /// Such as `s3:ObjectCreated:*`.
    pub events: Vec<String>,
    pub prefix: String,
    pub suffix: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReplicationRule {
    pub id: String,
    pub enabled: bool,
    pub target: String,
    /// The bucket at the target.
    pub bucket: String,
    pub prefix: String,
    /// Delete at the target what is deleted here.
    pub deletes: bool,
    /// Also copy the objects that exist when the rule is made.
    pub existing: bool,
}

fn malformed(m: impl Into<String>) -> S3Error {
    S3Error::new(Code::MalformedXML, m)
}

fn unsupported(m: impl Into<String>) -> S3Error {
    S3Error::new(Code::NotImplemented, m)
}

/// Ids name the queues of rules, so they must differ.
fn unique<'a>(ids: impl Iterator<Item = &'a String>) -> Result<(), S3Error> {
    let bad = |m| Err(S3Error::new(Code::InvalidArgument, m));
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        if id.is_empty() || id.len() > 255 {
            return bad("a rule id has 1 to 255 characters");
        }
        if !seen.insert(id) {
            return bad("a rule id is used twice");
        }
    }
    if seen.len() > MAX_RULES {
        return bad("at most 100 rules are possible");
    }
    Ok(())
}

pub fn check_notifications(rules: &[NotificationRule]) -> Result<(), S3Error> {
    unique(rules.iter().map(|r| &r.id))?;
    if rules.iter().any(|r| r.events.is_empty()) {
        return Err(malformed("a rule needs an event"));
    }
    Ok(())
}

pub fn check_replication(rules: &[ReplicationRule]) -> Result<(), S3Error> {
    unique(rules.iter().map(|r| &r.id))
}

pub fn notifications(body: &[u8]) -> Result<Vec<NotificationRule>, S3Error> {
    let doc = parse(body, "NotificationConfiguration")?;
    let mut rules = Vec::new();
    for n in &doc.children {
        if n.name != "QueueConfiguration" {
            return Err(unsupported(format!("{} is not implemented", n.name)));
        }
        let arn = n.child("Queue").unwrap_or("");
        let target = arn.strip_prefix(NOTIFY_ARN).ok_or_else(|| {
            S3Error::new(
                Code::InvalidArgument,
                format!("Queue must have the form {NOTIFY_ARN}NAME"),
            )
        })?;
        let mut r = NotificationRule {
            id: match n.child("Id") {
                Some(i) if !i.is_empty() => i.into(),
                _ => format!("rule-{}", rules.len() + 1),
            },
            target: target.into(),
            events: n.all("Event").map(|e| e.text.trim().into()).collect(),
            ..NotificationRule::default()
        };
        let filters = n.all("Filter").flat_map(|f| f.all("S3Key"));
        for f in filters.flat_map(|k| k.all("FilterRule")) {
            let value = f.child("Value").unwrap_or("").to_string();
            match f.child("Name").map(str::to_ascii_lowercase).as_deref() {
                Some("prefix") => r.prefix = value,
                Some("suffix") => r.suffix = value,
                _ => return Err(malformed("a filter is a prefix or a suffix")),
            }
        }
        rules.push(r);
    }
    check_notifications(&rules)?;
    Ok(rules)
}

#[must_use]
pub fn write_notifications(rules: &[NotificationRule]) -> String {
    let mut w = Writer::new("NotificationConfiguration");
    for r in rules {
        w.node("QueueConfiguration", |w| {
            w.leaf("Id", &r.id)
                .leaf("Queue", format!("{NOTIFY_ARN}{}", r.target));
            for e in &r.events {
                w.leaf("Event", e);
            }
            let filters = [("prefix", &r.prefix), ("suffix", &r.suffix)];
            if filters.iter().all(|(_, v)| v.is_empty()) {
                return;
            }
            w.node("Filter", |w| {
                w.node("S3Key", |w| {
                    for (name, value) in filters {
                        if !value.is_empty() {
                            w.node("FilterRule", |w| {
                                w.leaf("Name", name).leaf("Value", value);
                            });
                        }
                    }
                });
            });
        });
    }
    w.finish()
}

fn enabled(n: &Node, name: &str) -> Result<bool, S3Error> {
    match n.all(name).next().map(|s| s.child("Status")) {
        None | Some(Some("Disabled")) => Ok(false),
        Some(Some("Enabled")) => Ok(true),
        _ => Err(malformed(format!("{name} needs a Status"))),
    }
}

pub fn replication(body: &[u8]) -> Result<Vec<ReplicationRule>, S3Error> {
    let doc = parse(body, "ReplicationConfiguration")?;
    let mut rules = Vec::new();
    for n in doc.all("Rule") {
        for c in &n.children {
            let known = [
                "ID",
                "Priority",
                "Status",
                "Filter",
                "Prefix",
                "Destination",
                "DeleteMarkerReplication",
                "ExistingObjectReplication",
            ];
            if !known.contains(&&*c.name) {
                return Err(unsupported(format!(
                    "{} in a replication rule is not implemented",
                    c.name
                )));
            }
        }
        let filter = n.all("Filter").next();
        if let Some(c) = filter.and_then(|f| f.children.iter().find(|c| c.name != "Prefix")) {
            return Err(unsupported(format!(
                "{} in the filter of a replication rule is not implemented",
                c.name
            )));
        }
        let to = n.all("Destination").next();
        let arn = to.and_then(|d| d.child("Bucket")).unwrap_or("");
        let to = arn.strip_prefix(REPLICATE_ARN);
        let Some((target, bucket)) = to.and_then(|t| t.split_once('/')) else {
            return Err(S3Error::new(
                Code::InvalidArgument,
                format!("Bucket must have the form {REPLICATE_ARN}TARGET/BUCKET"),
            ));
        };
        rules.push(ReplicationRule {
            id: match n.child("ID") {
                Some(i) if !i.is_empty() => i.into(),
                _ => format!("rule-{}", rules.len() + 1),
            },
            enabled: match n.child("Status") {
                Some("Enabled") => true,
                Some("Disabled") => false,
                _ => return Err(malformed("Status must be Enabled or Disabled")),
            },
            target: target.into(),
            bucket: bucket.into(),
            prefix: filter
                .unwrap_or(n)
                .child("Prefix")
                .unwrap_or("")
                .to_string(),
            deletes: enabled(n, "DeleteMarkerReplication")?,
            existing: enabled(n, "ExistingObjectReplication")?,
        });
    }
    if rules.is_empty() {
        return Err(malformed("a replication needs a rule"));
    }
    check_replication(&rules)?;
    Ok(rules)
}

#[must_use]
pub fn write_replication(rules: &[ReplicationRule]) -> String {
    let status = |on| if on { "Enabled" } else { "Disabled" };
    let mut w = Writer::new("ReplicationConfiguration");
    w.leaf("Role", "");
    for (i, r) in rules.iter().enumerate() {
        w.node("Rule", |w| {
            w.leaf("ID", &r.id)
                .leaf("Priority", rules.len() - i)
                .leaf("Status", status(r.enabled));
            w.node("Filter", |w| {
                w.leaf("Prefix", &r.prefix);
            });
            w.node("DeleteMarkerReplication", |w| {
                w.leaf("Status", status(r.deletes));
            });
            w.node("ExistingObjectReplication", |w| {
                w.leaf("Status", status(r.existing));
            });
            w.node("Destination", |w| {
                w.leaf(
                    "Bucket",
                    format!("{REPLICATE_ARN}{}/{}", r.target, r.bucket),
                );
            });
        });
    }
    w.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn documents_survive_a_round_trip() {
        let n = NotificationRule {
            id: "a".into(),
            target: "orders".into(),
            events: vec![
                "s3:ObjectCreated:*".into(),
                "s3:ObjectRemoved:Delete".into(),
            ],
            prefix: "in/".into(),
            suffix: ".json".into(),
        };
        let xml = write_notifications(std::slice::from_ref(&n));
        assert_eq!(notifications(xml.as_bytes()).unwrap(), [n]);
        assert!(
            notifications(write_notifications(&[]).as_bytes())
                .unwrap()
                .is_empty()
        );

        let r = ReplicationRule {
            id: "a".into(),
            enabled: true,
            target: "site-b".into(),
            bucket: "photos".into(),
            prefix: "p/".into(),
            deletes: true,
            existing: false,
        };
        let xml = write_replication(std::slice::from_ref(&r));
        assert_eq!(
            replication(xml.as_bytes()).unwrap(),
            std::slice::from_ref(&r)
        );
        assert!(replication(write_replication(&[]).as_bytes()).is_err());
        assert!(replication(write_replication(&[r.clone(), r]).as_bytes()).is_err());
    }
}
