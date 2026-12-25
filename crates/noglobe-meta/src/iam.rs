//! IAM commands and their deterministic apply rules (control keyspace,
//! data-model.md §6.1). All validation that depends only on the command and
//! the current state happens here, inside the commit, so it is race-free.

use noglobe_core::time::Timestamp;
use noglobe_iam::model::{
    AccessKeyRecord, ExternalIdentityRecord, GroupRecord, IdentityProviderRecord, KeyStatus,
    MAX_PERSONAL_KEYS, MAX_POLICY_VERSIONS, MfaDevice, PolicyRecord, PolicyVersion, ROOT_USER,
    SessionRecord, Target, UserRecord, UserStatus, validate_name, validate_provider_id,
};
use noglobe_iam::policy::{Policy, PolicyKind};
use redb::ReadableTable;
use serde::{Deserialize, Serialize};
use std::io;

use crate::apply::{Kv, del, get, put, store_err};
use crate::command::{CommandError, CommandResult, Outcome};
use crate::keys::{self, join, join2};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IamCommand {
    /// Create the root user and built-in policies, and record the master-key
    /// check value (a value sealed under the master key, so a server can
    /// verify it was given the right key file). Only once.
    Bootstrap {
        root: Box<UserRecord>,
        builtin_policies: Vec<PolicyRecord>,
        key_check: Vec<u8>,
    },
    CreateUser {
        user: Box<UserRecord>,
    },
    DeleteUser {
        name: String,
    },
    SetUserStatus {
        name: String,
        status: UserStatus,
    },
    /// Set or clear the console password; revokes all of the user's sessions.
    SetPassword {
        name: String,
        password_hash: Option<String>,
        at: Timestamp,
    },
    /// Create a managed policy, or add a new default version.
    PutPolicy {
        name: String,
        document: String,
        at: Timestamp,
    },
    DeletePolicy {
        name: String,
    },
    AttachPolicy {
        target: Target,
        policy: String,
    },
    DetachPolicy {
        target: Target,
        policy: String,
    },
    PutInlinePolicy {
        target: Target,
        name: String,
        document: String,
    },
    DeleteInlinePolicy {
        target: Target,
        name: String,
    },
    CreateGroup {
        name: String,
        at: Timestamp,
    },
    DeleteGroup {
        name: String,
    },
    AddUserToGroup {
        user: String,
        group: String,
    },
    RemoveUserFromGroup {
        user: String,
        group: String,
    },
    CreateAccessKey {
        key: Box<AccessKeyRecord>,
    },
    DeleteAccessKey {
        access_key_id: String,
    },
    SetAccessKeyStatus {
        access_key_id: String,
        status: KeyStatus,
    },
    /// Enroll an MFA device and replace the recovery codes.
    AddMfaDevice {
        user: String,
        device: Box<MfaDevice>,
        recovery_codes: Vec<[u8; 32]>,
    },
    RemoveMfaDevice {
        user: String,
        device_id: String,
    },
    /// Consume a TOTP step (rejects replays of the same or an older step).
    UseTotpStep {
        user: String,
        device_id: String,
        step: u64,
    },
    UseRecoveryCode {
        user: String,
        digest: [u8; 32],
    },
    RecordLoginFailure {
        user: String,
        at: Timestamp,
        window_nanos: i64,
        threshold: u32,
        lockout_nanos: i64,
    },
    ClearLoginFailures {
        user: String,
    },
    CreateSession {
        session: Box<SessionRecord>,
    },
    TouchSession {
        digest: [u8; 32],
        at: Timestamp,
    },
    RevokeSession {
        digest: [u8; 32],
    },
    RevokeUserSessions {
        user: String,
    },
    /// Remove sessions whose absolute expiry is `<= now`, at most `limit`.
    ExpireSessions {
        now: Timestamp,
        limit: u32,
    },
    /// Create or replace. Disabling a provider ends the sessions of its users.
    PutIdentityProvider {
        provider: Box<IdentityProviderRecord>,
        create: bool,
    },
    /// Ends the sessions of the provider's users. Users and links are kept.
    DeleteIdentityProvider {
        id: String,
    },
    /// Resolve a verified external identity to a local user, creating the
    /// user if the provider allows it, and synchronize mapped groups.
    SsoSignIn {
        provider: String,
        issuer: String,
        subject: String,
        /// Name for a new user; ignored when the identity is already linked.
        user_name: String,
        /// Provider groups, already reduced to the ones that are mapped.
        external_groups: std::collections::BTreeSet<String>,
        at: Timestamp,
    },
}

