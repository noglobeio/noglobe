//! Settings of buckets and versions in the S3 API: versioning, object lock,
//! lifecycle rules and encryption.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use noglobe_core::bucket::{
    LOCK_HOLD, LOCK_MODE, LOCK_UNTIL, LifecycleRule, Lock, ObjectLock, Retention, RetentionMode,
    rules_to_json,
};
use noglobe_core::id::VersionId;
use noglobe_core::manifest::{ObjectVersion, VersionBody, VersioningState};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_meta::read::{VersionEntry, VersionPosition};
use noglobe_meta::{Command, LockChange, Setting, WhichVersion};
use noglobe_s3::Code;
use noglobe_s3::settings;
use noglobe_s3::xml::{self, Writer};

use super::{Call, Failure, Outcome, object_arn, owner, xml_response};
use crate::objects::{commit, internal, meta_error};
use crate::state::AppState;

const MAX_SETTINGS: u64 = 1024 * 1024;

/// The null version is the one from before, or without, versioning.
pub(crate) fn version_name(id: Option<VersionId>) -> String {
    id.map_or_else(|| "null".to_string(), |i| i.to_string())
}

pub(crate) fn parse_version(s: &str) -> Outcome<Option<VersionId>> {
    if s == "null" {
        return Ok(None);
    }
    let bad = |_| Failure::new(Code::InvalidArgument, "invalid version id specified");
    s.parse().map(Some).map_err(bad)
}

/// A version and its protection. `None` for `which` is the current one.
/// `versioned`: only buckets with versioning can have locks.
pub(crate) async fn load_version(
    state: &AppState,
    b: &BucketName,
    k: &ObjectKey,
    which: Option<Option<VersionId>>,
    versioned: bool,
) -> Outcome<Option<(ObjectVersion, Lock)>> {
    let (b, k) = (b.clone(), k.clone());
    state
        .meta
        .read(move |v| {
            let found = match which {
                None => v.object(&b, &k)?,
                Some(id) => v.object_version(&b, &k, id)?,
            };
            let Some(o) = found else { return Ok(None) };
            let lock = if versioned {
                v.lock(&b, &k, o.version_id)?
            } else {
                Lock::default()
            };
            Ok(Some((o, lock)))
        })
        .await
        .map_err(meta_error)
}

/// Nodes of an older version would not understand these settings.
pub(crate) fn require_same_version(state: &AppState) -> Outcome<()> {
    let peers = state.cluster.iter().flat_map(|c| c.peers.values());
    let same = |p: &std::sync::Arc<crate::cluster::Peer>| {
        p.info().is_some_and(|i| i.version == noglobe_core::VERSION)
    };
    if peers.into_iter().all(same) {
        return Ok(());
    }
    Err(Failure::new(
        Code::InvalidBucketState,
        "every node of the cluster must have been seen running the same version",
    ))
}

impl Call {
    pub(super) fn version_id(&self) -> Outcome<Option<Option<VersionId>>> {
        self.query.get("versionId").map(parse_version).transpose()
    }

    fn wants_bypass(&self) -> bool {
        self.header("x-amz-bypass-governance-retention")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }

    /// Did the caller ask to ignore governance retention, and may they?
    pub(super) async fn bypass(&self, b: &BucketName, key: &str) -> Outcome<bool> {
        if self.wants_bypass() {
            let arn = object_arn(b, key);
            self.require(Some(b), "BypassGovernanceRetention", &arn)
                .await?;
        }
        Ok(self.wants_bypass())
    }

