//! Public objects and links to objects in the web console (ADR-025).

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use noglobe_core::name::BucketName;
use noglobe_s3::uri;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{ApiError, ApiResult, allowed_s3, request_context};
use crate::buckets_api::{Call, arn, body_json, bucket_name, ok};
use crate::s3::sharing::{self, Link, MAX_PUBLIC, MAX_SECONDS, MIN_SECONDS};
use crate::state::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/buckets/{bucket}/sharing", get(show))
        .route("/v1/buckets/{bucket}/sharing/public", put(set_public))
        .route(
            "/v1/buckets/{bucket}/sharing/links",
            post(create_link).delete(end_link),
        )
}

fn enabled(state: &AppState) -> ApiResult<()> {
    if state.config.s3.sharing {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "SharingDisabled",
        "sharing is switched off in the configuration of the server",
    ))
}

/// May the user open `path` to everybody? For one object, the permission to
/// do so and to read it is enough. More than that is a matter for those who
/// decide about the whole bucket.
pub(crate) async fn may_publish(c: &Call, b: &BucketName, path: &str) -> ApiResult<bool> {
    let whole = path.is_empty() || path.ends_with('/');
    let object = format!("{}/{path}{}", arn(b), if whole { "*" } else { "" });
    let mut needed = vec![("PutObjectAcl", object.clone()), ("GetObject", object)];
    if whole {
        needed.push(("PutBucketPolicy", arn(b)));
    }
    for (action, on) in needed {
        if !c.may(Some(b), action, &on).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A link works for visitors, so without the second factor of its creator.
async fn may_share(c: &Call, b: &BucketName, key: &str) -> ApiResult<bool> {
    let on = format!("{}/{key}", arn(b));
    let context = request_context(&c.state, &c.who.user.name, None, false);
    let user = &c.who.user;
    allowed_s3(
        &c.state,
        user,
        c.who.key_policy(),
        Some(b),
        "s3:GetObject",
        &on,
        &context,
    )
    .await
}

fn link_json(c: &Call, b: &BucketName, id: &str, l: &Link) -> Value {
    let user = &c.who.user;
    let mine = user.name == l.by;
    let address = (mine || (user.is_root && c.who.key.is_none()))
        .then(|| sharing::link_address(&c.state, b, id, l));
    json!({
        "id": id,
        "key": l.key,
        "by": l.by,
        "created_at": l.created,
        "expires_at": l.expires,
        "download": l.download,
        "address": address.flatten(),
    })
}

/// Those who decide about the bucket see everything that is open, others
/// their own links.
async fn show(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = c.bucket(&name, "ListBucket").await?;
    let key = c.arg("key");
    let shown = |k: &str| key.as_deref().is_none_or(|want| want == k);
    let all = c.may(Some(&b), "GetBucketPolicy", &arn(&b)).await?;
    let now = state.clock.now().0.div_euclid(1_000_000_000);
    let mut links = sharing::links(&state, &b).await?;
    links.retain(|(_, l)| l.expires > now && shown(&l.key) && (all || l.by == c.who.user.name));
    links.sort_by_key(|(_, l)| std::cmp::Reverse(l.created));
    let links: Vec<_> = links
        .iter()
        .map(|(id, l)| link_json(&c, &b, id, l))
        .collect();
    let mut public = Vec::new();
    if all && key.is_none() {
        for (path, p) in sharing::public_paths(&state, &b).await? {
            public.push(json!({
                "address": sharing::address(&b, &path),
                "path": path,
                "by": p.by,
                "at": p.at,
            }));
        }
    }
    ok(json!({
        "enabled": state.config.s3.sharing,
        "base": state.config.s3.public_url,
        "public": public,
        "links": links,
        "can_publish_all": may_publish(&c, &b, "").await?,
    }))
}

#[derive(Deserialize)]
struct PublicBody {
    /// Empty for the whole bucket, with a `/` at the end for a folder.
    path: String,
    public: bool,
}

async fn set_public(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = bucket_name(&name)?;
    let body: PublicBody = body_json(req).await?;
    let path = body.path.as_str();
    if !path.is_empty() {
        uri::object_key(path)?;
    }
    let whole = path.is_empty() || path.ends_with('/');
    // Closing is always possible for those who could change the policy.
    let may = may_publish(&c, &b, path).await?
        || (!body.public && c.may(Some(&b), "PutBucketPolicy", &arn(&b)).await?);
    if !may {
        let also = if whole { " and s3:PutBucketPolicy" } else { "" };
        return Err(ApiError::forbidden(format!(
            "this needs s3:PutObjectAcl, s3:GetObject{also} for {}/{path}",
            arn(&b)
        )));
    }
    if body.public {
        enabled(&state)?;
        if sharing::access_block(&state, &b)
            .await?
            .blocks_making_public()
        {
            return Err(ApiError::forbidden(
                "the public access block of this bucket forbids making its objects public",
            ));
        }
        if sharing::public_paths(&state, &b).await?.len() >= MAX_PUBLIC {
            return Err(ApiError::bad_request(format!(
                "a bucket can have {MAX_PUBLIC} public files and folders; make a folder public instead"
            )));
        }
    }
    let user = &c.who.user.name;
    sharing::set_public(&state, &b, path, body.public.then_some(user)).await?;
    let public = body.public;
    tracing::info!(target: "audit", event = "s3.public.put", user = %user, bucket = %b, path, public, via = "console");
    ok(json!({ "address": sharing::address(&b, path) }))
}

#[derive(Deserialize)]
struct LinkBody {
    key: String,
    /// How long the link works.
    seconds: i64,
    /// Save the file instead of showing it.
    #[serde(default)]
    download: bool,
}

async fn create_link(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let body: LinkBody = body_json(req).await?;
    let (b, k) = c.object_named(&name, &body.key, "GetObject").await?;
    enabled(&state)?;
    if !(MIN_SECONDS..=MAX_SECONDS).contains(&body.seconds) {
        return Err(ApiError::bad_request(
            "a link works for one minute at least and 366 days at most",
        ));
    }
    if !may_share(&c, &b, k.as_str()).await? {
        return Err(ApiError::forbidden(
            "your policies let you read this object only under conditions that visitors of a link cannot meet",
        ));
    }
    let Some((_, d)) = crate::s3::current(&state, &b, &k).await? else {
        return Err(noglobe_s3::S3Error::from(noglobe_s3::Code::NoSuchKey).into());
    };
    if d.needs_customer_key() {
        return Err(ApiError::bad_request(
            "this object is encrypted with a key that only its owner has",
        ));
    }
    let user = &c.who.user.name;
    let made = sharing::create_link(&state, &b, &k, user, body.seconds, body.download);
    let (id, link) = made.await?;
    tracing::info!(target: "audit", event = "s3.link.create", user = %user, bucket = %b, key = k.as_str(), id, expires = link.expires, via = "console");
    Ok((
        StatusCode::CREATED,
        axum::Json(link_json(&c, &b, &id, &link)),
    )
        .into_response())
}

async fn end_link(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    req: Request,
) -> ApiResult {
    let c = Call::new(&state, &req).await?;
    let b = bucket_name(&name)?;
    let id = c.arg("id").unwrap_or_default();
    let links = sharing::links(&state, &b).await?;
    let user = &c.who.user.name;
    let decides = c.may(Some(&b), "PutBucketPolicy", &arn(&b)).await?;
    let found = links
        .iter()
        .find(|(i, l)| *i == id && (decides || l.by == *user));
    let Some((_, link)) = found else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchLink",
            "there is no such link of yours",
        ));
    };
    sharing::end_link(&state, &b, &id).await?;
    tracing::info!(target: "audit", event = "s3.link.end", user = %user, bucket = %b, key = link.key, id, via = "console");
    ok(json!({}))
}