impl IamCommand {
    /// Log-safe name (never includes secrets).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bootstrap { .. } => "Bootstrap",
            Self::CreateUser { .. } => "CreateUser",
            Self::DeleteUser { .. } => "DeleteUser",
            Self::SetUserStatus { .. } => "SetUserStatus",
            Self::SetPassword { .. } => "SetPassword",
            Self::PutPolicy { .. } => "PutPolicy",
            Self::DeletePolicy { .. } => "DeletePolicy",
            Self::AttachPolicy { .. } => "AttachPolicy",
            Self::DetachPolicy { .. } => "DetachPolicy",
            Self::PutInlinePolicy { .. } => "PutInlinePolicy",
            Self::DeleteInlinePolicy { .. } => "DeleteInlinePolicy",
            Self::CreateGroup { .. } => "CreateGroup",
            Self::DeleteGroup { .. } => "DeleteGroup",
            Self::AddUserToGroup { .. } => "AddUserToGroup",
            Self::RemoveUserFromGroup { .. } => "RemoveUserFromGroup",
            Self::CreateAccessKey { .. } => "CreateAccessKey",
            Self::DeleteAccessKey { .. } => "DeleteAccessKey",
            Self::SetAccessKeyStatus { .. } => "SetAccessKeyStatus",
            Self::AddMfaDevice { .. } => "AddMfaDevice",
            Self::RemoveMfaDevice { .. } => "RemoveMfaDevice",
            Self::UseTotpStep { .. } => "UseTotpStep",
            Self::UseRecoveryCode { .. } => "UseRecoveryCode",
            Self::RecordLoginFailure { .. } => "RecordLoginFailure",
            Self::ClearLoginFailures { .. } => "ClearLoginFailures",
            Self::CreateSession { .. } => "CreateSession",
            Self::TouchSession { .. } => "TouchSession",
            Self::RevokeSession { .. } => "RevokeSession",
            Self::RevokeUserSessions { .. } => "RevokeUserSessions",
            Self::ExpireSessions { .. } => "ExpireSessions",
            Self::PutIdentityProvider { .. } => "PutIdentityProvider",
            Self::DeleteIdentityProvider { .. } => "DeleteIdentityProvider",
            Self::SsoSignIn { .. } => "SsoSignIn",
        }
    }
}

pub fn user_key(name: &str) -> Vec<u8> {
    join(keys::IAM_USER, name.as_bytes())
}
pub fn group_key(name: &str) -> Vec<u8> {
    join(keys::IAM_GROUP, name.as_bytes())
}
pub fn policy_key(name: &str) -> Vec<u8> {
    join(keys::IAM_POLICY, name.as_bytes())
}
pub fn access_key_key(id: &str) -> Vec<u8> {
    join(keys::IAM_KEY, id.as_bytes())
}
pub fn key_owner_key(user: &str, id: &str) -> Vec<u8> {
    join2(keys::IAM_KEY_OWNER, user.as_bytes(), id.as_bytes())
}
pub fn provider_key(id: &str) -> Vec<u8> {
    join(keys::IAM_PROVIDER, id.as_bytes())
}
/// The subject is chosen by the provider (any characters), so it is hashed.
pub fn external_key(issuer: &str, subject: &str) -> Vec<u8> {
    let mut h = blake3::Hasher::new();
    h.update(&(issuer.len() as u64).to_be_bytes());
    h.update(issuer.as_bytes());
    h.update(subject.as_bytes());
    join(keys::IAM_EXTERNAL, h.finalize().as_bytes())
}
pub fn external_user_key(user: &str) -> Vec<u8> {
    join(keys::IAM_EXTERNAL_USER, user.as_bytes())
}
pub fn session_key(digest: &[u8; 32]) -> Vec<u8> {
    join(keys::IAM_SESSION, digest)
}
pub fn session_user_key(user: &str, digest: &[u8; 32]) -> Vec<u8> {
    join2(keys::IAM_SESSION_USER, user.as_bytes(), digest)
}
fn session_exp_key(at: Timestamp, digest: &[u8; 32]) -> Vec<u8> {
    [keys::IAM_SESSION_EXP, &keys::ts_be(at), digest].concat()
}