    /// Lock settings and tags a client sent along with a new object, added to
    /// its headers for the commit.
    pub(super) async fn lock_settings(
        &self,
        b: &BucketName,
        k: &ObjectKey,
        headers: &mut BTreeMap<String, String>,
    ) -> Outcome<()> {
        self.tag_settings(b, k, headers).await?;
        let arn = object_arn(b, k.as_str());
        let bad = |m: &str| Failure::new(Code::InvalidArgument, m);
        match (self.header(LOCK_MODE), self.header(LOCK_UNTIL)) {
            (None, None) => {}
            (Some(mode), Some(until)) => {
                let mode =
                    RetentionMode::parse(mode).ok_or_else(|| bad("unknown object lock mode"))?;
                let until = settings::parse_time(until)
                    .filter(|t| *t > self.state.clock.now())
                    .ok_or_else(|| bad("the retain until date must be in the future"))?;
                self.require(Some(b), "PutObjectRetention", &arn).await?;
                headers.insert(LOCK_MODE.into(), mode.as_str().into());
                headers.insert(LOCK_UNTIL.into(), until.0.to_string());
            }
            _ => {
                return Err(bad(
                    "x-amz-object-lock-mode and x-amz-object-lock-retain-until-date belong together",
                ));
            }
        }
        match self.header(LOCK_HOLD) {
            None => {}
            Some(v @ ("ON" | "OFF")) => {
                self.require(Some(b), "PutObjectLegalHold", &arn).await?;
                headers.insert(LOCK_HOLD.into(), v.into());
            }
            Some(_) => return Err(bad("the legal hold must be ON or OFF")),
        }
        Ok(())
    }

    pub(super) fn audit(&self, event: &str, b: &BucketName, key: Option<&ObjectKey>) {
        let key = key.map(ObjectKey::as_str);
        tracing::info!(target: "audit", event, user = %self.user.name, bucket = %b, key);
    }
}

// ------------------------------------------------------------- versioning

pub(super) async fn get_versioning(c: &Call, b: &BucketName) -> Outcome {
    let rec = c.on_bucket(b, "GetBucketVersioning").await?;
    let mut w = Writer::new("VersioningConfiguration");
    match rec.versioning {
        VersioningState::Unversioned => {}
        VersioningState::Enabled => _ = w.leaf("Status", "Enabled"),
        VersioningState::Suspended => _ = w.leaf("Status", "Suspended"),
    }
    Ok(xml_response(w.finish()))
}

pub(super) async fn put_versioning(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutBucketVersioning").await?;
    let doc = c.payload(body, 64 * 1024)?.collect(64 * 1024).await?;
    set_versioning(&c.state, b, settings::versioning(&doc)?).await?;
    c.audit("s3.bucket.versioning.put", b, None);
    Ok(StatusCode::OK.into_response())
}

pub(crate) async fn set_versioning(state: &AppState, b: &BucketName, enabled: bool) -> Outcome<()> {
    require_same_version(state)?;
    let bucket = b.clone();
    match commit(state, Command::SetVersioning { bucket, enabled }).await {
        Ok(_) => Ok(()),
        // Object lock keeps it from being suspended.
        Err(e) if e.code == Code::InvalidRequest => {
            Err(Failure::new(Code::InvalidBucketState, e.message))
        }
        Err(e) => Err(e),
    }
}

