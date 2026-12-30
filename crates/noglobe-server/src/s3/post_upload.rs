//! Browser uploads: S3 POST uploads (ADR-027). A web app hands a visitor's
//! browser a signed POST policy; the browser submits a multipart form whose
//! fields carry the policy and whose last field is the file. There is no
//! request signature — the policy authorises the upload — so this has its own
//! entry, taken before the usual authentication.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_iam::model::{ACCESS_KEY_PURPOSE, KeyStatus, UserStatus};
use noglobe_iam::secret;
use noglobe_s3::sigv4::{self, Payload as Signed};
use noglobe_s3::uri::Query;
use noglobe_s3::{Code, S3Error as Failure, post_policy};

use super::sharing::By;
use super::trace::Trace;
use super::{Call, Outcome, xml_response};
use crate::objects::{self, Payload, Source, Verifier, internal, meta_error};
use crate::state::AppState;

/// Sizing hint for a streamed upload: forces chunked storage with bounded
/// memory (one chunk at a time). See ADR-027.
const CHUNK_HINT: u64 = 8 * 1024 * 1024;
/// An encrypted browser upload is buffered (encryption needs the length up
/// front), so it is capped at this size; larger files use PutObject.
const ENCRYPTED_CAP: u64 = 64 * 1024 * 1024;
/// A form field other than the file is small.
const MAX_FIELD: usize = 16 * 1024;

pub(super) async fn handle(
    state: &Arc<AppState>,
    bucket: BucketName,
    headers: HeaderMap,
    body: Body,
    ip: Option<IpAddr>,
    trace: &Arc<Trace>,
) -> Outcome {
    let malformed = || Failure::from(Code::MalformedPOSTRequest);
    let folder = super::hosts::address(&state.config.s3.domains, &headers, &bucket, "");
    let folder = format!("{}/", folder.trim_end_matches('/'));
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let boundary = multer::parse_boundary(ct).map_err(|_| malformed())?;

    // Parse the form in a task that owns the stream (multer borrows it, the
    // write path needs an owned one): it sends the fields before the file, then
    // the file's bytes a chunk at a time, with back-pressure.
    let (meta_tx, meta_rx) = oneshot::channel::<Option<(String, BTreeMap<String, String>)>>();
    let (data_tx, data_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        let mut form = multer::Multipart::new(body.into_data_stream(), boundary);
        let mut fields: BTreeMap<String, String> = BTreeMap::new();
        let mut meta = Some(meta_tx);
        while let Ok(Some(mut field)) = form.next_field().await {
            if field
                .name()
                .unwrap_or_default()
                .eq_ignore_ascii_case("file")
            {
                let filename = field.file_name().unwrap_or_default().to_string();
                if let Some(m) = meta.take() {
                    let _ = m.send(Some((filename, std::mem::take(&mut fields))));
                }
                loop {
                    match field.chunk().await {
                        Ok(Some(chunk)) => {
                            if data_tx.send(Ok(chunk)).await.is_err() {
                                return;
                            }
                        }
                        Ok(None) => return,
                        Err(_) => {
                            let _ = data_tx
                                .send(Err(std::io::Error::other("the upload was cut off")))
                                .await;
                            return;
                        }
                    }
                }
            }
            let name = field.name().unwrap_or_default().to_ascii_lowercase();
            if let Ok(value) = field.text().await
                && value.len() <= MAX_FIELD
            {
                fields.entry(name).or_insert(value);
            }
        }
        if let Some(m) = meta.take() {
            let _ = m.send(None);
        }
    });

    let Some((filename, mut fields)) = meta_rx.await.map_err(|_| malformed())? else {
        return Err(Failure::new(
            Code::MalformedPOSTRequest,
            "the form has no file field",
        ));
    };
    fields.insert("bucket".into(), bucket.as_str().to_string());
    let get = |k: &str| fields.get(k).map(String::as_str).unwrap_or_default();

    let (cred, signature, policy_b64) = (
        get("x-amz-credential"),
        get("x-amz-signature"),
        get("policy"),
    );
    if cred.is_empty() || signature.is_empty() || policy_b64.is_empty() {
        return Err(Failure::new(
            Code::AccessDenied,
            "the form needs policy, x-amz-credential and x-amz-signature",
        ));
    }
    let (access_key, date, region) = sigv4::parse_credential(cred)
        .ok_or_else(|| Failure::new(Code::AccessDenied, "malformed x-amz-credential"))?;
    if region != state.config.s3.region {
        return Err(Failure::new(
            Code::AccessDenied,
            "the credential names the wrong region",
        ));
    }
    let id = access_key.clone();
    let found = state
        .meta
        .read(move |v| {
            let Some(k) = v.access_key(&id)? else {
                return Ok(None);
            };
            Ok(v.user(&k.owner)?.map(|u| (k, u)))
        })
        .await
        .map_err(meta_error)?;
    let (key_rec, user) = found.ok_or(Code::InvalidAccessKeyId)?;
    let now = state.clock.now();
    if key_rec.expires_at.is_some_and(|t| t <= now) {
        return Err(Code::ExpiredToken.into());
    }
    if key_rec.status != KeyStatus::Active || user.status != UserStatus::Active {
        return Err(Failure::new(
            Code::AccessDenied,
            "the access key or its owner is disabled",
        ));
    }
    let plain = secret::open(
        &state.identity.master_keys,
        ACCESS_KEY_PURPOSE,
        key_rec.access_key_id.as_bytes(),
        &key_rec.sealed_secret,
    )
    .map_err(internal)?;
    sigv4::verify_post_policy(&plain, &date, &region, policy_b64, signature)?;
    trace.signed_by(&user.name, &key_rec.access_key_id);
    let policy_json = data_encoding::BASE64
        .decode(policy_b64.as_bytes())
        .map_err(|_| malformed())?;
    // The size is not known until the stream ends, so its condition is enforced
    // while reading; everything else is checked now.
    post_policy::check(&policy_json, &fields, None, now.0.div_euclid(1_000_000_000))?;
    let (min_size, max_size) = post_policy::size_range(&policy_json);

    let key_field = get("key");
    if key_field.is_empty() {
        return Err(Failure::new(
            Code::MalformedPOSTRequest,
            "the key field is required",
        ));
    }
    let object_key = key_field.replace("${filename}", &filename);
    let okey = ObjectKey::new(&object_key).map_err(|_| Failure::from(Code::InvalidArgument))?;

    let synth = synthetic_headers(&fields);
    let context = super::describe_client(state, &user.name, ip, &synth);
    let c = Call {
        state: state.clone(),
        user,
        session_policy: key_rec.session_policy.clone(),
        context,
        headers: synth,
        query: Query::default(),
        signed: Signed::Unsigned,
        signer: None,
        by: By::Signature,
        private: super::is_private(state, ip),
        trace: trace.clone(),
    };
    let rec = c.on_object(&bucket, &okey, "PutObject").await?;
    let mut attributes = c.attributes()?;
    c.lock_settings(&bucket, &okey, &mut attributes.headers)
        .await?;
    attributes.encrypt |= super::versions::encryption(state, &bucket).await?;
    let verifier = Verifier::new(None, None, None, None);

    let written = if attributes.encrypt {
        // Encryption needs the length up front, so a buffered, bounded upload.
        let cap = max_size.min(ENCRYPTED_CAP);
        let mut rx = data_rx;
        let mut buf = Vec::new();
        while let Some(part) = rx.recv().await {
            let chunk = part.map_err(|_| Failure::from(Code::IncompleteBody))?;
            if buf.len() as u64 + chunk.len() as u64 > cap {
                return Err(Failure::new(
                    Code::EntityTooLarge,
                    "an encrypted browser upload must fit in memory; use PutObject for larger files",
                ));
            }
            buf.extend_from_slice(&chunk);
        }
        if (buf.len() as u64) < min_size {
            return Err(post_policy::too_small());
        }
        let size = buf.len() as u64;
        let payload = Payload::new(Body::from(buf), None, size, verifier);
        objects::put(
            state.clone(),
            rec,
            okey,
            attributes,
            None,
            Source::Client(Box::new(payload)),
        )
        .await?
    } else {
        let stream = futures_util::stream::unfold(data_rx, |mut rx| async move {
            rx.recv().await.map(|part| (part, rx))
        });
        let range = (min_size, max_size);
        let payload = Payload::streaming(Body::from_stream(stream), CHUNK_HINT, range, verifier);
        objects::put(
            state.clone(),
            rec,
            okey,
            attributes,
            None,
            Source::Client(Box::new(payload)),
        )
        .await?
    };

    response(&fields, &bucket, &object_key, &written.etag, &folder)
}

