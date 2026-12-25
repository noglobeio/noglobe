//! IAM commands through a single-voter group: invariants and protections.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use noglobe_core::time::Timestamp;
use noglobe_iam::model::{
    AccessKeyRecord, KeyStatus, MfaDevice, MfaKind, PolicyRecord, PolicyVersion, SessionRecord,
    Target, UserRecord, UserStatus,
};
use noglobe_iam::policy::builtin;
use noglobe_meta::iam::IamCommand as C;
use noglobe_meta::network::LocalRouter;
use noglobe_meta::{Command, CommandError, MetaGroup, Outcome};

async fn iam(g: &MetaGroup, c: C) -> Result<Outcome, CommandError> {
    g.write(Command::Iam(c)).await.unwrap()
}

fn root() -> UserRecord {
    let mut r = UserRecord::new("root", Timestamp(1));
    r.is_root = true;
    r.password_hash = Some("$argon2id$fake".into());
    r
}

fn builtins() -> Vec<PolicyRecord> {
    builtin::ALL
        .iter()
        .map(|(n, d)| PolicyRecord {
            name: (*n).into(),
            builtin: true,
            created_at: Timestamp(1),
            versions: vec![PolicyVersion {
                created_at: Timestamp(1),
                document: (*d).into(),
            }],
        })
        .collect()
}

fn key(id: &str, owner: &str, session_policy: Option<&str>) -> Box<AccessKeyRecord> {
    Box::new(AccessKeyRecord {
        access_key_id: id.into(),
        owner: owner.into(),
        sealed_secret: vec![1, 2, 3],
        status: KeyStatus::Active,
        created_at: Timestamp(2),
        expires_at: None,
        session_policy: session_policy.map(Into::into),
        description: String::new(),
    })
}

fn session(byte: u8, user: &str, expires: i64) -> Box<SessionRecord> {
    Box::new(SessionRecord {
        digest: [byte; 32],
        csrf_digest: [0; 32],
        user: user.into(),
        created_at: Timestamp(10),
        last_seen: Timestamp(10),
        expires_at: Timestamp(expires),
        mfa_satisfied: true,
        source_ip: "127.0.0.1".into(),
        user_agent: "test".into(),
    })
}

