//! Policy evaluation and simulation.
//!
//! 1. Any matching explicit `Deny` in any policy → deny.
//! 2. Otherwise the request is allowed if an identity policy or the bucket
//!    policy allows it **and**, when a session policy is present (service
//!    accounts), the session policy also allows it — session policies can
//!    only narrow.
//! 3. Otherwise deny (implicit).
//!
//! The root user is not evaluated here: callers grant root everything.

use std::collections::{BTreeSet, HashMap};

use super::document::{Effect, Policy, PrincipalPattern, Spec, Statement};
use super::{action, glob};

/// The authenticated caller (`None` in a [`Request`] = anonymous).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub user_name: String,
}

impl Principal {
    #[must_use]
    pub fn arn(&self) -> String {
        format!("arn:noglobe:iam:::user/{}", self.user_name)
    }
}

/// Request context: condition key (lower case) → values.
#[derive(Debug, Clone, Default)]
pub struct Context {
    values: HashMap<String, Vec<String>>,
}

impl Context {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set a key (case-insensitive).
    #[must_use]
    pub fn with(mut self, key: &str, value: impl Into<String>) -> Self {
        self.values
            .entry(key.to_ascii_lowercase())
            .or_default()
            .push(value.into());
        self
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&[String]> {
        self.values.get(key).map(Vec::as_slice)
    }
}

#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub principal: Option<&'a Principal>,
    pub action: &'a str,
    pub resource: &'a str,
    pub context: &'a Context,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Identity,
    Session,
    Bucket,
}

/// A policy with the name it is reported under.
#[derive(Debug, Clone, Copy)]
pub struct Named<'a> {
    pub name: &'a str,
    pub policy: &'a Policy,
}

#[derive(Debug, Clone, Default)]
pub struct PolicySet<'a> {
    pub identity: Vec<Named<'a>>,
    pub session: Option<Named<'a>>,
    pub bucket: Option<Named<'a>>,
}

impl PolicySet<'_> {
    /// Does any condition use a key that begins with `prefix` (lower case)?
    #[must_use]
    pub fn asks_for(&self, prefix: &str) -> bool {
        let all = self
            .identity
            .iter()
            .chain(&self.session)
            .chain(&self.bucket);
        all.flat_map(|n| &n.policy.statements)
            .flat_map(|s| &s.conditions)
            .any(|c| c.key.starts_with(prefix))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    pub policy: String,
    pub source: Source,
    pub sid: Option<String>,
    pub index: usize,
    pub effect: Effect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Allowed,
    ExplicitDeny,
    /// No statement allowed the request.
    ImplicitDeny,
    /// Identity or bucket policy allowed it, but the session policy did not.
    SessionPolicyDenied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    pub reason: Reason,
    /// Every matching statement (for the simulator and audit).
    pub matched: Vec<Matched>,
}

/// Evaluate `req` against `set`.
#[must_use]
pub fn evaluate(set: &PolicySet<'_>, req: &Request<'_>) -> Decision {
    let mut matched = Vec::new();
    let mut collect = |named: &Named<'_>, source: Source| {
        for (index, st) in named.policy.statements.iter().enumerate() {
            if statement_matches(st, req) {
                matched.push(Matched {
                    policy: named.name.to_string(),
                    source,
                    sid: st.sid.clone(),
                    index,
                    effect: st.effect,
                });
            }
        }
    };
    for n in &set.identity {
        collect(n, Source::Identity);
    }
    if let Some(n) = &set.session {
        collect(n, Source::Session);
    }
    if let Some(n) = &set.bucket {
        collect(n, Source::Bucket);
    }
    let allows = |s: Source| {
        matched
            .iter()
            .any(|m| m.source == s && m.effect == Effect::Allow)
    };
    let reason = if matched.iter().any(|m| m.effect == Effect::Deny) {
        Reason::ExplicitDeny
    } else if allows(Source::Identity) || allows(Source::Bucket) {
        if set.session.is_some() && !allows(Source::Session) {
            Reason::SessionPolicyDenied
        } else {
            Reason::Allowed
        }
    } else {
        Reason::ImplicitDeny
    };
    Decision {
        allowed: reason == Reason::Allowed,
        reason,
        matched,
    }
}

