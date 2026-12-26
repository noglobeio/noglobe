//! Policy language: validation errors, evaluation scenarios, properties.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use noglobe_iam::policy::eval::Source;
use noglobe_iam::policy::{
    Context, Effect, Named, Policy, PolicyKind, PolicySet, Principal, Reason, Request, builtin,
    evaluate,
};
use proptest::prelude::*;

fn id(json: &str) -> Policy {
    Policy::parse(json, PolicyKind::Identity).unwrap()
}

fn ask(
    set: &PolicySet<'_>,
    user: Option<&str>,
    action: &str,
    resource: &str,
    ctx: &Context,
) -> noglobe_iam::policy::Decision {
    let p = user.map(|u| Principal {
        user_name: u.into(),
    });
    evaluate(
        set,
        &Request {
            principal: p.as_ref(),
            action,
            resource,
            context: ctx,
        },
    )
}

#[test]
fn builtins_parse() {
    for (name, doc) in builtin::ALL {
        Policy::parse(doc, PolicyKind::Identity).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn rejects_with_precise_paths() {
    let cases = [
        (r#"{"Statement":[]}"#, "$.Version"),
        (
            r#"{"Version":"2008-10-17","Statement":{"Effect":"Allow","Action":"s3:*","Resource":"*"}}"#,
            "$.Version",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":{"Effect":"Allow","Action":"s3:*","Resource":"*","Foo":1}}"#,
            "$.Statement[0].Foo",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":{"Effect":"allow","Action":"s3:*","Resource":"*"}}"#,
            "$.Statement[0].Effect",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:GetObjekt","Resource":"*"}]}"#,
            "$.Statement[0].Action",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","NotAction":"s3:*","Resource":"*"}]}"#,
            "$.Statement[0]",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"arn:noglobe:ec2:::x"}]}"#,
            "$.Statement[0].Resource",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"arn:noglobe:s3:us-east-1::x"}]}"#,
            "$.Statement[0].Resource",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"*","Principal":"*"}]}"#,
            "$.Statement[0]",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"*","Condition":{"StringEquals":{"aws:Bogus":"x"}}}]}"#,
            "$.Statement[0].Condition.StringEquals.aws:Bogus",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"*","Condition":{"StringEqualz":{"aws:username":"x"}}}]}"#,
            "$.Statement[0].Condition.StringEqualz",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Sid":"A","Effect":"Allow","Action":"s3:*","Resource":"*"},{"Sid":"A","Effect":"Deny","Action":"s3:*","Resource":"*"}]}"#,
            "$.Statement[1].Sid",
        ),
        (
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"arn:noglobe:s3:::${aws:userid}"}]}"#,
            "$.Statement[0].Resource",
        ),
        ("not json", "$"),
    ];
    for (doc, path) in cases {
        let e = Policy::parse(doc, PolicyKind::Identity).expect_err(doc);
        assert_eq!(e.path, path, "{doc}: {e}");
    }
    let big = format!(
        r#"{{"Version":"2012-10-17","Statement":[{{"Sid":"{}","Effect":"Allow","Action":"s3:*","Resource":"*"}}]}}"#,
        "a".repeat(7000)
    );
    assert!(
        Policy::parse(&big, PolicyKind::Identity).is_err(),
        "identity size limit"
    );
    assert!(
        Policy::parse(&big, PolicyKind::Bucket).is_err(),
        "bucket statements need Principal"
    );
    // Bucket policies need principals and only s3 resources.
    let e = Policy::parse(r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:*","Resource":"*"}]}"#, PolicyKind::Bucket)
        .unwrap_err();
    assert_eq!(e.path, "$.Statement[0]");
    let e = Policy::parse(
        r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":"*","Action":"s3:*","Resource":"arn:noglobe:iam:::user/x"}]}"#,
        PolicyKind::Bucket,
    )
    .unwrap_err();
    assert_eq!(e.path, "$.Statement[0].Resource");
}

#[test]
fn aws_s3_arn_alias_is_accepted() {
    let p = id(
        r#"{"Version":"2012-10-17","Statement":{"Effect":"Allow","Action":"s3:GetObject","Resource":"arn:aws:s3:::reports/*"}}"#,
    );
    let set = PolicySet {
        identity: vec![Named {
            name: "p",
            policy: &p,
        }],
        ..Default::default()
    };
    assert!(
        ask(
            &set,
            Some("u"),
            "s3:GetObject",
            "arn:noglobe:s3:::reports/q1.csv",
            &Context::new()
        )
        .allowed
    );
}

