//! Notifications and replication: the settings of a bucket.

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use noglobe_core::name::BucketName;
use noglobe_meta::Setting;
use noglobe_s3::Code;
use noglobe_s3::forwarding::{self, NotificationRule, ReplicationRule};

use super::tags::{set_setting, setting};
use super::{Call, Failure, Outcome, xml_response};
use crate::delivery;
use crate::objects::internal;
use crate::state::AppState;
use crate::targets::{self, Kind};

const MAX_DOCUMENT: u64 = 256 * 1024;

fn invalid(m: impl Into<String>) -> Failure {
    Failure::new(Code::InvalidArgument, m)
}

pub(crate) async fn notifications(
    state: &AppState,
    b: &BucketName,
) -> Outcome<Vec<NotificationRule>> {
    let r = setting(state, b, Setting::Notifications).await?;
    Ok(r.unwrap_or_default())
}

pub(crate) async fn set_notifications(
    state: &AppState,
    b: &BucketName,
    rules: &[NotificationRule],
) -> Outcome<()> {
    forwarding::check_notifications(rules)?;
    let known = targets::names(state, Kind::Webhook).await?;
    if let Some(r) = rules.iter().find(|r| !known.contains(&r.target)) {
        return Err(invalid(format!("there is no web hook {:?}", r.target)));
    }
    let routes = delivery::notify_routes(b, rules).map_err(invalid)?;
    let value = (!rules.is_empty()).then_some(rules);
    set_setting(state, b, Setting::Notifications, value.as_ref(), routes).await
}

pub(crate) async fn replication(state: &AppState, b: &BucketName) -> Outcome<Vec<ReplicationRule>> {
    let r = setting(state, b, Setting::Replication).await?;
    Ok(r.unwrap_or_default())
}

pub(crate) async fn set_replication(
    state: &AppState,
    b: &BucketName,
    rules: &[ReplicationRule],
) -> Outcome<()> {
    forwarding::check_replication(rules)?;
    let old = replication(state, b).await?;
    for r in rules.iter().filter(|r| r.enabled && !old.contains(r)) {
        targets::check_bucket(state, &r.target, &r.bucket)
            .await
            .map_err(invalid)?;
    }
    let routes = delivery::replicate_routes(b, rules);
    let value = (!rules.is_empty()).then_some(rules);
    set_setting(state, b, Setting::Replication, value.as_ref(), routes).await?;
    for r in rules.iter().filter(|r| r.enabled && r.existing) {
        let q = delivery::replicate_queue(b, r);
        let copies = |o: &ReplicationRule| {
            o.enabled && o.existing && o.prefix == r.prefix && delivery::replicate_queue(b, o) == q
        };
        if !old.iter().any(copies) {
            delivery::start_sync(state, b, q).await.map_err(internal)?;
        }
    }
    Ok(())
}

pub(super) async fn get_notification(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetBucketNotification").await?;
    let rules = notifications(&c.state, b).await?;
    Ok(xml_response(forwarding::write_notifications(&rules)))
}

pub(super) async fn put_notification(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutBucketNotification").await?;
    let doc = c.payload(body, MAX_DOCUMENT)?;
    let rules = forwarding::notifications(&doc.collect(MAX_DOCUMENT).await?)?;
    set_notifications(&c.state, b, &rules).await?;
    c.audit("s3.bucket.notification.put", b, None);
    Ok(StatusCode::OK.into_response())
}

pub(super) async fn get_replication(c: &Call, b: &BucketName) -> Outcome {
    c.on_bucket(b, "GetReplicationConfiguration").await?;
    let rules = replication(&c.state, b).await?;
    if rules.is_empty() {
        return Err(Code::ReplicationConfigurationNotFoundError.into());
    }
    Ok(xml_response(forwarding::write_replication(&rules)))
}

pub(super) async fn put_replication(c: &Call, b: &BucketName, body: Body) -> Outcome {
    c.on_bucket(b, "PutReplicationConfiguration").await?;
    let doc = c.payload(body, MAX_DOCUMENT)?;
    let rules = forwarding::replication(&doc.collect(MAX_DOCUMENT).await?)?;
    set_replication(&c.state, b, &rules).await?;
    c.audit("s3.bucket.replication.put", b, None);
    Ok(StatusCode::OK.into_response())
}