/// Keys (without values) under `prefix`, in order.
fn scan_keys(kv: &Kv<'_>, prefix: &[u8], limit: usize) -> io::Result<Vec<Vec<u8>>> {
    let end = keys::prefix_end(prefix);
    let mut out = Vec::new();
    for item in kv.range(prefix..end.as_slice()).map_err(store_err)? {
        if out.len() >= limit {
            break;
        }
        out.push(item.map_err(store_err)?.0.value().to_vec());
    }
    Ok(out)
}

fn scan_values<T: serde::de::DeserializeOwned>(kv: &Kv<'_>, prefix: &[u8]) -> io::Result<Vec<T>> {
    let end = keys::prefix_end(prefix);
    let mut out = Vec::new();
    for item in kv.range(prefix..end.as_slice()).map_err(store_err)? {
        out.push(crate::codec::decode_value(
            item.map_err(store_err)?.1.value(),
        )?);
    }
    Ok(out)
}

fn not_found(what: impl Into<String>) -> CommandResult {
    Err(CommandError::IamNotFound(what.into()))
}
fn exists(what: impl Into<String>) -> CommandResult {
    Err(CommandError::IamAlreadyExists(what.into()))
}
fn conflict(what: impl Into<String>) -> CommandResult {
    Err(CommandError::IamConflict(what.into()))
}
fn invalid(what: impl Into<String>) -> CommandResult {
    Err(CommandError::IamInvalid(what.into()))
}

fn check_policy(doc: &str) -> Result<(), String> {
    Policy::parse(doc, PolicyKind::Identity)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn revoke_user_sessions(kv: &mut Kv<'_>, user: &str) -> io::Result<()> {
    let prefix = join2(keys::IAM_SESSION_USER, user.as_bytes(), b"");
    for k in scan_keys(kv, &prefix, usize::MAX)? {
        let digest: [u8; 32] = match k[prefix.len()..].try_into() {
            Ok(d) => d,
            Err(_) => return Err(crate::codec::invalid("malformed session index key")),
        };
        revoke_session(kv, &digest)?;
    }
    Ok(())
}

fn revoke_session(kv: &mut Kv<'_>, digest: &[u8; 32]) -> io::Result<bool> {
    let Some(s) = get::<SessionRecord>(kv, &session_key(digest))? else {
        return Ok(false);
    };
    del(kv, &session_key(digest))?;
    del(kv, &session_user_key(&s.user, digest))?;
    del(kv, &session_exp_key(s.expires_at, digest))?;
    Ok(true)
}

/// Load a user or group for a policy attachment change, apply `f`, store.
fn with_target(
    kv: &mut Kv<'_>,
    target: &Target,
    f: impl FnOnce(
        &mut std::collections::BTreeSet<String>,
        &mut std::collections::BTreeMap<String, String>,
    ) -> CommandResult,
) -> io::Result<CommandResult> {
    match target {
        Target::User(n) => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(n))? else {
                return Ok(not_found(format!("user {n}")));
            };
            let r = f(&mut u.policies, &mut u.inline_policies);
            if r.is_ok() {
                put(kv, &user_key(n), &u)?;
            }
            Ok(r)
        }
        Target::Group(n) => {
            let Some(mut g) = get::<GroupRecord>(kv, &group_key(n))? else {
                return Ok(not_found(format!("group {n}")));
            };
            let r = f(&mut g.policies, &mut g.inline_policies);
            if r.is_ok() {
                put(kv, &group_key(n), &g)?;
            }
            Ok(r)
        }
    }
}

fn revoke_provider_sessions(kv: &mut Kv<'_>, provider: &str) -> io::Result<()> {
    for link in scan_values::<ExternalIdentityRecord>(kv, keys::IAM_EXTERNAL)? {
        if link.provider == provider {
            revoke_user_sessions(kv, &link.user)?;
        }
    }
    Ok(())
}