pub(super) async fn list(c: &Call, b: &BucketName) -> Outcome {
    let prefix = c.query.get("prefix").unwrap_or("").to_string();
    let delimiter = c.query.get("delimiter").filter(|d| !d.is_empty());
    let delimiter = delimiter.map(str::to_string);
    let limit = c.limit("max-keys")?;
    let encode = c.encoder()?;
    let scoped = c.listing(&prefix, delimiter.as_deref(), limit);
    scoped.on_bucket(b, "ListBucketVersions").await?;
    let key_marker = c.query.get("key-marker").unwrap_or("").to_string();
    let id_marker = c.query.get("version-id-marker").unwrap_or("").to_string();
    let after = position(&c.state, b, &key_marker, &id_marker).await?;
    let page = {
        let (b, p, d) = (b.clone(), prefix.clone(), delimiter.clone());
        c.state
            .meta
            .read(move |v| {
                if limit == 0 {
                    return Ok(Default::default());
                }
                v.list_versions(&b, &p, d.as_deref(), after.as_ref(), limit)
            })
            .await
            .map_err(meta_error)?
    };
    let mut w = Writer::new("ListVersionsResult");
    w.leaf("Name", b)
        .leaf("Prefix", encode(&prefix))
        .leaf("KeyMarker", encode(&key_marker))
        .leaf("VersionIdMarker", &id_marker);
    if let Some(d) = &delimiter {
        w.leaf("Delimiter", encode(d));
    }
    if c.query.get("encoding-type") == Some("url") {
        w.leaf("EncodingType", "url");
    }
    w.leaf("MaxKeys", limit).leaf("IsTruncated", page.truncated);
    if let Some(p) = page.entries.last().filter(|_| page.truncated) {
        let p = p.position();
        w.leaf("NextKeyMarker", encode(&p.key));
        if let Some(seq) = p.seq {
            w.leaf("NextVersionIdMarker", format!("{seq:016x}"));
        }
    }
    for e in &page.entries {
        let (is_latest, v) = match e {
            VersionEntry::Prefix(p) => {
                w.node("CommonPrefixes", |w| {
                    w.leaf("Prefix", encode(p));
                });
                continue;
            }
            VersionEntry::Version {
                is_latest, version, ..
            } => (is_latest, version),
        };
        let name = match v.body {
            VersionBody::Data(_) => "Version",
            VersionBody::DeleteMarker => "DeleteMarker",
        };
        w.node(name, |w| {
            w.leaf("Key", encode(v.key.as_str()))
                .leaf("VersionId", version_name(v.version_id))
                .leaf("IsLatest", is_latest)
                .leaf("LastModified", xml::timestamp(v.created_at.0));
            if let VersionBody::Data(d) = &v.body {
                w.leaf("ETag", &d.etag)
                    .leaf("Size", d.size())
                    .leaf("StorageClass", "STANDARD");
            }
            owner(w, "Owner");
        });
    }
    Ok(xml_response(w.finish()))
}

/// Where a listing goes on. Our own markers name a position instead of a
/// version, so that a client may delete what it was shown before it asks for
/// the next page. The id of an existing version is understood as well.
async fn position(
    state: &AppState,
    b: &BucketName,
    key: &str,
    version: &str,
) -> Outcome<Option<VersionPosition>> {
    if key.is_empty() {
        if version.is_empty() {
            return Ok(None);
        }
        return Err(Failure::new(
            Code::InvalidArgument,
            "a version-id marker cannot be specified without a key marker",
        ));
    }
    let at = |seq| {
        Some(VersionPosition {
            key: key.to_string(),
            seq,
        })
    };
    if version.is_empty() {
        return Ok(at(None));
    }
    if version.len() == 16
        && let Ok(seq) = u64::from_str_radix(version, 16)
    {
        return Ok(at(Some(seq)));
    }
    let id = parse_version(version)?;
    let (b, k) = (b.clone(), noglobe_s3::uri::object_key(key)?);
    let seq = state
        .meta
        .read(move |v| v.version_seq(&b, &k, id))
        .await
        .map_err(meta_error)?
        .ok_or_else(|| Failure::new(Code::InvalidArgument, "unknown version-id marker"))?;
    Ok(at(Some(seq)))
}

// ------------------------------------------------------------ object lock

pub(super) async fn get_object_lock(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketObjectLockConfiguration").await?;
    let l = object_lock(&c.state, b)
        .await?
        .ok_or(Code::ObjectLockConfigurationNotFoundError)?;
    Ok(xml_response(settings::write_object_lock(&l)))
}

pub(crate) async fn object_lock(state: &AppState, b: &BucketName) -> Outcome<Option<ObjectLock>> {
    let b = b.clone();
    let l = state.meta.read(move |v| v.object_lock(&b)).await;
    l.map_err(meta_error)
}

pub(super) async fn put_object_lock(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutBucketObjectLockConfiguration").await?;
    let doc = c.payload(body, 64 * 1024)?.collect(64 * 1024).await?;
    set_object_lock(&c.state, b, settings::object_lock(&doc)?).await?;
    c.audit("s3.bucket.object_lock.put", b, None);
    Ok(StatusCode::OK.into_response())
}

pub(crate) async fn set_object_lock(
    state: &AppState,
    b: &BucketName,
    lock: ObjectLock,
) -> Outcome<()> {
    require_same_version(state)?;
    let bucket = b.clone();
    commit(state, Command::SetObjectLock { bucket, lock }).await?;
    Ok(())
}

