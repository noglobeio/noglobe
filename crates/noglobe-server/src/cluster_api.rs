//! The cluster as the console shows it, and the two decisions only a person
//! can take: a disk is lost for good, a node will not come back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use noglobe_core::id::DiskId;
use noglobe_iam::policy::action::ADMIN_RESOURCE;
use noglobe_meta::{Command, RaftNodeId};
use openraft::async_runtime::watch::WatchReceiver;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{ApiError, ApiResult, Authed, authorize_admin, parse};
use crate::cluster::{Removal, remove_member};
use crate::iam_api::{authn, split};
use crate::metrics::ClusterGauges;
use crate::s3::versions::require_same_version;
use crate::space::Space;
use crate::state::AppState;
use crate::{rebalance, scrub};
use noglobe_meta::events::QueueState;

/// The repair queue is counted up to here.
const QUEUE_SHOWN: usize = 1000;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/cluster", get(overview))
        .route("/v1/cluster/lost-disks", post(mark_lost))
        .route("/v1/cluster/rebalance", post(rebalance))
        .route("/v1/cluster/scrub", post(scrub))
        .route("/v1/cluster/nodes/{id}", delete(remove_node))
}

fn conflict(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, "Conflict", message)
}

/// Disks of this node and of every node that answers, with their node.
fn online_disks(state: &AppState) -> BTreeMap<DiskId, RaftNodeId> {
    let me = state.meta.id();
    let mine = state.stores.iter().map(|s| s.disk().superblock().disk_id);
    let mut all: BTreeMap<_, _> = mine.map(|d| (d, me)).collect();
    for p in state.cluster.iter().flat_map(|c| c.peers.values()) {
        if let Some(i) = p.info().filter(|_| p.is_alive()) {
            all.extend(i.disks.into_iter().map(|d| (d, p.id)));
        }
    }
    all
}

/// Members of the metadata group, and how many of them answer.
fn voters(state: &AppState) -> (usize, usize) {
    let m = state.meta.raft().metrics();
    let m = m.borrow_watched();
    let set = m.membership_config.membership();
    let me = state.meta.id();
    let peers = state.cluster.as_ref().map(|c| &c.peers);
    let up =
        |id: &RaftNodeId| *id == me || peers.and_then(|p| p.get(id)).is_some_and(|p| p.is_alive());
    let all = set.voter_ids().count();
    (all, set.voter_ids().filter(up).count())
}

pub fn gauges(state: &AppState) -> ClusterGauges {
    let (voters, online) = voters(state);
    let queue = state
        .meta
        .read_local(|v| Ok(v.repair_queue(QUEUE_SHOWN)?.len()));
    let queues = state.meta.read_local(|v| v.queues()).unwrap_or_default();
    let sum = |f: fn(&QueueState) -> u64| {
        let n = queues.iter().map(|(_, q)| f(q)).sum::<u64>();
        usize::try_from(n).unwrap_or(usize::MAX)
    };
    let checks = scrub::all(state).unwrap_or_default();
    let lost = checks.iter().map(|(_, p)| p.lost).sum::<u64>();
    ClusterGauges {
        voters,
        online,
        has_leader: state.meta.leader().is_some(),
        repair_queue: queue.unwrap_or(0),
        events_waiting: sum(|q| q.waiting),
        events_lost: sum(|q| q.lost),
        scrub_lost: usize::try_from(lost).unwrap_or(usize::MAX),
        scrub_stopped: checks.iter().filter(|(_, p)| p.stopped.is_some()).count(),
        space: state.space.all(&state.stores),
        certificate_end: state
            .certificate
            .as_ref()
            .and_then(crate::net::CertificateEnd::get),
    }
}