#[test]
fn per_user_home_prefix() {
    let p = id(r#"{"Version":"2012-10-17","Statement":[
        {"Sid":"List","Effect":"Allow","Action":"s3:ListBucket","Resource":"arn:noglobe:s3:::home",
         "Condition":{"StringLike":{"s3:prefix":["${aws:username}/*"]}}},
        {"Sid":"Rw","Effect":"Allow","Action":["s3:GetObject","s3:PutObject"],"Resource":"arn:noglobe:s3:::home/${aws:username}/*"}]}"#);
    let set = PolicySet {
        identity: vec![Named {
            name: "home",
            policy: &p,
        }],
        ..Default::default()
    };
    let none = Context::new();
    assert!(
        ask(
            &set,
            Some("alice"),
            "s3:PutObject",
            "arn:noglobe:s3:::home/alice/a.txt",
            &none
        )
        .allowed
    );
    assert!(
        !ask(
            &set,
            Some("alice"),
            "s3:PutObject",
            "arn:noglobe:s3:::home/bob/a.txt",
            &none
        )
        .allowed
    );
    assert!(
        !ask(
            &set,
            Some("alice"),
            "s3:DeleteObject",
            "arn:noglobe:s3:::home/alice/a.txt",
            &none
        )
        .allowed
    );
    let ok = Context::new().with("s3:prefix", "alice/docs/");
    let bad = Context::new().with("s3:prefix", "bob/");
    assert!(
        ask(
            &set,
            Some("alice"),
            "s3:ListBucket",
            "arn:noglobe:s3:::home",
            &ok
        )
        .allowed
    );
    assert!(
        !ask(
            &set,
            Some("alice"),
            "s3:ListBucket",
            "arn:noglobe:s3:::home",
            &bad
        )
        .allowed
    );
    assert!(
        !ask(
            &set,
            Some("alice"),
            "s3:ListBucket",
            "arn:noglobe:s3:::home",
            &none
        )
        .allowed
    );
    // A user literally named "*" gains nothing.
    assert!(
        !ask(
            &set,
            Some("*"),
            "s3:GetObject",
            "arn:noglobe:s3:::home/alice/a.txt",
            &none
        )
        .allowed
    );
}

#[test]
fn explicit_deny_and_conditions() {
    let allow = id(builtin::READ_WRITE);
    let deny = id(
        r#"{"Version":"2012-10-17","Statement":[{"Sid":"NoPlainHttp","Effect":"Deny","Action":"s3:*","Resource":"*",
        "Condition":{"Bool":{"aws:SecureTransport":"false"}}},
        {"Sid":"OfficeOnly","Effect":"Deny","NotAction":"s3:GetObject","Resource":"*","Condition":{"NotIpAddress":{"aws:SourceIp":"10.0.0.0/8"}}}]}"#,
    );
    let set = PolicySet {
        identity: vec![
            Named {
                name: "ReadWrite",
                policy: &allow,
            },
            Named {
                name: "guard",
                policy: &deny,
            },
        ],
        ..Default::default()
    };
    let office_tls = Context::new()
        .with("aws:SecureTransport", "true")
        .with("aws:SourceIp", "10.2.3.4");
    let home_tls = Context::new()
        .with("aws:SecureTransport", "true")
        .with("aws:SourceIp", "203.0.113.9");
    let office_plain = Context::new()
        .with("aws:SecureTransport", "false")
        .with("aws:SourceIp", "10.2.3.4");
    let r = "arn:noglobe:s3:::b/k";
    assert!(ask(&set, Some("u"), "s3:PutObject", r, &office_tls).allowed);
    assert!(ask(&set, Some("u"), "s3:GetObject", r, &home_tls).allowed);
    let d = ask(&set, Some("u"), "s3:PutObject", r, &home_tls);
    assert_eq!(d.reason, Reason::ExplicitDeny);
    assert!(
        d.matched
            .iter()
            .any(|m| m.sid.as_deref() == Some("OfficeOnly") && m.effect == Effect::Deny)
    );
    assert_eq!(
        ask(&set, Some("u"), "s3:GetObject", r, &office_plain).reason,
        Reason::ExplicitDeny
    );
}

