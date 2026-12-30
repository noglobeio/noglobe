//! Objects for people without an account (ADR-025): paths of a bucket that
//! are public, and links that end by themselves.
//!
//! Both allow one thing, reading the current version of an object. A link
//! never gives more than its creator may read at that moment; a public path
//! is still subject to every `Deny` of the bucket policy.

use std::net::IpAddr;
use std::sync::Arc;

use axum::http::{HeaderMap, Method, Uri};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;
use noglobe_iam::model::{UserRecord, UserStatus};
use noglobe_iam::{secret, token};
use noglobe_meta::Command;
use noglobe_meta::command::Setting;
use noglobe_meta::read::ReadView;
use noglobe_s3::sigv4::Payload as Signed;
use noglobe_s3::uri::{self, Query, Target};
use noglobe_s3::{Code, S3Error as Failure};
use serde::{Deserialize, Serialize};

use super::trace::Trace;
use super::versions::require_same_version;
use super::{Call, Outcome, UNSUPPORTED, commit, internal, meta_error};
use crate::state::AppState;

/// Links of one bucket that have not ended.
pub(crate) const MAX_LINKS: usize = 1000;
/// Public paths of one bucket.
pub(crate) const MAX_PUBLIC: usize = 1000;
pub(crate) const MIN_SECONDS: i64 = 60;
pub(crate) const MAX_SECONDS: i64 = 366 * 86_400;

const PURPOSE: &str = "share-link";
/// Ids of shares: a public path, or the id of a link.
const PATH: &str = "p";
const LINK: &str = "l";
/// Characters of a token that name the link; the others are its secret.
const ID_LEN: usize = 12;
/// The query parameter of a link.
const PARAMETER: &str = "share";

/// Queries that ask for something else than an object's current content.
const OTHER: &[&str] = &[
    "attributes",
    "legal-hold",
    "partNumber",
    "retention",
    "tagging",
    "uploadId",
    "uploads",
    "versionId",
    "versions",
];

/// How a request proved that it may be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum By {
    Signature,
    Link,
    /// Nobody in particular, reading something public.
    Everybody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Public {
    pub by: String,
    /// Seconds since 1970, here and below.
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Link {
    pub key: String,
    pub by: String,
    pub created: i64,
    pub expires: i64,
    pub download: bool,
    /// The secret of the token, encrypted, so its creator can copy it again.
    sealed: String,
}

fn seconds(t: Timestamp) -> i64 {
    t.0.div_euclid(1_000_000_000)
}

/// Everything that would make `key` public: the bucket, each folder above it,
/// and the object itself.
fn paths(key: &str) -> impl Iterator<Item = &str> {
    let folders = key.match_indices('/').map(|(i, _)| &key[..=i]);
    std::iter::once("").chain(folders).chain([key])
}

/// The path that makes an object, or a folder with a `/` at its end, public.
pub(crate) fn public_by(
    v: &ReadView,
    b: &BucketName,
    key: &str,
) -> std::io::Result<Option<String>> {
    for p in paths(key) {
        if v.share(b, &format!("{PATH}{p}"))?.is_some() {
            return Ok(Some(p.to_string()));
        }
    }
    Ok(None)
}

/// Is all of a bucket public, or something in it?
pub(crate) fn exposure(v: &ReadView, b: &BucketName) -> std::io::Result<Option<&'static str>> {
    if v.share(b, PATH)?.is_some() {
        return Ok(Some("all"));
    }
    Ok((!v.shares(b, PATH, 1)?.is_empty()).then_some("some"))
}

/// This bucket's Public Access Block (all flags false if it was never set).
pub(crate) async fn access_block(
    state: &AppState,
    b: &BucketName,
) -> Outcome<noglobe_s3::public_access::PublicAccessBlock> {
    Ok(super::tags::setting(state, b, Setting::PublicAccessBlock)
        .await?
        .unwrap_or_default())
}

fn parse<T: for<'de> Deserialize<'de>>(all: Vec<(String, String)>) -> Outcome<Vec<(String, T)>> {
    all.into_iter()
        .map(|(id, j)| Ok((id, serde_json::from_str(&j).map_err(internal)?)))
        .collect()
}