async fn setup() -> (tempfile::TempDir, MetaGroup) {
    let d = tempfile::tempdir().unwrap();
    let router = LocalRouter::new();
    let g = open(d.path(), 1, &fast_config(), &router).await;
    g.initialize_single().await.unwrap();
    (d, g)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bootstrap_once_and_root_protections() {
    let (_d, g) = setup().await;
    assert!(!g.read(|v| v.is_bootstrapped()).await.unwrap());
    let mut not_root = root();
    not_root.is_root = false;
    assert!(matches!(
        iam(
            &g,
            C::Bootstrap {
                root: Box::new(not_root),
                builtin_policies: builtins(),
                key_check: vec![1]
            }
        )
        .await,
        Err(CommandError::IamInvalid(_))
    ));
    iam(
        &g,
        C::Bootstrap {
            root: Box::new(root()),
            builtin_policies: builtins(),
            key_check: vec![1],
        },
    )
    .await
    .unwrap();
    assert_eq!(
        iam(
            &g,
            C::Bootstrap {
                root: Box::new(root()),
                builtin_policies: builtins(),
                key_check: vec![1]
            }
        )
        .await,
        Err(CommandError::AlreadyBootstrapped)
    );
    assert!(g.read(|v| v.is_bootstrapped()).await.unwrap());
    assert_eq!(
        g.read(|v| v.policies()).await.unwrap().len(),
        builtin::ALL.len()
    );
    assert!(matches!(
        iam(
            &g,
            C::DeleteUser {
                name: "root".into()
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));
    assert!(matches!(
        iam(
            &g,
            C::SetUserStatus {
                name: "root".into(),
                status: UserStatus::Disabled
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));
    let mut fake_root = UserRecord::new("evil", Timestamp(2));
    fake_root.is_root = true;
    assert!(matches!(
        iam(
            &g,
            C::CreateUser {
                user: Box::new(fake_root)
            }
        )
        .await,
        Err(CommandError::IamInvalid(_))
    ));
    // Built-ins are read-only.
    let r = iam(
        &g,
        C::PutPolicy {
            name: "ReadOnly".into(),
            document: builtin::READ_WRITE.into(),
            at: Timestamp(3),
        },
    )
    .await;
    assert!(matches!(r, Err(CommandError::IamConflict(_))));
    assert!(matches!(
        iam(
            &g,
            C::DeletePolicy {
                name: "ReadOnly".into()
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn users_groups_policies() {
    let (_d, g) = setup().await;
    iam(
        &g,
        C::Bootstrap {
            root: Box::new(root()),
            builtin_policies: builtins(),
            key_check: vec![1],
        },
    )
    .await
    .unwrap();
    let mut alice = UserRecord::new("alice", Timestamp(2));
    alice.policies.insert("NoSuchPolicy".into());
    assert!(matches!(
        iam(
            &g,
            C::CreateUser {
                user: Box::new(alice.clone())
            }
        )
        .await,
        Err(CommandError::IamNotFound(_))
    ));
    alice.policies.clear();
    iam(
        &g,
        C::CreateUser {
            user: Box::new(alice.clone()),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        iam(
            &g,
            C::CreateUser {
                user: Box::new(alice)
            }
        )
        .await,
        Err(CommandError::IamAlreadyExists(_))
    ));
    assert!(matches!(
        iam(
            &g,
            C::CreateUser {
                user: Box::new(UserRecord::new("bad/name", Timestamp(2)))
            }
        )
        .await,
        Err(CommandError::IamInvalid(_))
    ));

    // Managed policy with versions; invalid documents rejected inside the commit.
    let bad = r#"{"Version":"2012-10-17","Statement":{"Effect":"Allow","Action":"s3:Nope","Resource":"*"}}"#;
    assert!(matches!(
        iam(
            &g,
            C::PutPolicy {
                name: "Reports".into(),
                document: bad.into(),
                at: Timestamp(3)
            }
        )
        .await,
        Err(CommandError::IamInvalid(_))
    ));
    for i in 0..7 {
        iam(
            &g,
            C::PutPolicy {
                name: "Reports".into(),
                document: builtin::READ_ONLY.into(),
                at: Timestamp(10 + i),
            },
        )
        .await
        .unwrap();
    }
    let p = g.read(|v| v.policy("Reports")).await.unwrap().unwrap();
    assert_eq!(p.versions.len(), 5, "version history capped");
    assert_eq!(p.versions.last().unwrap().created_at, Timestamp(16));

    iam(
        &g,
        C::CreateGroup {
            name: "analysts".into(),
            at: Timestamp(4),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::AddUserToGroup {
            user: "alice".into(),
            group: "analysts".into(),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::AttachPolicy {
            target: Target::Group("analysts".into()),
            policy: "Reports".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        iam(
            &g,
            C::DeletePolicy {
                name: "Reports".into()
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));
    assert!(matches!(
        iam(
            &g,
            C::DeleteGroup {
                name: "analysts".into()
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));
    let u = g.read(|v| v.user("alice")).await.unwrap().unwrap();
    assert!(u.groups.contains("analysts"));
    let grp = g.read(|v| v.group("analysts")).await.unwrap().unwrap();
    assert!(grp.members.contains("alice"));

    // Deleting a user removes memberships.
    iam(
        &g,
        C::DeleteUser {
            name: "alice".into(),
        },
    )
    .await
    .unwrap();
    assert!(
        g.read(|v| v.group("analysts"))
            .await
            .unwrap()
            .unwrap()
            .members
            .is_empty()
    );
    iam(
        &g,
        C::DetachPolicy {
            target: Target::Group("analysts".into()),
            policy: "Reports".into(),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::DeletePolicy {
            name: "Reports".into(),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::DeleteGroup {
            name: "analysts".into(),
        },
    )
    .await
    .unwrap();
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_keys() {
    let (_d, g) = setup().await;
    iam(
        &g,
        C::Bootstrap {
            root: Box::new(root()),
            builtin_policies: builtins(),
            key_check: vec![1],
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::CreateUser {
            user: Box::new(UserRecord::new("ci", Timestamp(2))),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        iam(
            &g,
            C::CreateAccessKey {
                key: key("NK1", "ghost", None)
            }
        )
        .await,
        Err(CommandError::IamNotFound(_))
    ));
    iam(
        &g,
        C::CreateAccessKey {
            key: key("NK1", "ci", None),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::CreateAccessKey {
            key: key("NK2", "ci", None),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        iam(
            &g,
            C::CreateAccessKey {
                key: key("NK3", "ci", None)
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));
    // Service accounts are not limited, but their session policy must be valid.
    iam(
        &g,
        C::CreateAccessKey {
            key: key("NK4", "ci", Some(builtin::READ_ONLY)),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        iam(
            &g,
            C::CreateAccessKey {
                key: key("NK5", "ci", Some("{}"))
            }
        )
        .await,
        Err(CommandError::IamInvalid(_))
    ));
    assert!(matches!(
        iam(
            &g,
            C::CreateAccessKey {
                key: key("NK1", "ci", Some(builtin::READ_ONLY))
            }
        )
        .await,
        Err(CommandError::IamAlreadyExists(_))
    ));
    assert_eq!(g.read(|v| v.access_keys_of("ci")).await.unwrap().len(), 3);
    // A user with keys cannot be deleted.
    assert!(matches!(
        iam(&g, C::DeleteUser { name: "ci".into() }).await,
        Err(CommandError::IamConflict(_))
    ));
    iam(
        &g,
        C::SetAccessKeyStatus {
            access_key_id: "NK1".into(),
            status: KeyStatus::Inactive,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        g.read(|v| v.access_key("NK1"))
            .await
            .unwrap()
            .unwrap()
            .status,
        KeyStatus::Inactive
    );
    for id in ["NK1", "NK2", "NK4"] {
        iam(
            &g,
            C::DeleteAccessKey {
                access_key_id: id.into(),
            },
        )
        .await
        .unwrap();
    }
    iam(&g, C::DeleteUser { name: "ci".into() }).await.unwrap();
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mfa_replay_recovery_and_lockout() {
    let (_d, g) = setup().await;
    iam(
        &g,
        C::Bootstrap {
            root: Box::new(root()),
            builtin_policies: builtins(),
            key_check: vec![1],
        },
    )
    .await
    .unwrap();
    let device = MfaDevice {
        id: "totp1".into(),
        kind: MfaKind::Totp,
        sealed_secret: vec![9],
        created_at: Timestamp(3),
        last_step: None,
    };
    iam(
        &g,
        C::AddMfaDevice {
            user: "root".into(),
            device: Box::new(device.clone()),
            recovery_codes: vec![[7; 32], [8; 32]],
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        iam(
            &g,
            C::AddMfaDevice {
                user: "root".into(),
                device: Box::new(device),
                recovery_codes: vec![]
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));
    let step = |s| C::UseTotpStep {
        user: "root".into(),
        device_id: "totp1".into(),
        step: s,
    };
    iam(&g, step(100)).await.unwrap();
    assert!(
        matches!(iam(&g, step(100)).await, Err(CommandError::IamConflict(_))),
        "same step replayed"
    );
    assert!(
        matches!(iam(&g, step(99)).await, Err(CommandError::IamConflict(_))),
        "older step"
    );
    iam(&g, step(101)).await.unwrap();
    let rc = |d| C::UseRecoveryCode {
        user: "root".into(),
        digest: d,
    };
    iam(&g, rc([7; 32])).await.unwrap();
    assert!(
        matches!(
            iam(&g, rc([7; 32])).await,
            Err(CommandError::IamNotFound(_))
        ),
        "single use"
    );

    let fail = |t| C::RecordLoginFailure {
        user: "root".into(),
        at: Timestamp(t),
        window_nanos: 1000,
        threshold: 3,
        lockout_nanos: 5000,
    };
    assert_eq!(
        iam(&g, fail(10)).await,
        Ok(Outcome::LoginFailure { locked_until: None })
    );
    // Outside the window: the first failure no longer counts.
    assert_eq!(
        iam(&g, fail(2000)).await,
        Ok(Outcome::LoginFailure { locked_until: None })
    );
    assert_eq!(
        iam(&g, fail(2100)).await,
        Ok(Outcome::LoginFailure { locked_until: None })
    );
    assert_eq!(
        iam(&g, fail(2200)).await,
        Ok(Outcome::LoginFailure {
            locked_until: Some(Timestamp(7200))
        })
    );
    assert_eq!(
        g.read(|v| v.user("root"))
            .await
            .unwrap()
            .unwrap()
            .locked_until,
        Some(Timestamp(7200))
    );
    iam(
        &g,
        C::ClearLoginFailures {
            user: "root".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        g.read(|v| v.user("root"))
            .await
            .unwrap()
            .unwrap()
            .locked_until,
        None
    );
    // Unknown users: recorded as nothing, no error (no account enumeration).
    let r = iam(
        &g,
        C::RecordLoginFailure {
            user: "nobody".into(),
            at: Timestamp(1),
            window_nanos: 1,
            threshold: 1,
            lockout_nanos: 1,
        },
    )
    .await;
    assert_eq!(r, Ok(Outcome::Done));
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_revocation_and_expiry() {
    let (_d, g) = setup().await;
    iam(
        &g,
        C::Bootstrap {
            root: Box::new(root()),
            builtin_policies: builtins(),
            key_check: vec![1],
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::CreateUser {
            user: Box::new(UserRecord::new("bob", Timestamp(2))),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::CreateSession {
            session: session(1, "bob", 100),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::CreateSession {
            session: session(2, "bob", 200),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::CreateSession {
            session: session(3, "root", 50),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        iam(
            &g,
            C::CreateSession {
                session: session(4, "ghost", 50)
            }
        )
        .await,
        Err(CommandError::IamNotFound(_))
    ));
    iam(
        &g,
        C::TouchSession {
            digest: [1; 32],
            at: Timestamp(42),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        g.read(|v| v.session(&[1; 32]))
            .await
            .unwrap()
            .unwrap()
            .last_seen,
        Timestamp(42)
    );

    // Password change revokes all of bob's sessions, not root's.
    iam(
        &g,
        C::SetPassword {
            name: "bob".into(),
            password_hash: Some("$argon2id$x".into()),
            at: Timestamp(60),
        },
    )
    .await
    .unwrap();
    assert!(g.read(|v| v.sessions_of("bob")).await.unwrap().is_empty());
    assert_eq!(g.read(|v| v.sessions_of("root")).await.unwrap().len(), 1);

    // Disabling revokes too, and a disabled user cannot get a session.
    iam(
        &g,
        C::CreateSession {
            session: session(5, "bob", 300),
        },
    )
    .await
    .unwrap();
    iam(
        &g,
        C::SetUserStatus {
            name: "bob".into(),
            status: UserStatus::Disabled,
        },
    )
    .await
    .unwrap();
    assert!(g.read(|v| v.session(&[5; 32])).await.unwrap().is_none());
    assert!(matches!(
        iam(
            &g,
            C::CreateSession {
                session: session(6, "bob", 300)
            }
        )
        .await,
        Err(CommandError::IamConflict(_))
    ));

    // Absolute expiry sweep.
    assert_eq!(
        iam(
            &g,
            C::ExpireSessions {
                now: Timestamp(49),
                limit: 10
            }
        )
        .await,
        Ok(Outcome::Expired { count: 0 })
    );
    assert_eq!(
        iam(
            &g,
            C::ExpireSessions {
                now: Timestamp(50),
                limit: 10
            }
        )
        .await,
        Ok(Outcome::Expired { count: 1 })
    );
    assert!(g.read(|v| v.session(&[3; 32])).await.unwrap().is_none());
    g.shutdown().await.unwrap();
}