/// Content-Type, cache headers and `x-amz-meta-*` from the form, as the write
/// path reads them.
fn synthetic_headers(fields: &BTreeMap<String, String>) -> HeaderMap {
    let mut h = HeaderMap::new();
    let mut put = |name: &str, value: &str| {
        if let (Ok(n), Ok(v)) = (HeaderName::try_from(name), HeaderValue::try_from(value)) {
            h.insert(n, v);
        }
    };
    for name in [
        "content-type",
        "content-disposition",
        "content-encoding",
        "content-language",
        "cache-control",
        "expires",
    ] {
        if let Some(v) = fields.get(name) {
            put(name, v);
        }
    }
    for (k, v) in fields {
        if k.starts_with("x-amz-meta-") {
            put(k, v);
        }
    }
    h
}

/// `success_action_redirect` → 303 to that URL; else `success_action_status`
/// (`201` returns XML, `200`/`204` an empty body); the default is 204.
fn response(
    fields: &BTreeMap<String, String>,
    bucket: &BucketName,
    key: &str,
    etag: &str,
    folder: &str,
) -> Outcome {
    if let Some(url) = fields
        .get("success_action_redirect")
        .or_else(|| fields.get("redirect"))
    {
        let sep = if url.contains('?') { '&' } else { '?' };
        let to = format!(
            "{url}{sep}bucket={bucket}&key={}&etag={}",
            urlencode(key),
            urlencode(etag)
        );
        let mut r = StatusCode::SEE_OTHER.into_response();
        if let Ok(v) = HeaderValue::try_from(to) {
            r.headers_mut().insert(header::LOCATION, v);
        }
        return Ok(r);
    }
    let status = fields
        .get("success_action_status")
        .map(String::as_str)
        .unwrap_or("204");
    match status {
        "200" => Ok(StatusCode::OK.into_response()),
        "201" => {
            let mut w = noglobe_s3::xml::Writer::new("PostResponse");
            w.leaf("Location", format!("{folder}{key}"))
                .leaf("Bucket", bucket.as_str())
                .leaf("Key", key)
                .leaf("ETag", etag);
            let mut r = xml_response(w.finish());
            *r.status_mut() = StatusCode::CREATED;
            Ok(r)
        }
        _ => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

fn urlencode(s: &str) -> String {
    noglobe_s3::uri::encode(s.as_bytes(), false)
}