pub(crate) async fn public_paths(
    state: &AppState,
    b: &BucketName,
) -> Outcome<Vec<(String, Public)>> {
    let b = b.clone();
    let all = state.meta.read(move |v| v.shares(&b, PATH, MAX_PUBLIC));
    parse(all.await.map_err(meta_error)?)
}

/// All links of a bucket, also those that ended and were not removed yet.
pub(crate) async fn links(state: &AppState, b: &BucketName) -> Outcome<Vec<(String, Link)>> {
    let b = b.clone();
    let all = state.meta.read(move |v| v.shares(&b, LINK, usize::MAX));
    parse(all.await.map_err(meta_error)?)
}

async fn set<T: Serialize>(
    state: &AppState,
    b: &BucketName,
    id: String,
    value: Option<&T>,
) -> Outcome<()> {
    require_same_version(state)?;
    let value = value.map(serde_json::to_string).transpose();
    let cmd = Command::SetShare {
        bucket: b.clone(),
        id,
        value: value.map_err(internal)?,
    };
    commit(state, cmd).await?;
    Ok(())
}

/// `path` is empty for the whole bucket, ends with `/` for a folder, and is
/// the key of an object otherwise.
pub(crate) async fn set_public(
    state: &AppState,
    b: &BucketName,
    path: &str,
    by: Option<&str>,
) -> Outcome<()> {
    let value = by.map(|by| Public {
        by: by.to_string(),
        at: seconds(state.clock.now()),
    });
    set(state, b, format!("{PATH}{path}"), value.as_ref()).await
}

pub(crate) async fn create_link(
    state: &AppState,
    b: &BucketName,
    key: &ObjectKey,
    by: &str,
    lifetime: i64,
    download: bool,
) -> Outcome<(String, Link)> {
    let now = seconds(state.clock.now());
    let mut active = 0;
    for (id, l) in links(state, b).await? {
        if l.expires > now {
            active += 1;
        } else {
            set::<Link>(state, b, format!("{LINK}{id}"), None).await?;
        }
    }
    if active >= MAX_LINKS {
        return Err(Failure::new(
            Code::InvalidRequest,
            format!("a bucket can have {MAX_LINKS} links; end some of them first"),
        ));
    }
    let encode = |b: &[u8]| data_encoding::BASE64URL_NOPAD.encode(b);
    let id = encode(&token::random_bytes::<{ ID_LEN * 3 / 4 }>());
    let secret = token::random_bytes::<24>();
    let owner = format!("{b}/{id}");
    let master = state.identity.active_key();
    let master = master.ok_or_else(|| internal("the master key is not loaded"))?;
    let link = Link {
        key: key.as_str().to_string(),
        by: by.to_string(),
        created: now,
        expires: now + lifetime,
        download,
        sealed: encode(&secret::seal(master, PURPOSE, owner.as_bytes(), &secret)),
    };
    set(state, b, format!("{LINK}{id}"), Some(&link)).await?;
    Ok((id, link))
}

pub(crate) async fn end_link(state: &AppState, b: &BucketName, id: &str) -> Outcome<()> {
    set::<Link>(state, b, format!("{LINK}{id}"), None).await
}

fn secret_of(state: &AppState, b: &BucketName, id: &str, l: &Link) -> Option<Vec<u8>> {
    let sealed = data_encoding::BASE64URL_NOPAD.decode(l.sealed.as_bytes());
    let owner = format!("{b}/{id}");
    let keys = &state.identity.master_keys;
    secret::open(keys, PURPOSE, owner.as_bytes(), &sealed.ok()?).ok()
}

/// Path of an object in the address of the S3 API.
pub(crate) fn address(b: &BucketName, key: &str) -> String {
    format!("/{b}/{}", uri::encode(key.as_bytes(), true))
}

/// Path and query of a link.
pub(crate) fn link_address(state: &AppState, b: &BucketName, id: &str, l: &Link) -> Option<String> {
    let secret = data_encoding::BASE64URL_NOPAD.encode(&secret_of(state, b, id, l)?);
    Some(format!("{}?{PARAMETER}={id}{secret}", address(b, &l.key)))
}

