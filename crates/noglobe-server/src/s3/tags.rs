//! Tags of objects and buckets, and access by web pages (CORS).

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use noglobe_core::bucket::{TAGGING, Tags};
use noglobe_core::manifest::{ObjectData, VersionBody};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_meta::events::{REPLICA, Route};
use noglobe_meta::{Command, Setting, WhichVersion};
use noglobe_s3::cors::{self, CorsRule};
use noglobe_s3::tagging::{self, MAX_BUCKET_TAGS, MAX_OBJECT_TAGS};
use noglobe_s3::uri::Target;
use noglobe_s3::{Code, S3Error};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::versions::{load_version, require_same_version, version_name};
use super::{Call, Failure, Outcome, object_arn, put_header, xml_response};
use crate::objects::{commit, internal, meta_error};
use crate::state::AppState;
use noglobe_s3::public_access::{self, PublicAccessBlock};

const MAX_DOCUMENT: u64 = 256 * 1024;

// ------------------------------------------------------ settings as JSON

pub(crate) async fn setting<T: DeserializeOwned>(
    state: &AppState,
    b: &BucketName,
    s: Setting,
) -> Outcome<Option<T>> {
    let b = b.clone();
    let json = state.meta.read(move |v| v.bucket_setting(&b, s)).await;
    let json = json.map_err(meta_error)?;
    json.map(|j| serde_json::from_str(&j).map_err(internal))
        .transpose()
}

/// `None` removes the setting.
pub(crate) async fn set_setting<T: Serialize>(
    state: &AppState,
    b: &BucketName,
    setting: Setting,
    value: Option<&T>,
    routes: Vec<Route>,
) -> Outcome<()> {
    require_same_version(state)?;
    let cmd = Command::SetBucketSetting {
        bucket: b.clone(),
        setting,
        value: value
            .map(serde_json::to_string)
            .transpose()
            .map_err(internal)?,
        routes,
    };
    commit(state, cmd).await?;
    Ok(())
}

// ------------------------------------------------------------------ tags

impl Call {
    /// Tags, and the mark of a replica, that a client sent along with a new
    /// object, added to its headers.
    pub(super) async fn tag_settings(
        &self,
        b: &BucketName,
        k: &ObjectKey,
        headers: &mut BTreeMap<String, String>,
    ) -> Outcome<()> {
        let arn = object_arn(b, k.as_str());
        if let Some(t) = self.header(TAGGING) {
            let tags = tagging::from_query(t)?;
            self.require(Some(b), "PutObjectTagging", &arn).await?;
            if !tags.is_empty() {
                headers.insert(TAGGING.into(), tagging::to_query(&tags));
            }
        }
        if self.is_replica() {
            self.require(Some(b), "ReplicateObject", &arn).await?;
            headers.insert(REPLICA.into(), "REPLICA".into());
        }
        Ok(())
    }

    /// Does the change come from another deployment that replicates to here?
    pub(super) fn is_replica(&self) -> bool {
        self.header(REPLICA) == Some("REPLICA")
    }

    /// `x-amz-tagging-count`, for those who may see the tags.
    pub(super) async fn tag_count(
        &self,
        b: &BucketName,
        k: &ObjectKey,
        d: &ObjectData,
        h: &mut HeaderMap,
    ) -> Outcome<()> {
        let n = match d.headers.get(TAGGING) {
            Some(_) => tagging::of(d).len(),
            None => return Ok(()),
        };
        let arn = object_arn(b, k.as_str());
        if self.may(Some(b), "GetObjectTagging", &arn).await? {
            put_header(h, "x-amz-tagging-count", &n.to_string());
        }
        Ok(())
    }

    /// Allow an operation on the tags of the version the request names.
    async fn on_tags(&self, b: &BucketName, k: &ObjectKey, verb: &str) -> Outcome<WhichVersion> {
        Ok(match self.version_id()? {
            None => {
                let action = format!("{verb}ObjectTagging");
                self.on_object(b, k, &action).await?;
                WhichVersion::Current
            }
            Some(id) => {
                let action = format!("{verb}ObjectVersionTagging");
                self.about_version(id).on_object(b, k, &action).await?;
                WhichVersion::Id(id)
            }
        })
    }
}