#[test]
fn bucket_policy_principals_and_anonymous() {
    let bp = Policy::parse(
        r#"{"Version":"2012-10-17","Statement":[
            {"Sid":"PublicRead","Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::site/*"},
            {"Sid":"Uploader","Effect":"Allow","Principal":{"AWS":["arn:noglobe:iam:::user/ci-*"]},"Action":"s3:PutObject","Resource":"arn:noglobe:s3:::site/*"},
            {"Sid":"NoDeleteExceptAdmin","Effect":"Deny","NotPrincipal":{"AWS":"arn:noglobe:iam:::user/admin"},"Action":"s3:DeleteObject","Resource":"arn:noglobe:s3:::site/*"}]}"#,
        PolicyKind::Bucket,
    )
    .unwrap();
    let rw = id(builtin::READ_WRITE);
    let r = "arn:noglobe:s3:::site/index.html";
    let none = Context::new();
    let bucket_only = PolicySet {
        bucket: Some(Named {
            name: "site",
            policy: &bp,
        }),
        ..Default::default()
    };
    assert!(
        ask(&bucket_only, None, "s3:GetObject", r, &none).allowed,
        "anonymous public read"
    );
    assert!(!ask(&bucket_only, None, "s3:PutObject", r, &none).allowed);
    assert!(ask(&bucket_only, Some("ci-main"), "s3:PutObject", r, &none).allowed);
    assert!(!ask(&bucket_only, Some("dev"), "s3:PutObject", r, &none).allowed);
    let with_rw = PolicySet {
        identity: vec![Named {
            name: "ReadWrite",
            policy: &rw,
        }],
        bucket: Some(Named {
            name: "site",
            policy: &bp,
        }),
        session: None,
    };
    assert_eq!(
        ask(&with_rw, Some("dev"), "s3:DeleteObject", r, &none).reason,
        Reason::ExplicitDeny
    );
    assert!(ask(&with_rw, Some("admin"), "s3:DeleteObject", r, &none).allowed);
}

#[test]
fn session_policy_only_narrows() {
    let rw = id(builtin::READ_WRITE);
    let ro_session = id(builtin::READ_ONLY);
    let set = PolicySet {
        identity: vec![Named {
            name: "ReadWrite",
            policy: &rw,
        }],
        session: Some(Named {
            name: "session",
            policy: &ro_session,
        }),
        bucket: None,
    };
    let none = Context::new();
    assert!(
        ask(
            &set,
            Some("u"),
            "s3:GetObject",
            "arn:noglobe:s3:::b/k",
            &none
        )
        .allowed
    );
    assert_eq!(
        ask(
            &set,
            Some("u"),
            "s3:PutObject",
            "arn:noglobe:s3:::b/k",
            &none
        )
        .reason,
        Reason::SessionPolicyDenied
    );
    // A broad session policy cannot grant what the identity lacks.
    let admin_session = id(builtin::CONSOLE_ADMIN);
    let ro = id(builtin::READ_ONLY);
    let set = PolicySet {
        identity: vec![Named {
            name: "ReadOnly",
            policy: &ro,
        }],
        session: Some(Named {
            name: "session",
            policy: &admin_session,
        }),
        bucket: None,
    };
    let d = ask(
        &set,
        Some("u"),
        "iam:CreateUser",
        "arn:noglobe:iam:::user/x",
        &none,
    );
    assert_eq!(d.reason, Reason::ImplicitDeny);
    assert!(d.matched.iter().all(|m| m.source == Source::Session));
}

// ---------- properties ----------

const ACTIONS: &[&str] = &[
    "s3:GetObject",
    "s3:PutObject",
    "s3:DeleteObject",
    "s3:ListBucket",
    "iam:CreateUser",
    "admin:ServerInfo",
];
const RESOURCES: &[&str] = &[
    "arn:noglobe:s3:::a/x",
    "arn:noglobe:s3:::a",
    "arn:noglobe:s3:::b/y",
    "arn:noglobe:iam:::user/x",
    "*",
];

