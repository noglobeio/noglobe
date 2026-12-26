//! Policy documents: strict parsing and validation of the IAM JSON subset.
//! Unknown elements, actions, operators and keys are rejected with a precise
//! error; nothing is silently ignored.

use serde_json::{Map, Value};

use super::condition::{Condition, Operator};
use super::{action, glob};

pub const VERSION: &str = "2012-10-17";
/// Size limits as in AWS (console-and-iam.md §3).
pub const MAX_IDENTITY_POLICY_BYTES: usize = 6 * 1024;
pub const MAX_BUCKET_POLICY_BYTES: usize = 20 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyKind {
    /// Attached to users and groups, or a service-account session policy.
    Identity,
    /// Attached to a bucket; statements name principals.
    Bucket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Allow,
    Deny,
}

/// `X` or `NotX`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec<T> {
    Is(Vec<T>),
    Not(Vec<T>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrincipalPattern {
    /// `"*"`: everyone, including anonymous requests.
    Any,
    /// `arn:noglobe:iam:::user/NAME` pattern.
    User(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub sid: Option<String>,
    pub effect: Effect,
    /// Lower-case action patterns.
    pub actions: Spec<String>,
    /// Resource patterns, `arn:aws:s3:::` normalized to `arn:noglobe:s3:::`.
    pub resources: Spec<String>,
    pub principals: Option<Spec<PrincipalPattern>>,
    pub conditions: Vec<Condition>,
}

/// A validated policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub kind: PolicyKind,
    pub statements: Vec<Statement>,
}

/// Parse error with the JSON path of the offending element.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{path}: {message}")]
pub struct PolicyError {
    pub path: String,
    pub message: String,
}

fn err<T>(path: &str, message: impl Into<String>) -> Result<T, PolicyError> {
    Err(PolicyError {
        path: path.to_string(),
        message: message.into(),
    })
}

impl Policy {
    /// Parse and validate a policy document.
    pub fn parse(json: &str, kind: PolicyKind) -> Result<Self, PolicyError> {
        let limit = match kind {
            PolicyKind::Identity => MAX_IDENTITY_POLICY_BYTES,
            PolicyKind::Bucket => MAX_BUCKET_POLICY_BYTES,
        };
        if json.len() > limit {
            return err(
                "$",
                format!("policy is {} bytes, limit is {limit}", json.len()),
            );
        }
        let value: Value =
            serde_json::from_str(json).or_else(|e| err("$", format!("invalid JSON: {e}")))?;
        let Value::Object(top) = value else {
            return err("$", "policy must be a JSON object");
        };
        only_keys(&top, "$", &["Version", "Id", "Statement"])?;
        match top.get("Version") {
            Some(Value::String(v)) if v == VERSION => {}
            Some(_) => return err("$.Version", format!("must be \"{VERSION}\"")),
            None => {
                return err(
                    "$.Version",
                    format!("is required and must be \"{VERSION}\""),
                );
            }
        }
        if top.get("Id").is_some_and(|id| !id.is_string()) {
            return err("$.Id", "must be a string");
        }
        let stmts = match top.get("Statement") {
            Some(Value::Array(a)) if !a.is_empty() => a.iter().collect::<Vec<_>>(),
            Some(Value::Object(_)) => vec![&top["Statement"]],
            Some(_) => return err("$.Statement", "must be an object or a non-empty array"),
            None => return err("$.Statement", "is required"),
        };
        let mut statements = Vec::with_capacity(stmts.len());
        let mut sids = std::collections::HashSet::new();
        for (i, s) in stmts.into_iter().enumerate() {
            let path = format!("$.Statement[{i}]");
            let st = parse_statement(s, &path, kind)?;
            if let Some(sid) = &st.sid
                && !sids.insert(sid.clone())
            {
                return err(&format!("{path}.Sid"), format!("duplicate Sid {sid:?}"));
            }
            statements.push(st);
        }
        Ok(Self { kind, statements })
    }
}

fn only_keys(obj: &Map<String, Value>, path: &str, allowed: &[&str]) -> Result<(), PolicyError> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return err(
                &format!("{path}.{k}"),
                format!("unknown element (allowed: {})", allowed.join(", ")),
            );
        }
    }
    Ok(())
}