/// Actions (`service:Name`) with the resources, as patterns, they are for.
pub type Rights = BTreeSet<(String, String)>;

/// What `policy` gives for the actions of `services` (and, with `denied`,
/// also what it takes away). Conditions are left out on purpose: whoever may
/// not have a right may not hand it out for Tuesdays either.
#[must_use]
pub fn rights(policy: &Policy, services: &[&str], denied: bool) -> Rights {
    let mut out = Rights::new();
    for st in &policy.statements {
        if st.effect == Effect::Deny && !denied {
            continue;
        }
        for (service, names) in action::SERVICES {
            if !services.contains(service) {
                continue;
            }
            let reach = reach(&st.resources, service);
            for name in *names {
                let full = format!("{service}:{name}");
                let hit = |p: &[String]| p.iter().any(|p| glob::simple_match(p, &full, true));
                let named = match &st.actions {
                    Spec::Is(p) => hit(p),
                    Spec::Not(p) => !hit(p),
                };
                if named {
                    out.extend(reach.iter().map(|r| (full.clone(), r.clone())));
                }
            }
        }
    }
    out
}

/// The part of `resources` that belongs to a service.
fn reach(resources: &Spec<String>, service: &str) -> Vec<String> {
    let prefix = format!("arn:noglobe:{service}:::");
    let all = match service {
        "admin" => action::ADMIN_RESOURCE.to_string(),
        _ => format!("{prefix}*"),
    };
    let Spec::Is(patterns) = resources else {
        return vec![all];
    };
    if patterns.iter().any(|p| glob::simple_match(p, &all, false)) {
        return vec![all];
    }
    // A pattern is "*" or names its service; the deployment is one resource.
    let own = |p: &&String| service != "admin" && p.starts_with(&prefix);
    patterns.iter().filter(own).cloned().collect()
}

/// Does `set` allow `action` on everything that the pattern `resource` can
/// stand for? Tried with the pattern itself and with nothing and something in
/// place of its wildcards, so that `team-?` does not pass for `team-*`.
#[must_use]
pub fn holds(
    set: &PolicySet<'_>,
    principal: &Principal,
    context: &Context,
    action: &str,
    resource: &str,
) -> bool {
    let nothing = resource.replace('*', "").replace('?', "x");
    let something = resource.replace('*', "x/x").replace('?', "x");
    [resource, &nothing, &something].iter().all(|r| {
        let request = Request {
            principal: Some(principal),
            action,
            resource: r,
            context,
        };
        evaluate(set, &request).allowed
    })
}

fn statement_matches(st: &Statement, req: &Request<'_>) -> bool {
    let user = req.principal.map(|p| p.user_name.clone());
    let var = move |name: &str| match name {
        "aws:username" => user.clone(),
        _ => None,
    };
    let action_hit = |pats: &[String]| pats.iter().any(|p| glob::simple_match(p, req.action, true));
    let action_ok = match &st.actions {
        Spec::Is(p) => action_hit(p),
        Spec::Not(p) => !action_hit(p),
    };
    if !action_ok {
        return false;
    }
    let resource_hit = |pats: &[String]| {
        pats.iter()
            .any(|p| glob::compile(p, &var).is_some_and(|t| glob::matches(&t, req.resource, false)))
    };
    let resource_ok = match &st.resources {
        Spec::Is(p) => resource_hit(p),
        Spec::Not(p) => !resource_hit(p),
    };
    if !resource_ok {
        return false;
    }
    if let Some(spec) = &st.principals {
        let hit = |pats: &[PrincipalPattern]| {
            pats.iter().any(|p| match p {
                PrincipalPattern::Any => true,
                PrincipalPattern::User(pat) => req.principal.is_some_and(|pr| {
                    glob::compile(pat, &var).is_some_and(|t| glob::matches(&t, &pr.arn(), false))
                }),
            })
        };
        let ok = match spec {
            Spec::Is(p) => hit(p),
            Spec::Not(p) => !hit(p),
        };
        if !ok {
            return false;
        }
    }
    st.conditions
        .iter()
        .all(|c| c.eval(req.context.get(&c.key), &var))
}