fn put_provider(
    kv: &mut Kv<'_>,
    p: &IdentityProviderRecord,
    create: bool,
) -> io::Result<CommandResult> {
    if let Err(e) = validate_provider_id(&p.id) {
        return Ok(invalid(e));
    }
    let old = get::<IdentityProviderRecord>(kv, &provider_key(&p.id))?;
    match (&old, create) {
        (Some(_), true) => return Ok(exists(format!("identity provider {}", p.id))),
        (None, false) => return Ok(not_found(format!("identity provider {}", p.id))),
        _ => {}
    }
    for g in p.local_groups() {
        if get::<GroupRecord>(kv, &group_key(g))?.is_none() {
            return Ok(not_found(format!("group {g}")));
        }
    }
    let mut p = p.clone();
    if let Some(o) = old {
        p.created_at = o.created_at;
        if !p.enabled || p.issuer != o.issuer || p.client_id != o.client_id {
            revoke_provider_sessions(kv, &p.id)?;
        }
    }
    put(kv, &provider_key(&p.id), &p)?;
    Ok(DONE)
}

fn sso_sign_in(
    kv: &mut Kv<'_>,
    provider: &str,
    issuer: &str,
    subject: &str,
    user_name: &str,
    external_groups: &std::collections::BTreeSet<String>,
    at: Timestamp,
) -> io::Result<CommandResult> {
    // Checked here again: the provider may have changed since the browser
    // was sent to it.
    let Some(p) = get::<IdentityProviderRecord>(kv, &provider_key(provider))?
        .filter(|p| p.enabled && p.issuer == issuer)
    else {
        return Ok(not_found(format!("identity provider {provider}")));
    };
    let key = external_key(issuer, subject);
    let wanted = p.map_groups(external_groups);
    let (mut link, mut user, created) = if let Some(link) = get::<ExternalIdentityRecord>(kv, &key)?
    {
        let Some(user) = get::<UserRecord>(kv, &user_key(&link.user))? else {
            return Ok(not_found(format!("user {}", link.user)));
        };
        (link, user, false)
    } else {
        if !p.create_users || wanted.is_empty() {
            return Ok(not_found("a user for this identity"));
        }
        if let Err(e) = validate_name("user", user_name) {
            return Ok(invalid(e));
        }
        // Never adopt an existing local user by name.
        if user_name.eq_ignore_ascii_case(ROOT_USER)
            || get::<UserRecord>(kv, &user_key(user_name))?.is_some()
        {
            return Ok(exists(format!("user {user_name}")));
        }
        let link = ExternalIdentityRecord {
            provider: provider.to_string(),
            issuer: issuer.to_string(),
            subject: subject.to_string(),
            user: user_name.to_string(),
            managed_groups: std::collections::BTreeSet::new(),
            created_at: at,
            last_login: at,
        };
        (link, UserRecord::new(user_name, at), true)
    };
    if user.is_root {
        return Ok(conflict("the root user cannot sign in externally"));
    }
    if user.status != UserStatus::Active {
        return Ok(conflict("user is disabled"));
    }
    let stale: Vec<String> = link.managed_groups.difference(&wanted).cloned().collect();
    for g in stale {
        link.managed_groups.remove(&g);
        user.groups.remove(&g);
        if let Some(mut rec) = get::<GroupRecord>(kv, &group_key(&g))? {
            rec.members.remove(&user.name);
            put(kv, &group_key(&g), &rec)?;
        }
    }
    for g in wanted {
        // A membership an administrator added by hand stays theirs.
        if user.groups.contains(&g) {
            continue;
        }
        let Some(mut rec) = get::<GroupRecord>(kv, &group_key(&g))? else {
            continue;
        };
        rec.members.insert(user.name.clone());
        put(kv, &group_key(&g), &rec)?;
        user.groups.insert(g.clone());
        link.managed_groups.insert(g);
    }
    link.provider = provider.to_string();
    link.last_login = at;
    put(kv, &user_key(&user.name), &user)?;
    put(kv, &key, &link)?;
    put(kv, &external_user_key(&user.name), &key)?;
    Ok(Ok(Outcome::SignedIn {
        user: user.name,
        created,
    }))
}

const DONE: CommandResult = Ok(Outcome::Done);