/// A string or a non-empty array of strings.
fn strings(v: &Value, path: &str) -> Result<Vec<String>, PolicyError> {
    match v {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(a) if !a.is_empty() => a
            .iter()
            .enumerate()
            .map(|(i, x)| match x {
                Value::String(s) => Ok(s.clone()),
                _ => err(&format!("{path}[{i}]"), "must be a string"),
            })
            .collect(),
        _ => err(path, "must be a string or a non-empty array of strings"),
    }
}

/// `X`/`NotX`: exactly one must be present.
fn pick<'a>(
    obj: &'a Map<String, Value>,
    path: &str,
    name: &str,
) -> Result<Option<(bool, &'a Value)>, PolicyError> {
    let not = format!("Not{name}");
    match (obj.get(name), obj.get(&not)) {
        (Some(_), Some(_)) => err(path, format!("{name} and {not} are mutually exclusive")),
        (Some(v), None) => Ok(Some((false, v))),
        (None, Some(v)) => Ok(Some((true, v))),
        (None, None) => Ok(None),
    }
}

fn parse_statement(v: &Value, path: &str, kind: PolicyKind) -> Result<Statement, PolicyError> {
    let Value::Object(o) = v else {
        return err(path, "statement must be an object");
    };
    only_keys(
        o,
        path,
        &[
            "Sid",
            "Effect",
            "Action",
            "NotAction",
            "Resource",
            "NotResource",
            "Principal",
            "NotPrincipal",
            "Condition",
        ],
    )?;
    let sid = match o.get("Sid") {
        None => None,
        Some(Value::String(s)) if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()) => {
            Some(s.clone())
        }
        Some(_) => {
            return err(
                &format!("{path}.Sid"),
                "must be a non-empty alphanumeric string",
            );
        }
    };
    let effect = match o.get("Effect") {
        Some(Value::String(s)) if s == "Allow" => Effect::Allow,
        Some(Value::String(s)) if s == "Deny" => Effect::Deny,
        _ => {
            return err(
                &format!("{path}.Effect"),
                "is required and must be \"Allow\" or \"Deny\"",
            );
        }
    };

    let Some((not, av)) = pick(o, path, "Action")? else {
        return err(path, "Action or NotAction is required");
    };
    let apath = format!("{path}.{}", if not { "NotAction" } else { "Action" });
    let mut actions = Vec::new();
    for a in strings(av, &apath)? {
        action::check_pattern(&a).or_else(|m| err(&apath, m))?;
        actions.push(a.to_ascii_lowercase());
    }
    let actions = if not {
        Spec::Not(actions)
    } else {
        Spec::Is(actions)
    };

    let Some((not, rv)) = pick(o, path, "Resource")? else {
        return err(path, "Resource or NotResource is required");
    };
    let rpath = format!("{path}.{}", if not { "NotResource" } else { "Resource" });
    let mut resources = Vec::new();
    for r in strings(rv, &rpath)? {
        resources.push(normalize_resource(&r, kind).or_else(|m| err(&rpath, m))?);
    }
    let resources = if not {
        Spec::Not(resources)
    } else {
        Spec::Is(resources)
    };

    let principals = match (kind, pick(o, path, "Principal")?) {
        (PolicyKind::Identity, Some(_)) => {
            return err(
                path,
                "Principal/NotPrincipal is only allowed in bucket policies",
            );
        }
        (PolicyKind::Identity, None) => None,
        (PolicyKind::Bucket, None) => {
            return err(
                path,
                "bucket policy statements require Principal or NotPrincipal",
            );
        }
        (PolicyKind::Bucket, Some((not, pv))) => {
            let ppath = format!("{path}.{}", if not { "NotPrincipal" } else { "Principal" });
            let list = parse_principal(pv, &ppath)?;
            Some(if not { Spec::Not(list) } else { Spec::Is(list) })
        }
    };

    let mut conditions = Vec::new();
    if let Some(cv) = o.get("Condition") {
        let cpath = format!("{path}.Condition");
        let Value::Object(ops) = cv else {
            return err(&cpath, "must be an object");
        };
        for (op_name, block) in ops {
            let opath = format!("{cpath}.{op_name}");
            let op = Operator::parse(op_name).or_else(|m| err(&opath, m))?;
            let Value::Object(keys) = block else {
                return err(&opath, "must be an object of key: values");
            };
            if keys.is_empty() {
                return err(&opath, "must name at least one condition key");
            }
            for (key, vals) in keys {
                let kpath = format!("{opath}.{key}");
                let values = condition_values(vals, &kpath)?;
                conditions.push(Condition::new(op, key, values).or_else(|m| err(&kpath, m))?);
            }
        }
    }
    Ok(Statement {
        sid,
        effect,
        actions,
        resources,
        principals,
        conditions,
    })
}