fn stmt() -> impl Strategy<Value = String> {
    (
        any::<bool>(),
        prop::sample::subsequence(ACTIONS.to_vec(), 1..3),
        prop::sample::select(vec![
            "arn:noglobe:s3:::a/*",
            "arn:noglobe:s3:::*",
            "*",
            "arn:noglobe:s3:::a",
            "arn:noglobe:iam:::*",
        ]),
    )
        .prop_map(|(allow, acts, res)| {
            let acts: Vec<String> = acts.iter().map(|a| format!("{a:?}")).collect();
            format!(
                r#"{{"Effect":"{}","Action":[{}],"Resource":"{res}"}}"#,
                if allow { "Allow" } else { "Deny" },
                acts.join(",")
            )
        })
}

fn doc() -> impl Strategy<Value = String> {
    prop::collection::vec(stmt(), 1..4).prop_map(|s| {
        format!(
            r#"{{"Version":"2012-10-17","Statement":[{}]}}"#,
            s.join(",")
        )
    })
}

proptest! {
    /// Adding a matching Deny statement always yields a denial.
    #[test]
    fn explicit_deny_wins(docs in prop::collection::vec(doc(), 1..4), a in 0..ACTIONS.len(), r in 0..RESOURCES.len()) {
        let mut policies: Vec<Policy> = docs.iter().map(|d| id(d)).collect();
        let deny = format!(r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Deny","Action":"{}","Resource":"*"}}]}}"#, ACTIONS[a]);
        policies.push(id(&deny));
        let named: Vec<Named<'_>> = policies.iter().map(|p| Named { name: "p", policy: p }).collect();
        let set = PolicySet { identity: named, ..Default::default() };
        let d = ask(&set, Some("u"), ACTIONS[a], RESOURCES[r], &Context::new());
        prop_assert!(!d.allowed);
        prop_assert_eq!(d.reason, Reason::ExplicitDeny);
    }

    /// With a session policy, allowed ⇒ allowed without it (never widens).
    #[test]
    fn session_never_widens(idd in doc(), sess in doc(), a in 0..ACTIONS.len(), r in 0..RESOURCES.len()) {
        let ip = id(&idd);
        let sp = id(&sess);
        let base = PolicySet { identity: vec![Named { name: "i", policy: &ip }], ..Default::default() };
        let narrowed = PolicySet { identity: vec![Named { name: "i", policy: &ip }], session: Some(Named { name: "s", policy: &sp }), bucket: None };
        let ctx = Context::new();
        let with = ask(&narrowed, Some("u"), ACTIONS[a], RESOURCES[r], &ctx).allowed;
        let without = ask(&base, Some("u"), ACTIONS[a], RESOURCES[r], &ctx).allowed;
        prop_assert!(!with || without);
    }

    /// Parsing never panics on arbitrary input.
    #[test]
    fn parse_never_panics(s in "\\PC{0,400}") {
        let _ = Policy::parse(&s, PolicyKind::Identity);
        let _ = Policy::parse(&s, PolicyKind::Bucket);
    }
}

/// A right on some users does not cover the same right on more of them.
#[test]
fn rights_are_compared_with_their_resources() {
    use noglobe_iam::policy::{holds, rights};
    let policy = |resource: &str| {
        let doc = serde_json::json!({"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "iam:SetUserPassword", "Resource": resource}]});
        Policy::parse(&doc.to_string(), PolicyKind::Identity).unwrap()
    };
    let covers = |own: &str, given: &str| {
        let own = policy(own);
        let set = PolicySet {
            identity: vec![Named {
                name: "own",
                policy: &own,
            }],
            ..Default::default()
        };
        let me = Principal {
            user_name: "ivy".into(),
        };
        let given = rights(&policy(given), &["iam", "admin"], false);
        assert_eq!(given.len(), 1);
        given
            .iter()
            .all(|(a, r)| holds(&set, &me, &Context::new(), a, r))
    };
    let user = |n: &str| format!("arn:noglobe:iam:::user/{n}");
    assert!(covers("*", "*"));
    assert!(covers("arn:noglobe:iam:::*", "*"));
    assert!(covers(&user("team-*"), &user("team-*")));
    assert!(covers(&user("team-*"), &user("team-a*")));
    assert!(covers(&user("team-*"), &user("team-7")));
    assert!(!covers(&user("team-*"), &user("*")));
    assert!(!covers(&user("team-?"), &user("team-*")));
    assert!(!covers(&user("team-7"), &user("team-?")));
    assert!(!covers(&user("*"), "arn:noglobe:iam:::*"));
}