#[allow(clippy::too_many_lines)]
pub fn apply(kv: &mut Kv<'_>, cmd: &IamCommand) -> io::Result<CommandResult> {
    use IamCommand as C;
    match cmd {
        C::Bootstrap {
            root,
            builtin_policies,
            key_check,
        } => {
            if kv
                .get(keys::SETTING_BOOTSTRAPPED)
                .map_err(store_err)?
                .is_some()
            {
                return Ok(Err(CommandError::AlreadyBootstrapped));
            }
            if !root.is_root || validate_name("user", &root.name).is_err() {
                return Ok(invalid("bootstrap requires a valid root user"));
            }
            for p in builtin_policies {
                if let Some(doc) = p.current()
                    && let Err(e) = check_policy(doc)
                {
                    return Ok(invalid(format!("built-in policy {}: {e}", p.name)));
                }
                put(kv, &policy_key(&p.name), p)?;
            }
            put(kv, &user_key(&root.name), root.as_ref())?;
            put(kv, keys::SETTING_KEY_CHECK, key_check)?;
            put(kv, keys::SETTING_BOOTSTRAPPED, &root.created_at)?;
            Ok(DONE)
        }
        C::CreateUser { user } => {
            if let Err(e) = validate_name("user", &user.name) {
                return Ok(invalid(e));
            }
            if user.is_root || !user.groups.is_empty() {
                return Ok(invalid("new users cannot be root or start with groups"));
            }
            if kv
                .get(user_key(&user.name).as_slice())
                .map_err(store_err)?
                .is_some()
            {
                return Ok(exists(format!("user {}", user.name)));
            }
            for p in &user.policies {
                if kv
                    .get(policy_key(p).as_slice())
                    .map_err(store_err)?
                    .is_none()
                {
                    return Ok(not_found(format!("policy {p}")));
                }
            }
            for (n, doc) in &user.inline_policies {
                if let Err(e) = check_policy(doc) {
                    return Ok(invalid(format!("inline policy {n}: {e}")));
                }
            }
            put(kv, &user_key(&user.name), user.as_ref())?;
            Ok(DONE)
        }
        C::DeleteUser { name } => {
            let Some(u) = get::<UserRecord>(kv, &user_key(name))? else {
                return Ok(not_found(format!("user {name}")));
            };
            if u.is_root {
                return Ok(conflict("the root user cannot be deleted"));
            }
            if !scan_keys(kv, &join2(keys::IAM_KEY_OWNER, name.as_bytes(), b""), 1)?.is_empty() {
                return Ok(conflict(format!("user {name} still has access keys")));
            }
            for g in &u.groups {
                if let Some(mut gr) = get::<GroupRecord>(kv, &group_key(g))? {
                    gr.members.remove(name);
                    put(kv, &group_key(g), &gr)?;
                }
            }
            // Without this, a later user of the same name would inherit the
            // deleted user's external sign-in.
            let link = external_user_key(name);
            if let Some(k) = get::<Vec<u8>>(kv, &link)? {
                del(kv, &k)?;
                del(kv, &link)?;
            }
            revoke_user_sessions(kv, name)?;
            del(kv, &user_key(name))?;
            Ok(DONE)
        }
        C::SetUserStatus { name, status } => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(name))? else {
                return Ok(not_found(format!("user {name}")));
            };
            if u.is_root && *status == UserStatus::Disabled {
                return Ok(conflict("the root user cannot be disabled"));
            }
            u.status = *status;
            put(kv, &user_key(name), &u)?;
            if *status == UserStatus::Disabled {
                revoke_user_sessions(kv, name)?;
            }
            Ok(DONE)
        }
        C::SetPassword {
            name,
            password_hash,
            at,
        } => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(name))? else {
                return Ok(not_found(format!("user {name}")));
            };
            u.password_hash.clone_from(password_hash);
            u.password_changed_at = Some(*at);
            u.failed_logins.clear();
            u.locked_until = None;
            put(kv, &user_key(name), &u)?;
            revoke_user_sessions(kv, name)?;
            Ok(DONE)
        }
        C::PutPolicy { name, document, at } => {
            if let Err(e) = validate_name("policy", name) {
                return Ok(invalid(e));
            }
            if let Err(e) = check_policy(document) {
                return Ok(invalid(e));
            }
            let version = PolicyVersion {
                created_at: *at,
                document: document.clone(),
            };
            let rec = match get::<PolicyRecord>(kv, &policy_key(name))? {
                Some(p) if p.builtin => {
                    return Ok(conflict(format!("built-in policy {name} is read-only")));
                }
                Some(mut p) => {
                    p.versions.push(version);
                    if p.versions.len() > MAX_POLICY_VERSIONS {
                        p.versions.remove(0);
                    }
                    p
                }
                None => PolicyRecord {
                    name: name.clone(),
                    builtin: false,
                    created_at: *at,
                    versions: vec![version],
                },
            };
            put(kv, &policy_key(name), &rec)?;
            Ok(DONE)
        }
        C::DeletePolicy { name } => {
            let Some(p) = get::<PolicyRecord>(kv, &policy_key(name))? else {
                return Ok(not_found(format!("policy {name}")));
            };
            if p.builtin {
                return Ok(conflict(format!(
                    "built-in policy {name} cannot be deleted"
                )));
            }
            let users: Vec<UserRecord> = scan_values(kv, keys::IAM_USER)?;
            let groups: Vec<GroupRecord> = scan_values(kv, keys::IAM_GROUP)?;
            if users.iter().any(|u| u.policies.contains(name))
                || groups.iter().any(|g| g.policies.contains(name))
            {
                return Ok(conflict(format!("policy {name} is still attached")));
            }
            del(kv, &policy_key(name))?;
            Ok(DONE)
        }
        C::AttachPolicy { target, policy } => {
            if kv
                .get(policy_key(policy).as_slice())
                .map_err(store_err)?
                .is_none()
            {
                return Ok(not_found(format!("policy {policy}")));
            }
            with_target(kv, target, |set, _| {
                set.insert(policy.clone());
                DONE
            })
        }
        C::DetachPolicy { target, policy } => with_target(kv, target, |set, _| {
            if set.remove(policy) {
                DONE
            } else {
                not_found(format!("attachment of policy {policy}"))
            }
        }),
        C::PutInlinePolicy {
            target,
            name,
            document,
        } => {
            if let Err(e) = validate_name("policy", name) {
                return Ok(invalid(e));
            }
            if let Err(e) = check_policy(document) {
                return Ok(invalid(e));
            }
            with_target(kv, target, |_, inline| {
                inline.insert(name.clone(), document.clone());
                DONE
            })
        }
        C::DeleteInlinePolicy { target, name } => with_target(kv, target, |_, inline| {
            if inline.remove(name).is_some() {
                DONE
            } else {
                not_found(format!("inline policy {name}"))
            }
        }),
        C::CreateGroup { name, at } => {
            if let Err(e) = validate_name("group", name) {
                return Ok(invalid(e));
            }
            if kv
                .get(group_key(name).as_slice())
                .map_err(store_err)?
                .is_some()
            {
                return Ok(exists(format!("group {name}")));
            }
            let g = GroupRecord {
                name: name.clone(),
                created_at: *at,
                members: Default::default(),
                policies: Default::default(),
                inline_policies: Default::default(),
            };
            put(kv, &group_key(name), &g)?;
            Ok(DONE)
        }
        C::DeleteGroup { name } => {
            let Some(g) = get::<GroupRecord>(kv, &group_key(name))? else {
                return Ok(not_found(format!("group {name}")));
            };
            if !g.members.is_empty() {
                return Ok(conflict(format!("group {name} still has members")));
            }
            // A later group of the same name must not inherit the mapping.
            for p in scan_values::<IdentityProviderRecord>(kv, keys::IAM_PROVIDER)? {
                if p.local_groups().contains(name.as_str()) {
                    return Ok(conflict(format!(
                        "group {name} is used by identity provider {}",
                        p.id
                    )));
                }
            }
            del(kv, &group_key(name))?;
            Ok(DONE)
        }
        C::AddUserToGroup { user, group } | C::RemoveUserFromGroup { user, group } => {
            let add = matches!(cmd, C::AddUserToGroup { .. });
            let Some(mut u) = get::<UserRecord>(kv, &user_key(user))? else {
                return Ok(not_found(format!("user {user}")));
            };
            let Some(mut g) = get::<GroupRecord>(kv, &group_key(group))? else {
                return Ok(not_found(format!("group {group}")));
            };
            if add {
                u.groups.insert(group.clone());
                g.members.insert(user.clone());
            } else if !(u.groups.remove(group) && g.members.remove(user)) {
                return Ok(not_found(format!("membership of {user} in {group}")));
            }
            put(kv, &user_key(user), &u)?;
            put(kv, &group_key(group), &g)?;
            Ok(DONE)
        }
        C::CreateAccessKey { key } => {
            if get::<UserRecord>(kv, &user_key(&key.owner))?.is_none() {
                return Ok(not_found(format!("user {}", key.owner)));
            }
            if kv
                .get(access_key_key(&key.access_key_id).as_slice())
                .map_err(store_err)?
                .is_some()
            {
                return Ok(exists("access key"));
            }
            if let Some(doc) = &key.session_policy {
                if let Err(e) = check_policy(doc) {
                    return Ok(invalid(format!("session policy: {e}")));
                }
            } else {
                let prefix = join2(keys::IAM_KEY_OWNER, key.owner.as_bytes(), b"");
                let mut personal = 0;
                for k in scan_keys(kv, &prefix, usize::MAX)? {
                    let id = String::from_utf8_lossy(&k[prefix.len()..]).into_owned();
                    if get::<AccessKeyRecord>(kv, &access_key_key(&id))?
                        .is_some_and(|r| r.session_policy.is_none())
                    {
                        personal += 1;
                    }
                }
                if personal >= MAX_PERSONAL_KEYS {
                    return Ok(conflict(format!(
                        "user {} already has {MAX_PERSONAL_KEYS} access keys",
                        key.owner
                    )));
                }
            }
            put(kv, &access_key_key(&key.access_key_id), key.as_ref())?;
            put(kv, &key_owner_key(&key.owner, &key.access_key_id), &())?;
            Ok(DONE)
        }
        C::DeleteAccessKey { access_key_id } => {
            let Some(k) = get::<AccessKeyRecord>(kv, &access_key_key(access_key_id))? else {
                return Ok(not_found("access key"));
            };
            del(kv, &access_key_key(access_key_id))?;
            del(kv, &key_owner_key(&k.owner, access_key_id))?;
            Ok(DONE)
        }
        C::SetAccessKeyStatus {
            access_key_id,
            status,
        } => {
            let Some(mut k) = get::<AccessKeyRecord>(kv, &access_key_key(access_key_id))? else {
                return Ok(not_found("access key"));
            };
            k.status = *status;
            put(kv, &access_key_key(access_key_id), &k)?;
            Ok(DONE)
        }
        C::AddMfaDevice {
            user,
            device,
            recovery_codes,
        } => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(user))? else {
                return Ok(not_found(format!("user {user}")));
            };
            if !u.mfa_devices.is_empty() {
                return Ok(conflict(
                    "an MFA device is already enrolled; remove it first",
                ));
            }
            u.mfa_devices.push(device.as_ref().clone());
            u.recovery_codes.clone_from(recovery_codes);
            put(kv, &user_key(user), &u)?;
            Ok(DONE)
        }
        C::RemoveMfaDevice { user, device_id } => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(user))? else {
                return Ok(not_found(format!("user {user}")));
            };
            let before = u.mfa_devices.len();
            u.mfa_devices.retain(|d| &d.id != device_id);
            if u.mfa_devices.len() == before {
                return Ok(not_found("MFA device"));
            }
            if u.mfa_devices.is_empty() {
                u.recovery_codes.clear();
            }
            put(kv, &user_key(user), &u)?;
            Ok(DONE)
        }
        C::UseTotpStep {
            user,
            device_id,
            step,
        } => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(user))? else {
                return Ok(not_found(format!("user {user}")));
            };
            let Some(d) = u.mfa_devices.iter_mut().find(|d| &d.id == device_id) else {
                return Ok(not_found("MFA device"));
            };
            if d.last_step.is_some_and(|l| *step <= l) {
                return Ok(conflict("TOTP code already used"));
            }
            d.last_step = Some(*step);
            put(kv, &user_key(user), &u)?;
            Ok(DONE)
        }
        C::UseRecoveryCode { user, digest } => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(user))? else {
                return Ok(not_found(format!("user {user}")));
            };
            let before = u.recovery_codes.len();
            u.recovery_codes.retain(|c| c != digest);
            if u.recovery_codes.len() == before {
                return Ok(not_found("recovery code"));
            }
            put(kv, &user_key(user), &u)?;
            Ok(DONE)
        }
        C::RecordLoginFailure {
            user,
            at,
            window_nanos,
            threshold,
            lockout_nanos,
        } => {
            let Some(mut u) = get::<UserRecord>(kv, &user_key(user))? else {
                return Ok(DONE);
            };
            let since = Timestamp(at.0.saturating_sub(*window_nanos));
            u.failed_logins.retain(|t| *t > since);
            u.failed_logins.push(*at);
            let mut locked = None;
            if u.failed_logins.len() >= *threshold as usize {
                let until = Timestamp(at.0.saturating_add(*lockout_nanos));
                u.locked_until = Some(until);
                u.failed_logins.clear();
                locked = Some(until);
            }
            put(kv, &user_key(user), &u)?;
            Ok(Ok(Outcome::LoginFailure {
                locked_until: locked,
            }))
        }
        C::ClearLoginFailures { user } => {
            if let Some(mut u) = get::<UserRecord>(kv, &user_key(user))?
                && (!u.failed_logins.is_empty() || u.locked_until.is_some())
            {
                u.failed_logins.clear();
                u.locked_until = None;
                put(kv, &user_key(user), &u)?;
            }
            Ok(DONE)
        }
        C::CreateSession { session } => {
            match get::<UserRecord>(kv, &user_key(&session.user))? {
                Some(u) if u.status == UserStatus::Active => {}
                Some(_) => return Ok(conflict("user is disabled")),
                None => return Ok(not_found(format!("user {}", session.user))),
            }
            if kv
                .get(session_key(&session.digest).as_slice())
                .map_err(store_err)?
                .is_some()
            {
                return Ok(exists("session"));
            }
            put(kv, &session_key(&session.digest), session.as_ref())?;
            put(kv, &session_user_key(&session.user, &session.digest), &())?;
            put(
                kv,
                &session_exp_key(session.expires_at, &session.digest),
                &(),
            )?;
            Ok(DONE)
        }
        C::TouchSession { digest, at } => {
            if let Some(mut s) = get::<SessionRecord>(kv, &session_key(digest))?
                && *at > s.last_seen
            {
                s.last_seen = *at;
                put(kv, &session_key(digest), &s)?;
            }
            Ok(DONE)
        }
        C::RevokeSession { digest } => {
            revoke_session(kv, digest)?;
            Ok(DONE)
        }
        C::RevokeUserSessions { user } => {
            revoke_user_sessions(kv, user)?;
            Ok(DONE)
        }
        C::PutIdentityProvider { provider, create } => put_provider(kv, provider, *create),
        C::DeleteIdentityProvider { id } => {
            if get::<IdentityProviderRecord>(kv, &provider_key(id))?.is_none() {
                return Ok(not_found(format!("identity provider {id}")));
            }
            revoke_provider_sessions(kv, id)?;
            del(kv, &provider_key(id))?;
            Ok(DONE)
        }
        C::SsoSignIn {
            provider,
            issuer,
            subject,
            user_name,
            external_groups,
            at,
        } => sso_sign_in(
            kv,
            provider,
            issuer,
            subject,
            user_name,
            external_groups,
            *at,
        ),
        C::ExpireSessions { now, limit } => {
            let end = [keys::IAM_SESSION_EXP, &keys::ts_be(*now), &[0xFF; 33]].concat();
            let mut due = Vec::new();
            for item in kv
                .range(keys::IAM_SESSION_EXP..end.as_slice())
                .map_err(store_err)?
            {
                if due.len() >= *limit as usize {
                    break;
                }
                let k = item.map_err(store_err)?.0.value().to_vec();
                let tail = &k[keys::IAM_SESSION_EXP.len() + 8..];
                let digest: [u8; 32] = tail
                    .try_into()
                    .map_err(|_| crate::codec::invalid("malformed session expiry key"))?;
                due.push(digest);
            }
            let count = u32::try_from(due.len()).unwrap_or(u32::MAX);
            for d in &due {
                revoke_session(kv, d)?;
            }
            Ok(Ok(Outcome::Expired { count }))
        }
    }
}