async fn overview(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let c = split(&state, req).await?;
    let a = authn(&state, &c).await?;
    authorize_admin(&state, &a, c.ip, "admin:ServerInfo", ADMIN_RESOURCE).await?;
    let (used, lost, queued) = state.meta.read_local(|v| {
        Ok((
            v.disks_in_use()?,
            v.lost_disks()?,
            v.repair_queue(QUEUE_SHOWN + 1)?.len(),
        ))
    })?;
    let (leader, voters, members) = {
        let m = state.meta.raft().metrics();
        let m = m.borrow_watched();
        let set = m.membership_config.membership();
        let voters: BTreeSet<RaftNodeId> = set.voter_ids().collect();
        let members: BTreeMap<_, _> = set.nodes().map(|(id, n)| (*id, n.addr.clone())).collect();
        (m.current_leader, voters, members)
    };
    let me = state.meta.id();
    let role = |id: RaftNodeId| match id {
        _ if leader == Some(id) => "leader",
        _ if voters.contains(&id) => "follower",
        _ if members.contains_key(&id) => "joining",
        _ => "not a member",
    };
    let online = online_disks(&state);
    let mut nodes = vec![json!({
        "id": me,
        "address": state.cluster.as_ref().map(|c| c.address.as_str()),
        "role": role(me),
        "online": true,
        "this": true,
        "version": noglobe_core::VERSION,
        "disks": state.stores.len(),
    })];
    let mut known: BTreeSet<_> = [me].into();
    for p in state.cluster.iter().flat_map(|c| c.peers.values()) {
        let info = p.info();
        known.insert(p.id);
        nodes.push(json!({
            "id": p.id,
            "address": p.address,
            "role": role(p.id),
            "online": p.is_alive(),
            "this": false,
            "version": info.as_ref().map(|i| i.version.as_str()),
            "disks": info.as_ref().map(|i| i.disks.len()),
            "last_seen_secs": p.last_seen().map(|d| d.as_secs()),
        }));
    }
    for (id, address) in members.iter().filter(|(id, _)| !known.contains(id)) {
        nodes.push(json!({
            "id": id, "address": address, "role": role(*id), "online": false, "this": false,
        }));
    }
    nodes.sort_by_key(|n| n["id"].as_u64());
    // Nodes of an older version say nothing about space.
    let mut space: BTreeMap<DiskId, Space> = BTreeMap::new();
    let here = state.stores.iter().map(|s| s.disk().superblock().disk_id);
    space.extend(here.zip(state.space.all(&state.stores)));
    for p in state.cluster.iter().flat_map(|c| c.peers.values()) {
        let disks = p.info().map(|i| i.disks).unwrap_or_default();
        space.extend(disks.into_iter().zip(p.space()));
    }
    space.retain(|_, s| s.size > 0);
    let all: BTreeSet<DiskId> = online.keys().chain(&used).chain(&lost).copied().collect();
    let disks: Vec<Value> = all
        .iter()
        .map(|d| {
            let status = match () {
                () if lost.contains(d) => "lost",
                () if online.contains_key(d) => "online",
                () => "missing",
            };
            json!({
                "id": d.to_string(),
                "node": online.get(d),
                "status": status,
                "in_use": used.contains(d),
                "size_bytes": space.get(d).map(|s| s.size),
                "free_bytes": space.get(d).map(|s| s.free),
                "accepts_data": space.get(d).map(|s| !s.tight),
            })
        })
        .collect();
    let (total, up) = self::voters(&state);
    let checks = scrub::all(&state).map_err(ApiError::internal)?;
    let checks: serde_json::Map<_, _> = checks
        .into_iter()
        .map(|(disk, p)| (disk, check_json(&p)))
        .collect();
    let moving = rebalance::load(&state).await.map_err(ApiError::internal);
    Ok(axum::Json(json!({
        "mode": if state.cluster.is_some() { "distributed" } else { "standalone" },
        "node": me,
        "leader": leader,
        "voters": { "total": total, "online": up, "needed": total / 2 + 1 },
        "nodes": nodes,
        "disks": disks,
        "repair": { "queued": queued.min(QUEUE_SHOWN), "more": queued > QUEUE_SHOWN },
        "scrub": { "days": state.config.storage.scrub_days, "disks": checks },
        "rebalance": moving.ok().map(|p| moving_json(&p)),
    }))
    .into_response())
}

fn secs(nanos: i64) -> Option<i64> {
    (nanos > 0).then_some(nanos / 1_000_000_000)
}

fn check_json(p: &scrub::Progress) -> Value {
    json!({
        "started_at": secs(p.started),
        "finished_at": p.finished.and_then(secs),
        "chunks": p.chunks,
        "bytes": p.bytes,
        "replaced": p.replaced,
        "lost": p.lost,
        "lost_objects": p.lost_objects,
        "stopped": p.stopped,
    })
}