/// The link a token belongs to, if it opens `key`, and its creator.
async fn open(
    state: &AppState,
    b: &BucketName,
    key: &ObjectKey,
    token: &str,
) -> Outcome<Option<(Link, UserRecord)>> {
    let Some((id, secret)) = token.split_at_checked(ID_LEN) else {
        return Ok(None);
    };
    let Ok(secret) = data_encoding::BASE64URL_NOPAD.decode(secret.as_bytes()) else {
        return Ok(None);
    };
    let (name, share) = (b.clone(), format!("{LINK}{id}"));
    let found = state.meta.read(move |v| v.share(&name, &share)).await;
    let Some(json) = found.map_err(meta_error)? else {
        return Ok(None);
    };
    let link: Link = serde_json::from_str(&json).map_err(internal)?;
    // Hashes are compared in constant time.
    let right =
        secret_of(state, b, id, &link).is_some_and(|s| blake3::hash(&s) == blake3::hash(&secret));
    if !right || link.key != key.as_str() || link.expires <= seconds(state.clock.now()) {
        return Ok(None);
    }
    let by = link.by.clone();
    let user = state.meta.read(move |v| v.user(&by)).await;
    let user = user.map_err(meta_error)?.filter(|u| {
        // Not somebody who got the name of a deleted user later.
        u.status == UserStatus::Active && seconds(u.created_at) <= link.created
    });
    Ok(user.map(|u| (link, u)))
}

/// A request without a signature.
pub(super) async fn visitor(
    state: &Arc<AppState>,
    method: &Method,
    target: &Uri,
    headers: HeaderMap,
    query: Query,
    (ip, trace): (Option<IpAddr>, &Arc<Trace>),
) -> Outcome<Call> {
    let refused = || Failure::new(Code::AccessDenied, "this address is not public");
    let asks = |q: &str| UNSUPPORTED.contains(&q) || OTHER.contains(&q) || q.starts_with("X-Amz-");
    if !state.config.s3.sharing
        || !matches!(*method, Method::GET | Method::HEAD)
        || query.0.iter().any(|(k, _)| asks(k))
    {
        return Err(refused());
    }
    let Ok(Target::Object(b, key)) = Target::parse(target.path()) else {
        return Err(refused());
    };
    let (by, user, download) = if let Some(t) = query.get(PARAMETER) {
        let Some((link, user)) = open(state, &b, &key, t).await? else {
            return Err(Failure::new(
                Code::AccessDenied,
                "this link has ended or is not complete",
            ));
        };
        (By::Link, user, link.download)
    } else {
        let (bucket, k) = (b.clone(), key.clone());
        let public = state
            .meta
            .read(move |v| public_by(v, &bucket, k.as_str()))
            .await
            .map_err(meta_error)?;
        if public.is_none() || access_block(state, &b).await?.restricts_public() {
            return Err(refused());
        }
        // Has no rights; `Call::may` decides without looking at it.
        let nobody = UserRecord::new("", state.clock.now());
        (By::Everybody, nobody, false)
    };
    // Nothing a visitor adds to the address has a meaning.
    let mut query = Query::default();
    if download {
        let file = key.as_str().rsplit('/').find(|s| !s.is_empty());
        let file = uri::encode(file.unwrap_or("object").as_bytes(), false);
        query.0.push((
            "response-content-disposition".into(),
            format!("attachment; filename*=UTF-8''{file}"),
        ));
    }
    Ok(Call {
        context: super::describe_client(state, &user.name, ip, &headers),
        state: state.clone(),
        user,
        session_policy: None,
        private: super::is_private(state, ip),
        trace: trace.clone(),
        headers,
        query,
        signed: Signed::Unsigned,
        signer: None,
        by,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_makes_an_object_public() {
        let all = |k| paths(k).collect::<Vec<_>>();
        assert_eq!(all("a.txt"), ["", "a.txt"]);
        assert_eq!(all("a/b/c.txt"), ["", "a/", "a/b/", "a/b/c.txt"]);
        assert_eq!(all("a//b"), ["", "a/", "a//", "a//b"]);
        assert!(all("a/b/").contains(&"a/b/"));
        assert!(!all("ab/c").contains(&"a"));
    }
}