fn condition_values(v: &Value, path: &str) -> Result<Vec<String>, PolicyError> {
    let one = |x: &Value, p: &str| match x {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        _ => err(p, "condition values must be strings, booleans or numbers"),
    };
    match v {
        Value::Array(a) if !a.is_empty() => a
            .iter()
            .enumerate()
            .map(|(i, x)| one(x, &format!("{path}[{i}]")))
            .collect(),
        Value::Array(_) => err(path, "must not be empty"),
        x => Ok(vec![one(x, path)?]),
    }
}

/// The resource of a request someone typed in, written the way policies store
/// it: `arn:aws:s3:::` means the same as `arn:noglobe:s3:::`.
pub fn request_resource(r: &str) -> Result<String, String> {
    normalize_resource(r, PolicyKind::Identity)
}

/// Validate a resource pattern and normalize the AWS S3 alias.
fn normalize_resource(r: &str, kind: PolicyKind) -> Result<String, String> {
    glob::check_variables(r)?;
    if r == "*" {
        return Ok(r.to_string());
    }
    let r = match r.strip_prefix("arn:aws:s3:::") {
        Some(rest) => format!("arn:noglobe:s3:::{rest}"),
        None => r.to_string(),
    };
    let parts: Vec<&str> = r.splitn(6, ':').collect();
    if parts.len() != 6 || parts[0] != "arn" || parts[1] != "noglobe" {
        return Err(format!(
            "resource {r:?} must be \"*\" or an arn:noglobe:... ARN"
        ));
    }
    let service = parts[2];
    if !["s3", "iam", "admin"].contains(&service) {
        return Err(format!("unknown resource service {service:?} in {r:?}"));
    }
    if !parts[3].is_empty() || !parts[4].is_empty() {
        return Err(format!(
            "resource {r:?}: region and account fields must be empty"
        ));
    }
    if parts[5].is_empty() {
        return Err(format!("resource {r:?} names nothing"));
    }
    if kind == PolicyKind::Bucket && service != "s3" {
        return Err(format!(
            "bucket policies may only name s3 resources, got {r:?}"
        ));
    }
    Ok(r)
}

fn parse_principal(v: &Value, path: &str) -> Result<Vec<PrincipalPattern>, PolicyError> {
    match v {
        Value::String(s) if s == "*" => Ok(vec![PrincipalPattern::Any]),
        Value::Object(o) => {
            only_keys(o, path, &["AWS"])?;
            let Some(list) = o.get("AWS") else {
                return err(path, "must contain \"AWS\"");
            };
            let p = format!("{path}.AWS");
            strings(list, &p)?
                .into_iter()
                .map(|s| {
                    if s == "*" {
                        Ok(PrincipalPattern::Any)
                    } else if let Some(name) = s.strip_prefix("arn:noglobe:iam:::user/") {
                        if name.is_empty() {
                            return err(&p, "empty user name");
                        }
                        glob::check_variables(&s).or_else(|m| err(&p, m))?;
                        Ok(PrincipalPattern::User(s))
                    } else {
                        err(
                            &p,
                            format!("principal {s:?} must be \"*\" or arn:noglobe:iam:::user/NAME"),
                        )
                    }
                })
                .collect()
        }
        _ => err(path, "must be \"*\" or {\"AWS\": ...}"),
    }
}