fn moving_json(p: &rebalance::Progress) -> Value {
    json!({
        "running": p.running,
        "started_at": secs(p.started),
        "finished_at": p.finished.and_then(secs),
        "checked": p.checked,
        "moved": p.moved,
        "bytes": p.bytes,
        "failed": p.failed,
        "waiting": p.waiting,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    running: bool,
}

/// Start or stop moving existing data to where new data would go.
async fn rebalance(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (a, body) = change(&state, req, "admin:ManageDisks").await?;
    let on = parse::<Switch>(&body)?.running;
    require_same_version(&state)?;
    let done = rebalance::switch(&state, on).await;
    if done.map_err(ApiError::internal)? {
        let event = if on { "start" } else { "stop" };
        tracing::warn!(target: "audit", event = "cluster.rebalance", user = %a.user.name, change = event);
        state.upkeep.notify_one();
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Check all data of every disk now and not when the time has come.
async fn scrub(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (a, _) = change(&state, req, "admin:ManageDisks").await?;
    if state.config.storage.scrub_days == 0 {
        return Err(conflict(
            "the check is switched off: storage.scrub_days is 0",
        ));
    }
    require_same_version(&state)?;
    let mut begun = 0;
    for disk in online_disks(&state).into_keys() {
        let new = scrub::request(&state, disk).await;
        begun += usize::from(new.map_err(ApiError::internal)?);
    }
    if begun == 0 {
        return Err(conflict("every disk is being checked already"));
    }
    tracing::info!(target: "audit", event = "cluster.scrub", user = %a.user.name, disks = begun);
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn change(
    state: &AppState,
    req: Request,
    action: &str,
) -> ApiResult<(Authed, axum::body::Bytes)> {
    let c = split(state, req).await?;
    let a = authn(state, &c).await?;
    authorize_admin(state, &a, c.ip, action, ADMIN_RESOURCE).await?;
    Ok((a, c.body))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LostDisk {
    disk_id: DiskId,
}

async fn mark_lost(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (a, body) = change(&state, req, "admin:ManageDisks").await?;
    let disk = parse::<LostDisk>(&body)?.disk_id;
    if online_disks(&state).contains_key(&disk) {
        return Err(conflict(
            "this disk is online; stop its node or take the disk out of its configuration first",
        ));
    }
    let (used, lost) = state
        .meta
        .read(|v| Ok((v.disks_in_use()?, v.lost_disks()?)))
        .await?;
    if lost.contains(&disk) {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if !used.contains(&disk) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchDisk",
            "no data is recorded on this disk",
        ));
    }
    let cmd = Command::MarkDiskLost {
        disk_id: disk,
        at: state.clock.now(),
    };
    if let Err(e) = state.meta.write(cmd).await? {
        return Err(ApiError::internal(e));
    }
    tracing::warn!(target: "audit", event = "cluster.disk.lost", user = %a.user.name, %disk);
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn remove_node(
    State(state): State<Arc<AppState>>,
    Path(id): Path<RaftNodeId>,
    req: Request,
) -> ApiResult {
    let (a, _) = change(&state, req, "admin:ManageTopology").await?;
    let Some(cluster) = &state.cluster else {
        return Err(conflict("this is a standalone deployment"));
    };
    let alive = cluster.peers.get(&id).is_some_and(|p| p.is_alive());
    if id == state.meta.id() || alive {
        return Err(conflict(
            "this node is running; stop it first, then remove it",
        ));
    }
    let outcome = match state.meta.leader() {
        Some(l) if l == state.meta.id() => remove_member(&state.meta, id).await,
        Some(l) => cluster.ask_removal(l, id).await,
        None => Removal::Failed("the cluster has no leader at the moment".into()),
    };
    match outcome {
        Removal::Done => {
            tracing::warn!(target: "audit", event = "cluster.node.remove", user = %a.user.name, node = id);
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Removal::Unknown => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "NoSuchNode",
            "not a member of this cluster",
        )),
        Removal::Failed(m) => Err(conflict(m)),
    }
}