pub(super) async fn create_locked(state: &AppState, name: BucketName) -> Outcome<()> {
    require_same_version(state)?;
    let cmd = Command::CreateLockedBucket {
        name,
        created_at: state.clock.now(),
        default_policy: crate::objects::default_policy(state),
    };
    commit(state, cmd).await?;
    Ok(())
}

/// The version `?retention` and `?legal-hold` are about.
async fn locked_version(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome<(ObjectVersion, Lock)> {
    if object_lock(&c.state, b).await?.is_none() {
        return Err(Failure::new(
            Code::InvalidRequest,
            "the bucket has no object lock configuration",
        ));
    }
    let which = c.version_id()?;
    match load_version(&c.state, b, k, which, true).await? {
        Some((v, _)) if matches!(v.body, VersionBody::DeleteMarker) => {
            Err(Code::MethodNotAllowed.into())
        }
        Some(found) => Ok(found),
        None if which.is_some() => Err(Code::NoSuchVersion.into()),
        None => Err(c.missing_key(b).await),
    }
}

pub(super) async fn get_retention(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome {
    c.on_object(b, k, "GetObjectRetention").await?;
    let (_, lock) = locked_version(c, b, k).await?;
    let r = lock.retention.ok_or(Code::NoSuchObjectLockConfiguration)?;
    let mut w = Writer::new("Retention");
    w.leaf("Mode", r.mode.as_str())
        .leaf("RetainUntilDate", xml::timestamp(r.until.0));
    Ok(xml_response(w.finish()))
}

pub(super) async fn get_legal_hold(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome {
    c.on_object(b, k, "GetObjectLegalHold").await?;
    let (_, lock) = locked_version(c, b, k).await?;
    let mut w = Writer::new("LegalHold");
    w.leaf("Status", if lock.legal_hold { "ON" } else { "OFF" });
    Ok(xml_response(w.finish()))
}

pub(super) async fn put_retention(c: &Call, b: &BucketName, k: &ObjectKey, body: Body) -> Outcome {
    c.on_object(b, k, "PutObjectRetention").await?;
    let doc = c.payload(body, 64 * 1024)?.collect(64 * 1024).await?;
    let r: Option<Retention> = settings::retention(&doc)?;
    if r.is_some_and(|r| r.until <= c.state.clock.now()) {
        return Err(Failure::new(
            Code::InvalidArgument,
            "the retain until date must be in the future",
        ));
    }
    change_lock(c, b, k, LockChange::Retention(r)).await?;
    c.audit("s3.object.retention.put", b, Some(k));
    Ok(StatusCode::OK.into_response())
}

pub(super) async fn put_legal_hold(c: &Call, b: &BucketName, k: &ObjectKey, body: Body) -> Outcome {
    c.on_object(b, k, "PutObjectLegalHold").await?;
    let doc = c.payload(body, 64 * 1024)?.collect(64 * 1024).await?;
    change_lock(c, b, k, LockChange::LegalHold(settings::legal_hold(&doc)?)).await?;
    c.audit("s3.object.legal_hold.put", b, Some(k));
    Ok(StatusCode::OK.into_response())
}

async fn change_lock(c: &Call, b: &BucketName, k: &ObjectKey, change: LockChange) -> Outcome<()> {
    let bypass = c.bypass(b, k.as_str()).await?;
    let version = match c.version_id()? {
        None => WhichVersion::Current,
        Some(id) => WhichVersion::Id(id),
    };
    let cmd = Command::ChangeLock {
        bucket: b.clone(),
        key: k.clone(),
        version,
        change,
        bypass,
        at: c.state.clock.now(),
    };
    commit(&c.state, cmd).await?;
    Ok(())
}

/// Show the protection of a version to those who may see it.
pub(super) async fn lock_headers(
    c: &Call,
    b: &BucketName,
    k: &ObjectKey,
    lock: &Lock,
    resp: &mut Response,
) -> Outcome<()> {
    let arn = object_arn(b, k.as_str());
    let h = resp.headers_mut();
    if let Some(r) = lock.retention
        && c.may(Some(b), "GetObjectRetention", &arn).await?
    {
        super::put_header(h, LOCK_MODE, r.mode.as_str());
        super::put_header(h, LOCK_UNTIL, &xml::timestamp(r.until.0));
    }
    if lock.legal_hold && c.may(Some(b), "GetObjectLegalHold", &arn).await? {
        super::put_header(h, LOCK_HOLD, "ON");
    }
    Ok(())
}

// -------------------------------------------------------------- lifecycle

pub(super) async fn get_lifecycle(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetLifecycleConfiguration").await?;
    let rules = lifecycle(&c.state, b).await?;
    if rules.is_empty() {
        return Err(Code::NoSuchLifecycleConfiguration.into());
    }
    Ok(xml_response(settings::write_lifecycle(&rules)))
}

pub(crate) async fn lifecycle(state: &AppState, b: &BucketName) -> Outcome<Vec<LifecycleRule>> {
    let b = b.clone();
    let l = state.meta.read(move |v| v.lifecycle(&b)).await;
    l.map_err(meta_error)
}

pub(super) async fn put_lifecycle(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutLifecycleConfiguration").await?;
    let doc = c.payload(body, MAX_SETTINGS)?.collect(MAX_SETTINGS).await?;
    set_lifecycle(&c.state, b, settings::lifecycle(&doc)?).await?;
    c.audit("s3.bucket.lifecycle.put", b, None);
    Ok(StatusCode::OK.into_response())
}

pub(super) async fn delete_lifecycle(c: &Call, b: &BucketName) -> Outcome {
    // S3 has no separate permission for this.
    c.on_bucket(b, "PutLifecycleConfiguration").await?;
    set_lifecycle(&c.state, b, Vec::new()).await?;
    c.audit("s3.bucket.lifecycle.delete", b, None);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// No rules: remove the configuration.
pub(crate) async fn set_lifecycle(
    state: &AppState,
    b: &BucketName,
    rules: Vec<LifecycleRule>,
) -> Outcome<()> {
    require_same_version(state)?;
    let json = rules_to_json(&rules).map_err(internal)?;
    let cmd = Command::SetBucketSetting {
        bucket: b.clone(),
        setting: Setting::Lifecycle,
        value: (!rules.is_empty()).then_some(json),
        routes: Vec::new(),
    };
    commit(state, cmd).await?;
    Ok(())
}

// ------------------------------------------------------------- encryption

pub(super) async fn get_encryption(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetEncryptionConfiguration").await?;
    if !encryption(&c.state, b).await? {
        return Err(Code::ServerSideEncryptionConfigurationNotFoundError.into());
    }
    Ok(xml_response(settings::write_encryption()))
}

/// Are new objects of the bucket encrypted without being asked to?
pub(crate) async fn encryption(state: &AppState, b: &BucketName) -> Outcome<bool> {
    if state.config.storage.encrypt {
        return Ok(true);
    }
    let b = b.clone();
    let e = state.meta.read(move |v| v.encryption(&b)).await;
    e.map_err(meta_error)
}

pub(super) async fn put_encryption(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutEncryptionConfiguration").await?;
    let doc = c.payload(body, 64 * 1024)?.collect(64 * 1024).await?;
    settings::encryption(&doc)?;
    set_encryption(&c.state, b, true).await?;
    c.audit("s3.bucket.encryption.put", b, None);
    Ok(StatusCode::OK.into_response())
}

pub(super) async fn delete_encryption(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "PutEncryptionConfiguration").await?;
    set_encryption(&c.state, b, false).await?;
    c.audit("s3.bucket.encryption.delete", b, None);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Objects that exist stay as they are.
pub(crate) async fn set_encryption(state: &AppState, b: &BucketName, enabled: bool) -> Outcome<()> {
    require_same_version(state)?;
    let bucket = b.clone();
    commit(state, Command::SetEncryption { bucket, enabled }).await?;
    Ok(())
}
