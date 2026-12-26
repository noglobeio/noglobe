//! Admin HTTP API (control plane). Unauthenticated in milestone 1 and
//! therefore bound to loopback by default; it exposes no mutating endpoints.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use noglobe_disk::SuperblockHealth;
use serde::Serialize;

use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
        .route("/v1/info", get(info))
        .route("/metrics", get(metrics))
        .with_state(state)
}

pub(crate) async fn live() -> &'static str {
    "ok\n"
}

pub(crate) async fn ready(State(state): State<Arc<AppState>>) -> Response {
    if state.ready.load(Ordering::SeqCst) {
        (StatusCode::OK, "ready\n").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not ready\n").into_response()
    }
}

#[derive(Debug, Serialize)]
pub struct InfoResponse {
    pub version: &'static str,
    pub mode: &'static str,
    pub cluster_id: String,
    pub disks: Vec<DiskInfo>,
    pub s3_operations_implemented: bool,
    pub iam_bootstrapped: bool,
}

#[derive(Debug, Serialize)]
pub struct DiskInfo {
    pub disk_id: String,
    pub path: String,
    pub format_version: u32,
    pub superblock: SuperblockHealth,
}

async fn info(State(state): State<Arc<AppState>>) -> Json<InfoResponse> {
    Json(build_info(&state))
}

/// Node information (shared by the admin listener and the console API).
#[must_use]
pub fn build_info(state: &AppState) -> InfoResponse {
    let disks: Vec<_> = state
        .stores
        .iter()
        .map(|s| s.disk())
        .map(|d| DiskInfo {
            disk_id: d.superblock().disk_id.to_string(),
            path: d.layout().root().display().to_string(),
            format_version: d.superblock().format_version,
            superblock: d.health().clone(),
        })
        .collect();
    InfoResponse {
        version: noglobe_core::VERSION,
        mode: if state.cluster.is_some() {
            "distributed"
        } else {
            "standalone"
        },
        cluster_id: state
            .stores
            .first()
            .map(|s| s.disk())
            .map(|d| d.superblock().cluster_id.to_string())
            .unwrap_or_default(),
        disks,
        s3_operations_implemented: true,
        iam_bootstrapped: state.identity.bootstrapped,
    }
}

async fn metrics(State(state): State<Arc<AppState>>) -> Response {
    match state.metrics.render(&crate::cluster_api::gauges(&state)) {
        Ok(body) => (
            [(
                header::CONTENT_TYPE,
                "application/openmetrics-text; version=1.0.0; charset=utf-8",
            )],
            body,
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