pub(super) async fn get_object_tags(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome {
    c.on_tags(b, k, "Get").await?;
    let which = c.version_id()?;
    let v = match load_version(&c.state, b, k, which, false).await? {
        Some((v, _)) => v,
        None if which.is_some() => return Err(Code::NoSuchVersion.into()),
        None => return Err(c.missing_key(b).await),
    };
    let VersionBody::Data(d) = &v.body else {
        return Err(Code::MethodNotAllowed.into());
    };
    let mut r = xml_response(tagging::to_xml(&tagging::of(d)));
    if v.version_id.is_some() {
        let id = version_name(v.version_id);
        put_header(r.headers_mut(), "x-amz-version-id", &id);
    }
    Ok(r)
}

pub(super) async fn put_object_tags(
    c: &Call,
    b: &BucketName,
    k: &ObjectKey,
    body: Body,
) -> Outcome {
    let doc = c.payload(body, MAX_DOCUMENT)?.collect(MAX_DOCUMENT).await?;
    let tags = tagging::from_xml(&doc, MAX_OBJECT_TAGS)?;
    let mut asked = c.with_context(with_tags(c.context.clone(), &tags));
    asked.query = c.query.clone();
    let which = asked.on_tags(b, k, "Put").await?;
    let version = set_object_tags(&c.state, &c.user.name, (b, k, which), &tags).await?;
    let mut r = StatusCode::OK.into_response();
    put_version(&mut r, version);
    Ok(r)
}

pub(super) async fn delete_object_tags(c: &Call, b: &BucketName, k: &ObjectKey) -> Outcome {
    let which = c.on_tags(b, k, "Delete").await?;
    let none = Tags::new();
    let version = set_object_tags(&c.state, &c.user.name, (b, k, which), &none).await?;
    let mut r = StatusCode::NO_CONTENT.into_response();
    put_version(&mut r, version);
    Ok(r)
}

fn put_version(r: &mut Response, version: Option<String>) {
    if let Some(v) = version {
        put_header(r.headers_mut(), "x-amz-version-id", &v);
    }
}

/// What policies can say about the tags of a request.
pub(super) fn with_tags(
    mut c: noglobe_iam::policy::Context,
    tags: &Tags,
) -> noglobe_iam::policy::Context {
    for (k, v) in tags {
        c = c
            .with(&format!("s3:RequestObjectTag/{k}"), v)
            .with("s3:RequestObjectTagKeys", k);
    }
    c
}

/// Replace the tags of a version. Returns its id, if it has one.
pub(crate) async fn set_object_tags(
    state: &AppState,
    user: &str,
    (b, k, version): (&BucketName, &ObjectKey, WhichVersion),
    tags: &Tags,
) -> Outcome<Option<String>> {
    require_same_version(state)?;
    let cmd = Command::SetTags {
        bucket: b.clone(),
        key: k.clone(),
        version,
        tags: (!tags.is_empty()).then(|| tagging::to_query(tags)),
        at: state.clock.now(),
    };
    let done = commit(state, cmd).await.map_err(|e| {
        let current = version == WhichVersion::Current;
        if current && e.code == Code::NoSuchVersion {
            Code::NoSuchKey.into()
        } else {
            e
        }
    })?;
    tracing::info!(target: "audit", event = "s3.object.tags", user, bucket = %b, key = k.as_str(), tags = tags.len());
    Ok(match done {
        noglobe_meta::Outcome::PublishedVersion { version: Some(v) } => Some(version_name(Some(v))),
        _ => None,
    })
}

pub(super) async fn get_bucket_tags(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketTagging").await?;
    let tags: Tags = setting(&c.state, b, Setting::Tags)
        .await?
        .ok_or(Code::NoSuchTagSet)?;
    Ok(xml_response(tagging::to_xml(&tags)))
}

pub(super) async fn put_bucket_tags(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutBucketTagging").await?;
    let doc = c.payload(body, MAX_DOCUMENT)?;
    let tags = tagging::from_xml(&doc.collect(MAX_DOCUMENT).await?, MAX_BUCKET_TAGS)?;
    set_bucket_tags(c, b, &tags).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(super) async fn set_bucket_tags(c: &Call, b: &BucketName, tags: &Tags) -> Outcome<()> {
    let tags = Some(tags).filter(|t| !t.is_empty());
    set_setting(&c.state, b, Setting::Tags, tags, Vec::new()).await?;
    c.audit("s3.bucket.tags.put", b, None);
    Ok(())
}

/// Remove a setting for which S3 has no answer but success.
pub(super) async fn remove(
    c: &Call,
    b: &BucketName,
    s: Setting,
    action: &str,
    event: &str,
) -> Outcome {
    c.on_bucket(b, action).await?;
    set_setting::<()>(&c.state, b, s, None, Vec::new()).await?;
    c.audit(event, b, None);
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ------------------------------------------------------------------ CORS

pub(super) async fn get_cors(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketCors").await?;
    let rules: Vec<CorsRule> = setting(&c.state, b, Setting::Cors)
        .await?
        .ok_or(Code::NoSuchCORSConfiguration)?;
    Ok(xml_response(cors::to_xml(&rules)))
}

pub(super) async fn put_cors(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutBucketCors").await?;
    let doc = c.payload(body, MAX_DOCUMENT)?;
    let rules = cors::from_xml(&doc.collect(MAX_DOCUMENT).await?)?;
    set_setting(&c.state, b, Setting::Cors, Some(&rules), Vec::new()).await?;
    c.audit("s3.bucket.cors.put", b, None);
    Ok(StatusCode::OK.into_response())
}

/// The rule that lets a page from `origin` make a request.
async fn cors_rule(
    state: &AppState,
    uri: &Uri,
    origin: &str,
    method: &str,
    headers: &[String],
) -> Outcome<Option<CorsRule>> {
    let (Target::Bucket(b) | Target::Object(b, _)) = Target::parse(uri.path())? else {
        return Ok(None);
    };
    let rules: Option<Vec<CorsRule>> = setting(state, &b, Setting::Cors).await?;
    let mut rules = rules.unwrap_or_default().into_iter();
    Ok(rules.find(|r| r.allows(origin, method, headers)))
}

fn allow_origin(h: &mut HeaderMap, rule: &CorsRule, origin: &str) {
    put_header(h, "access-control-allow-origin", rule.origin(origin));
    if !rule.expose.is_empty() {
        let v = rule.expose.join(", ");
        put_header(h, "access-control-expose-headers", &v);
    }
}

/// A browser asks, without credentials, whether a page may make a request.
pub(super) async fn preflight(state: &AppState, uri: &Uri, headers: &HeaderMap) -> Outcome {
    let get = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    let (Some(origin), Some(method)) = (get("origin"), get("access-control-request-method")) else {
        return Err(Failure::new(
            Code::InvalidRequest,
            "Origin and Access-Control-Request-Method are needed",
        ));
    };
    let asked: Vec<String> = get("access-control-request-headers")
        .unwrap_or("")
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();
    let rule = cors_rule(state, uri, origin, method, &asked)
        .await?
        .ok_or_else(|| S3Error::new(Code::AccessDenied, "this CORS request is not allowed"))?;
    let mut r = StatusCode::OK.into_response();
    let h = r.headers_mut();
    allow_origin(h, &rule, origin);
    let methods = rule.methods.join(", ");
    put_header(h, "access-control-allow-methods", &methods);
    if !asked.is_empty() {
        put_header(h, "access-control-allow-headers", &asked.join(", "));
    }
    if let Some(s) = rule.max_age {
        put_header(h, "access-control-max-age", &s.to_string());
    }
    let vary = "Origin, Access-Control-Request-Method, Access-Control-Request-Headers";
    put_header(h, header::VARY.as_str(), vary);
    Ok(r)
}

/// Let the page that made a request read the answer, if a rule says so.
pub(super) async fn answer_page(
    state: &AppState,
    (method, uri, origin): (&str, &Uri, &str),
    r: &mut Response,
) {
    // Also when the bucket allows nothing: caches must know that it matters.
    put_header(r.headers_mut(), header::VARY.as_str(), "Origin");
    if let Ok(Some(rule)) = cors_rule(state, uri, origin, method, &[]).await {
        allow_origin(r.headers_mut(), &rule, origin);
    }
}

// -------------------------------------------- public access block & status

pub(super) async fn get_public_access_block(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketPublicAccessBlock").await?;
    let cfg: PublicAccessBlock = setting(&c.state, b, Setting::PublicAccessBlock)
        .await?
        .ok_or(Code::NoSuchPublicAccessBlockConfiguration)?;
    Ok(xml_response(public_access::to_xml(cfg)))
}

pub(super) async fn put_public_access_block(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutBucketPublicAccessBlock").await?;
    let doc = c.payload(body, MAX_DOCUMENT)?;
    let cfg = public_access::from_xml(&doc.collect(MAX_DOCUMENT).await?)?;
    set_setting(
        &c.state,
        b,
        Setting::PublicAccessBlock,
        Some(&cfg),
        Vec::new(),
    )
    .await?;
    c.audit("s3.bucket.public-access-block.put", b, None);
    Ok(StatusCode::OK.into_response())
}

pub(super) async fn policy_status(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketPolicyStatus").await?;
    let bb = b.clone();
    let public = c
        .state
        .meta
        .read(move |v| super::sharing::exposure(v, &bb))
        .await
        .map_err(meta_error)?
        .is_some();
    Ok(xml_response(public_access::policy_status_xml(public)))
}
