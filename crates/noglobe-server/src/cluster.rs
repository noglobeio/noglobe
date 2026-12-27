//! Talking to the other nodes of a cluster (ADR-016).
//!
//! Nodes speak HTTP/1.1 over mutually authenticated TLS 1.3 on a dedicated
//! listener. A certificate from the cluster's own authority is the only
//! credential, and node `N` must present the name `node-N.noglobe.internal`,
//! whatever address it is reached at. Bodies are postcard, or raw bytes for
//! payload. HTTP/1.1 is deliberate: bulk transfers and Raft heartbeats use
//! different connections, so one cannot delay the other.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use futures_util::{StreamExt, TryStreamExt};
use noglobe_chunk::{ChunkError, ChunkStore, ChunkWriter, PACK_MAX};
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::{ChunkId, ClusterId, DiskId, IntentId, ObjectId};
use noglobe_meta::group::{Barrier, BoxFuture, Forward, GroupConfig, Reply};
use noglobe_meta::state_machine::{Snapshot, SnapshotData};
use noglobe_meta::types::{LogId, SnapshotMeta, Vote};
use noglobe_meta::{Command, CommandResult, MetaGroup, MetaNode, RaftNodeId, TypeConfig};
use openraft::AnyError;
use openraft::async_runtime::WatchReceiver;
use openraft::error::{NetworkError, RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::{RPCOption, RaftNetworkFactory, v2::RaftNetworkV2};
use openraft::raft::{
    AppendEntriesRequest, AppendError, AppendResult, ConflictHint, SnapshotResponse, VoteRequest,
    VoteResponse,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::ClusterConfig;
use crate::net;
use crate::space::{Meter, Space};

const CLUSTER_HEADER: &str = "x-noglobe-cluster";
/// A node that has not answered for this long takes no new data.
const ALIVE: Duration = Duration::from_secs(4);
/// For log entries, which the follower flushes before it answers.
const APPEND_TIMEOUT: Duration = Duration::from_secs(1);
const PROBE_EVERY: Duration = Duration::from_millis(200);
/// A node that neither answers a probe nor accepts a connection, each within
/// this time, is not waited for while others can do the work. A node that is
/// merely overloaded still accepts connections: its kernel does that.
const SILENCE: Duration = Duration::from_millis(300);
/// Longest wait for a peer to accept or return one piece of payload.
pub const IO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RPC: usize = 80 * 1024 * 1024;

#[must_use]
pub fn node_name(id: RaftNodeId) -> String {
    format!("node-{id}.noglobe.internal")
}

/// What a node tells its peers about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub id: RaftNodeId,
    pub version: String,
    pub disks: Vec<DiskId>,
    /// Has this node ever been part of a metadata group?
    pub initialized: bool,
}

#[derive(Debug)]
struct Seen {
    info: NodeInfo,
    /// Of each disk in `info`; empty for nodes before version 0.4.
    space: Vec<Space>,
    at: Instant,
}

/// One other node.
#[derive(Debug)]
pub struct Peer {
    pub id: RaftNodeId,
    pub address: String,
    base: String,
    http: reqwest::Client,
    seen: RwLock<Option<Seen>>,
    /// Does the node leave probes unanswered? See [`SILENCE`].
    silent: tokio::sync::watch::Sender<bool>,
}

/// Resolves every name to the configured address of this one peer.
#[derive(Debug)]
struct Fixed(String);

impl reqwest::dns::Resolve for Fixed {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let address = self.0.clone();
        Box::pin(async move {
            let found: Vec<_> = tokio::net::lookup_host(address).await?.collect();
            Ok(Box::new(found.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Why a call to a peer failed.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The request was never sent.
    #[error("node {0} is unreachable: {1}")]
    Connect(RaftNodeId, String),
    #[error("node {0} did not answer: {1}")]
    Transport(RaftNodeId, String),
    #[error("node {0} refused: {1} {2}")]
    Status(RaftNodeId, StatusCode, String),
}

fn chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        s = format!("{s}: {c}");
        cur = c.source();
    }
    s
}

impl Peer {
    fn error(&self, e: &reqwest::Error) -> CallError {
        if e.is_connect() {
            CallError::Connect(self.id, chain(e))
        } else {
            CallError::Transport(self.id, chain(e))
        }
    }

    async fn send(&self, r: reqwest::RequestBuilder) -> Result<reqwest::Response, CallError> {
        let r = r.send().await.map_err(|e| self.error(&e))?;
        if r.status().is_success() {
            return Ok(r);
        }
        let status = r.status();
        let text = r.text().await.unwrap_or_default();
        Err(CallError::Status(self.id, status, text))
    }

    async fn call<Q: Serialize, A: DeserializeOwned>(
        &self,
        path: &str,
        body: &Q,
        timeout: Duration,
    ) -> Result<A, CallError> {
        let bytes = self.call_raw(path, body, timeout).await?;
        postcard::from_bytes(&bytes).map_err(|e| CallError::Transport(self.id, e.to_string()))
    }

    async fn call_raw<Q: Serialize>(
        &self,
        path: &str,
        body: &Q,
        timeout: Duration,
    ) -> Result<Bytes, CallError> {
        let bad = |e: postcard::Error| CallError::Transport(self.id, e.to_string());
        let body = postcard::to_stdvec(body).map_err(bad)?;
        let req = self.http.post(format!("{}{path}", self.base));
        let r = self.send(req.timeout(timeout).body(body)).await?;
        r.bytes().await.map_err(|e| self.error(&e))
    }

    fn chunk_url(&self, disk: DiskId, chunk: ChunkId) -> String {
        format!("{}/chunk/{disk}/{chunk}", self.base)
    }

    /// `f`, given up as soon as the node stops answering probes: a connection to
    /// a machine that lost its power would otherwise hang until a timeout.
    async fn watched<T>(
        &self,
        f: impl Future<Output = Result<T, CallError>>,
    ) -> Result<T, CallError> {
        let mut silent = self.silent.subscribe();
        tokio::select! {
            biased;
            r = f => r,
            Ok(_) = silent.wait_for(|s| *s) => {
                Err(CallError::Transport(self.id, "it stopped answering".into()))
            }
        }
    }

    /// Verified bytes of a chunk, in the pieces in which they arrived.
    /// `patient` if there is no other place to read them from.
    pub async fn read_chunk(
        &self,
        disk: DiskId,
        chunk: ChunkId,
        (offset, len): (u64, u64),
        patient: bool,
    ) -> Result<Vec<Bytes>, CallError> {
        let read = self.read_piece(disk, chunk, offset, len);
        if patient {
            read.await
        } else {
            self.watched(read).await
        }
    }

    async fn read_piece(
        &self,
        disk: DiskId,
        chunk: ChunkId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<Bytes>, CallError> {
        let url = format!("{}?offset={offset}&len={len}", self.chunk_url(disk, chunk));
        let mut r = self.send(self.http.get(url).timeout(IO_TIMEOUT)).await?;
        let wrong = || CallError::Transport(self.id, "wrong length of the answer".into());
        let len = usize::try_from(len).map_err(|_| wrong())?;
        let (mut data, mut have) = (Vec::new(), 0);
        while let Some(b) = r.chunk().await.map_err(|e| self.error(&e))? {
            have += b.len();
            if have > len {
                return Err(wrong());
            }
            data.push(b);
        }
        if have != len {
            return Err(wrong());
        }
        Ok(data)
    }

    /// Length and digest of a chunk after reading all of it, if it is intact.
    pub async fn verify_chunk(
        &self,
        disk: DiskId,
        chunk: ChunkId,
    ) -> Result<Option<(u64, Checksum)>, CallError> {
        let path = format!("/chunk/{disk}/{chunk}/verify");
        self.call(&path, &(), Duration::from_secs(120)).await
    }

    pub async fn remove_chunk(&self, disk: DiskId, chunk: ChunkId) -> Result<(), CallError> {
        let r = self.http.delete(self.chunk_url(disk, chunk));
        self.send(r.timeout(IO_TIMEOUT)).await.map(|_| ())
    }

    pub async fn chunks_by_intent(
        &self,
        disk: DiskId,
        intents: &[IntentId],
    ) -> Result<Vec<ChunkId>, CallError> {
        let path = format!("/disk/{disk}/by-intent");
        self.call(&path, &intents, Duration::from_secs(120)).await
    }

    /// Write a small replica on this node; returns the digest it stored.
    pub async fn put_chunk(
        &self,
        disk: DiskId,
        chunk: NewChunk,
        data: Bytes,
    ) -> Result<Checksum, CallError> {
        let url = self.new_chunk_url(disk, chunk);
        let put = async {
            let r = self.http.put(url).timeout(IO_TIMEOUT).body(data);
            let r = self.send(r).await?;
            r.bytes().await.map_err(|e| self.error(&e))
        };
        let bytes = self.watched(put).await?;
        postcard::from_bytes(&bytes).map_err(|e| CallError::Transport(self.id, e.to_string()))
    }

    fn new_chunk_url(&self, disk: DiskId, chunk: NewChunk) -> String {
        format!(
            "{}?object={}&intent={}&max={}",
            self.chunk_url(disk, chunk.id),
            chunk.object,
            chunk.intent,
            chunk.max
        )
    }

    /// Start writing a replica on this node.
    pub fn write_chunk(
        self: &Arc<Self>,
        rt: &tokio::runtime::Handle,
        disk: DiskId,
        chunk: NewChunk,
    ) -> RemoteWriter {
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(1);
        let me = self.clone();
        let task = rt.spawn(async move {
            let body = futures_util::stream::unfold(rx, |mut rx| async {
                match rx.recv().await {
                    Some(b) if b.is_empty() => None, // end marker
                    Some(b) => Some((Ok(b), rx)),
                    // Closed without the marker: the writer gave up, and the
                    // peer must not take the shorter payload for complete.
                    None => Some((Err(std::io::Error::other("abandoned")), rx)),
                }
            });
            let url = me.new_chunk_url(disk, chunk);
            let put = async {
                let r = me.http.put(url).body(reqwest::Body::wrap_stream(body));
                let r = me.send(r).await?;
                r.bytes().await.map_err(|e| me.error(&e))
            };
            let bytes = me.watched(put).await?;
            Confirmed::decode(&bytes).map_err(|e| CallError::Transport(me.id, e.to_string()))
        });
        RemoteWriter {
            tx: Some(tx),
            task: Some(task),
        }
    }

    #[must_use]
    pub fn info(&self) -> Option<NodeInfo> {
        let seen = self.seen.read().ok()?;
        seen.as_ref().map(|s| s.info.clone())
    }

    /// Space on its disks, in the order of [`NodeInfo::disks`]; empty if the
    /// node does not say.
    #[must_use]
    pub fn space(&self) -> Vec<Space> {
        let seen = self.seen.read().ok();
        seen.and_then(|s| s.as_ref().map(|s| s.space.clone()))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.last_seen().is_some_and(|d| d < ALIVE)
    }

    /// Has the node answered the latest probe in time?
    #[must_use]
    pub fn answers(&self) -> bool {
        !*self.silent.borrow()
    }

    fn set_silent(&self, silent: bool) {
        let changed = self.silent.send_if_modified(|s| {
            let changed = *s != silent;
            *s = silent;
            changed
        });
        if changed && silent {
            tracing::warn!(node = self.id, address = %self.address, "node stopped answering");
        } else if changed {
            tracing::info!(node = self.id, address = %self.address, "node answers again");
        }
    }

    #[must_use]
    pub fn last_seen(&self) -> Option<Duration> {
        let seen = self.seen.read().ok()?;
        seen.as_ref().map(|s| s.at.elapsed())
    }

    async fn accepts(&self) -> bool {
        let c = tokio::net::TcpStream::connect(&self.address);
        matches!(tokio::time::timeout(SILENCE, c).await, Ok(Ok(_)))
    }

    async fn probe(&self) -> bool {
        let r = self.call_raw("/node", &(), Duration::from_secs(2)).await;
        let r = r.and_then(|b| {
            decode_node(&b).map_err(|e| CallError::Transport(self.id, e.to_string()))
        });
        match r {
            Ok((info, space)) if info.id == self.id => {
                let was = self.is_alive();
                if let Ok(mut s) = self.seen.write() {
                    *s = Some(Seen {
                        info,
                        space,
                        at: Instant::now(),
                    });
                }
                if !was {
                    tracing::info!(node = self.id, address = %self.address, "node is reachable");
                }
                true
            }
            Ok((info, _)) => {
                tracing::warn!(expected = self.id, got = info.id, address = %self.address, "a different node answers at this address");
                false
            }
            Err(e) => {
                tracing::debug!(node = self.id, error = %e, "node probe failed");
                false
            }
        }
    }
}

/// Nodes before version 0.4 say nothing about space.
fn decode_node(b: &[u8]) -> Result<(NodeInfo, Vec<Space>), postcard::Error> {
    let (info, rest) = postcard::take_from_bytes(b)?;
    let space = if rest.is_empty() {
        Vec::new()
    } else {
        postcard::from_bytes(rest)?
    };
    Ok((info, space))
}

/// Identity of a chunk about to be written.
#[derive(Debug, Clone, Copy)]
pub struct NewChunk {
    pub id: ChunkId,
    pub object: ObjectId,
    pub intent: IntentId,
    pub max: u64,
}

/// What a node made durable, as it saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmed {
    pub digest: Checksum,
    /// Not reported by nodes of version 0.1.
    pub crc32c: Option<u32>,
}

impl Confirmed {
    fn decode(b: &[u8]) -> Result<Self, postcard::Error> {
        let (digest, rest) = postcard::take_from_bytes(b)?;
        let crc32c = if rest.is_empty() {
            None
        } else {
            Some(postcard::from_bytes(rest)?)
        };
        Ok(Self { digest, crc32c })
    }
}

/// A replica being streamed to another node.
#[derive(Debug)]
pub struct RemoteWriter {
    tx: Option<tokio::sync::mpsc::Sender<Bytes>>,
    task: Option<tokio::task::JoinHandle<Result<Confirmed, CallError>>>,
}

impl RemoteWriter {
    async fn push(&self, b: Bytes) -> Result<(), String> {
        let tx = self.tx.as_ref().ok_or("already finished")?;
        tokio::time::timeout(IO_TIMEOUT, tx.send(b))
            .await
            .map_err(|_| "the node accepts no data".to_string())?
            .map_err(|_| "the node closed the transfer".to_string())
    }

    /// Hand over data; returns as soon as one batch or less is waiting.
    pub async fn write(&self, b: Bytes) -> Result<(), String> {
        if b.is_empty() {
            return Ok(());
        }
        self.push(b).await
    }

    /// There is no more data: the peer makes the replica durable.
    pub async fn end(&mut self) {
        // If the peer failed early, its answer says more than the send error.
        let _ = self.push(Bytes::new()).await;
        self.tx = None;
    }

    /// Wait until the peer reports the replica durable.
    pub async fn finish(mut self) -> Result<Confirmed, String> {
        if self.tx.is_some() {
            self.end().await;
        }
        let mut task = self.task.take().ok_or("already finished")?;
        match tokio::time::timeout(IO_TIMEOUT * 2, &mut task).await {
            Ok(Ok(r)) => r.map_err(|e| e.to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => {
                task.abort();
                Err("the node did not confirm in time".into())
            }
        }
    }
}

impl Drop for RemoteWriter {
    /// Giving up cuts the connection, which makes the peer discard the
    /// unfinished file.
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// This node's view of the cluster.
#[derive(Debug)]
pub struct Cluster {
    pub id: RaftNodeId,
    pub address: String,
    pub peers: BTreeMap<RaftNodeId, Arc<Peer>>,
    /// Raft timing for this node's groups, from the configuration.
    pub timing: GroupConfig,
}

impl Cluster {
    pub fn new(c: &ClusterConfig, cluster_id: ClusterId) -> anyhow::Result<Self> {
        let read =
            |p: &PathBuf| std::fs::read(p).with_context(|| format!("reading {}", p.display()));
        let ca = reqwest::Certificate::from_pem(&read(&c.ca_file)?).context("cluster CA")?;
        let mut pem = read(&c.cert_file)?;
        pem.push(b'\n');
        pem.extend(read(&c.key_file)?);
        let identity = reqwest::Identity::from_pem(&pem).context("cluster node certificate")?;
        let mut headers = HeaderMap::new();
        headers.insert(CLUSTER_HEADER, cluster_id.to_string().parse()?);
        let mut address = String::new();
        let mut peers = BTreeMap::new();
        for p in &c.peers {
            if p.id == c.node {
                address.clone_from(&p.address);
                continue;
            }
            let port = p.address.rsplit_once(':').map_or("", |(_, port)| port);
            let http = net::tune(reqwest::Client::builder())
                .tls_certs_only([ca.clone()])
                .identity(identity.clone())
                .tls_version_min(reqwest::tls::Version::TLS_1_3)
                .https_only(true)
                .no_proxy()
                .http1_only()
                .redirect(reqwest::redirect::Policy::none())
                .default_headers(headers.clone())
                .dns_resolver(Arc::new(Fixed(p.address.clone())))
                .build()
                .context("cluster client")?;
            let peer = Peer {
                id: p.id,
                address: p.address.clone(),
                base: format!("https://{}:{port}", node_name(p.id)),
                http,
                seen: RwLock::new(None),
                silent: tokio::sync::watch::Sender::new(false),
            };
            peers.insert(p.id, Arc::new(peer));
        }
        Ok(Self {
            id: c.node,
            address,
            peers,
            timing: group_config(c),
        })
    }

    /// Which reachable node holds `disk`?
    #[must_use]
    pub fn owner(&self, disk: DiskId) -> Option<&Arc<Peer>> {
        self.peers
            .values()
            .find(|p| p.info().is_some_and(|i| i.disks.contains(&disk)))
    }

    /// Keep the view of the peers current. Runs until the task is dropped.
    pub async fn watch(self: Arc<Self>) {
        futures_util::future::join_all(self.peers.values().map(|p| self.watch_peer(p))).await;
    }

    async fn watch_peer(&self, peer: &Peer) {
        loop {
            let mut probe = std::pin::pin!(peer.probe());
            let answered = match tokio::time::timeout(SILENCE, &mut probe).await {
                Ok(r) => r,
                Err(_) => {
                    if !peer.accepts().await {
                        self.suspect(peer);
                    }
                    probe.await
                }
            };
            if answered {
                peer.set_silent(false);
            } else if !peer.is_alive() || !peer.accepts().await {
                self.suspect(peer);
            }
            tokio::time::sleep(PROBE_EVERY).await;
        }
    }

    /// If no other node answers either, the fault is probably on this side.
    fn suspect(&self, peer: &Peer) {
        if peer.info().is_none() {
            return; // not started yet
        }
        let mut others = self.peers.values().filter(|p| p.id != peer.id);
        if others.any(|p| p.answers()) {
            peer.set_silent(true);
        }
    }

    /// As leader, bring configured nodes that are not members yet into the
    /// metadata group. Members are only ever added here; removing one is an
    /// operator's decision.
    pub async fn admit(self: Arc<Self>, meta: MetaGroup) {
        loop {
            tokio::time::sleep(PROBE_EVERY).await;
            if !meta.is_leader() {
                continue;
            }
            for p in self.peers.values().filter(|p| p.is_alive()) {
                // A node with old group state was removed on purpose, or
                // belongs elsewhere.
                if p.info().is_none_or(|i| i.initialized) {
                    continue;
                }
                let known = {
                    let m = meta.raft().metrics();
                    let m = m.borrow_watched();
                    m.membership_config.membership().get_node(&p.id).is_some()
                };
                if known {
                    continue;
                }
                let node = MetaNode {
                    addr: p.address.clone(),
                };
                tracing::info!(node = p.id, address = %p.address, "adding node to the cluster");
                let join = async {
                    meta.raft().add_learner(p.id, node, true).await?;
                    let voter = openraft::ChangeMembers::AddVoterIds([p.id].into());
                    meta.raft().change_membership(voter, true).await
                };
                match tokio::time::timeout(Duration::from_secs(60), join).await {
                    Ok(Ok(_)) => tracing::info!(node = p.id, "node is a full member"),
                    Ok(Err(e)) => tracing::warn!(node = p.id, error = %e, "cannot add node"),
                    Err(_) => tracing::warn!(node = p.id, "adding the node timed out"),
                }
            }
        }
    }
}

// ---------------------------------------------------------------- client: Raft

#[derive(Debug, Serialize, Deserialize)]
enum WireAppend {
    Ok(Option<LogId>),
    Conflict(LogId, Option<Vec<LogId>>),
    HigherVote(Vote),
}

#[derive(Debug, Serialize, Deserialize)]
struct SnapshotHead {
    vote: Vote,
    meta: SnapshotMeta,
}

/// Raft transport of one node.
#[derive(Debug, Clone)]
pub struct Network(pub Arc<Cluster>);

#[derive(Debug)]
pub struct Connection {
    peer: Option<Arc<Peer>>,
    target: RaftNodeId,
}

impl RaftNetworkFactory<TypeConfig> for Network {
    type Network = Connection;

    async fn new_client(&mut self, target: RaftNodeId, _node: &MetaNode) -> Connection {
        Connection {
            peer: self.0.peers.get(&target).cloned(),
            target,
        }
    }
}

fn rpc_error(e: &CallError) -> RPCError<TypeConfig> {
    let any = AnyError::error(e.to_string());
    match e {
        CallError::Connect(..) => RPCError::Unreachable(Unreachable::new(&any)),
        _ => RPCError::Network(NetworkError::new(&any)),
    }
}

impl Connection {
    fn peer(&self) -> Result<&Arc<Peer>, RPCError<TypeConfig>> {
        self.peer.as_ref().ok_or_else(|| {
            RPCError::Unreachable(Unreachable::new(&AnyError::error(format!(
                "node {} is not in this node's configuration",
                self.target
            ))))
        })
    }

    async fn rpc<Q: Serialize, A: DeserializeOwned>(
        &self,
        path: &str,
        q: &Q,
        o: &RPCOption,
    ) -> Result<A, RPCError<TypeConfig>> {
        let r = self.peer()?.call(path, q, o.hard_ttl()).await;
        r.map_err(|e| rpc_error(&e))
    }
}

impl RaftNetworkV2<TypeConfig> for Connection {
    type SnapshotData = SnapshotData;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        // The option is made for heartbeats. A follower with a busy disk needs
        // longer to flush entries, and sending them again would only add work.
        let limit = if rpc.entries.is_empty() {
            option.hard_ttl()
        } else {
            option.hard_ttl().max(APPEND_TIMEOUT)
        };
        let answer = self.peer()?.call("/raft/append", &rpc, limit).await;
        Ok(match answer.map_err(|e| rpc_error(&e))? {
            WireAppend::Ok(l) => Ok(l),
            WireAppend::Conflict(log_id, hint) => Err(AppendError::Conflict {
                log_id,
                hint: hint.map(ConflictHint::new),
            }),
            WireAppend::HigherVote(v) => Err(AppendError::HigherVote(v)),
        })
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.rpc("/raft/vote", &rpc, &option).await
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.rpc("/raft/pre-vote", &rpc, &option).await
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + Send + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let stream_err =
            |e: String| StreamingError::Network(NetworkError::new(&AnyError::error(e)));
        let peer = match self.peer() {
            Ok(p) => p.clone(),
            Err(e) => return Err(stream_err(e.to_string())),
        };
        let (meta, data) = (snapshot.meta.clone(), snapshot.snapshot);
        let write = tokio::task::spawn_blocking(move || data.into_file(&meta)).await;
        let file = write.map_err(|e| stream_err(e.to_string()))?;
        let file = file.map_err(|e| stream_err(e.to_string()))?;
        let head = SnapshotHead {
            vote,
            meta: snapshot.meta,
        };
        let head = postcard::to_stdvec(&head).map_err(|e| stream_err(e.to_string()))?;
        let len = u32::try_from(head.len()).map_err(|e| stream_err(e.to_string()))?;
        let prefix = Bytes::from([&len.to_le_bytes()[..], &head].concat());
        let file = tokio::fs::File::from_std(file);
        let pieces = futures_util::stream::try_unfold(file, |mut f| async move {
            use tokio::io::AsyncReadExt;
            let mut buf = Vec::with_capacity(1 << 20);
            let n = (&mut f).take(1 << 20).read_to_end(&mut buf).await?;
            Ok::<_, std::io::Error>((n > 0).then_some((Bytes::from(buf), f)))
        });
        let body = futures_util::stream::once(async { Ok(prefix) }).chain(pieces);
        let send = async {
            let req = peer
                .http
                .post(format!("{}/raft/snapshot", peer.base))
                .body(reqwest::Body::wrap_stream(body));
            let r = peer.send(req).await.map_err(|e| e.to_string())?;
            let b = r.bytes().await.map_err(|e| e.to_string())?;
            postcard::from_bytes(&b).map_err(|e| e.to_string())
        };
        tokio::select! {
            r = send => r.map_err(stream_err),
            closed = cancel => Err(StreamingError::Closed(closed)),
        }
    }
}

impl Forward for Cluster {
    fn write(
        &self,
        leader: RaftNodeId,
        cmd: Command,
    ) -> BoxFuture<'_, Reply<(u64, CommandResult)>> {
        Box::pin(self.ask(leader, "/meta/write", cmd))
    }

    fn barrier(&self, leader: RaftNodeId) -> BoxFuture<'_, Reply<Barrier>> {
        Box::pin(self.ask(leader, "/meta/barrier", ()))
    }
}

impl Cluster {
    async fn ask<Q: Serialize, A: DeserializeOwned>(
        &self,
        leader: RaftNodeId,
        path: &str,
        q: Q,
    ) -> Reply<A> {
        let Some(peer) = self.peers.get(&leader) else {
            return Reply::NotLeader;
        };
        match peer.call(path, &q, Duration::from_secs(10)).await {
            Ok(r) => r,
            Err(CallError::Connect(..)) => Reply::NotLeader,
            Err(e) => Reply::Failed(e.to_string()),
        }
    }
}

/// Result of taking a node out of the metadata group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Removal {
    Done,
    /// Not a member.
    Unknown,
    Failed(String),
}

/// On the leader: take a stopped node out of the metadata group.
pub async fn remove_member(meta: &MetaGroup, id: RaftNodeId) -> Removal {
    let (member, voter) = {
        let m = meta.raft().metrics();
        let m = m.borrow_watched();
        let set = m.membership_config.membership();
        let voter = set.voter_ids().any(|v| v == id);
        (set.get_node(&id).is_some(), voter)
    };
    if !member {
        return Removal::Unknown;
    }
    let change = if voter {
        openraft::ChangeMembers::RemoveVoters([id].into())
    } else {
        openraft::ChangeMembers::RemoveNodes([id].into())
    };
    let change = meta.raft().change_membership(change, false);
    match tokio::time::timeout(Duration::from_secs(8), change).await {
        Ok(Ok(_)) => Removal::Done,
        Ok(Err(e)) => Removal::Failed(e.to_string()),
        Err(_) => Removal::Failed("no majority of the nodes confirmed the change in time".into()),
    }
}

impl Cluster {
    /// Ask the leader to remove node `id`.
    pub async fn ask_removal(&self, leader: RaftNodeId, id: RaftNodeId) -> Removal {
        let Some(peer) = self.peers.get(&leader) else {
            return Removal::Failed("the leader is not in this node's configuration".into());
        };
        let r = peer.call("/meta/remove-node", &id, Duration::from_secs(10));
        r.await.unwrap_or_else(|e| Removal::Failed(e.to_string()))
    }
}

/// Timers for a group whose members are separate machines. A leader is replaced
/// after 0.6 to 0.8 seconds of silence. An overloaded leader is not affected
/// (heartbeats wait for no disk), and a node with a bad connection asks the
/// others first (Pre-Vote).
#[must_use]
pub fn group_config(c: &ClusterConfig) -> GroupConfig {
    GroupConfig {
        heartbeat_ms: c.heartbeat_ms,
        election_timeout_min_ms: c.election_timeout_min_ms,
        election_timeout_max_ms: c.election_timeout_max_ms,
        ..GroupConfig::default()
    }
}

// ---------------------------------------------------------------------- server

/// What the cluster listener serves from.
#[derive(Debug, Clone)]
pub struct Local {
    pub id: RaftNodeId,
    pub cluster_id: ClusterId,
    pub stores: Arc<Vec<ChunkStore>>,
    pub space: Arc<Meter>,
    pub meta: MetaGroup,
    /// Where a snapshot is received (same filesystem as the metadata).
    pub incoming: PathBuf,
}

struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

fn failed(e: impl std::fmt::Display) -> Refusal {
    Refusal(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn bad(e: impl std::fmt::Display) -> Refusal {
    Refusal(StatusCode::BAD_REQUEST, e.to_string())
}

type Answer<T = Response> = Result<T, Refusal>;

fn decode<T: DeserializeOwned>(b: &[u8]) -> Answer<T> {
    postcard::from_bytes(b).map_err(bad)
}

fn encode<T: Serialize>(v: &T) -> Answer {
    postcard::to_stdvec(v)
        .map(IntoResponse::into_response)
        .map_err(failed)
}

pub fn router(local: Local) -> Router {
    let check = local.cluster_id.to_string();
    Router::new()
        .route("/node", post(node))
        .route("/raft/append", post(append))
        .route("/raft/vote", post(vote))
        .route("/raft/pre-vote", post(pre_vote))
        .route("/meta/write", post(write))
        .route("/meta/barrier", post(barrier))
        .route("/meta/remove-node", post(remove_node))
        .route("/disk/{disk}/by-intent", post(by_intent))
        .route("/chunk/{disk}/{chunk}/verify", post(verify))
        .layer(DefaultBodyLimit::max(MAX_RPC))
        .route("/raft/snapshot", post(snapshot))
        .route(
            "/chunk/{disk}/{chunk}",
            put(put_chunk).get(read).delete(remove),
        )
        .route("/health", get(|| async { "ok\n" }))
        .layer(axum::middleware::from_fn(
            move |req: Request, next: Next| {
                // Guards against a certificate authority shared by two clusters.
                let same = req
                    .headers()
                    .get(CLUSTER_HEADER)
                    .is_some_and(|v| v == check.as_str());
                async move {
                    if same {
                        next.run(req).await
                    } else {
                        (StatusCode::MISDIRECTED_REQUEST, "different cluster").into_response()
                    }
                }
            },
        ))
        .with_state(local)
}

async fn node(State(l): State<Local>) -> Answer {
    let info = NodeInfo {
        id: l.id,
        version: noglobe_core::VERSION.to_string(),
        disks: l
            .stores
            .iter()
            .map(|s| s.disk().superblock().disk_id)
            .collect(),
        initialized: l.meta.raft().is_initialized().await.map_err(failed)?,
    };
    // Older nodes read the first part and ignore what follows.
    encode(&(info, l.space.all(&l.stores)))
}

async fn append(State(l): State<Local>, b: Bytes) -> Answer {
    let r = l
        .meta
        .raft()
        .append_entries(decode(&b)?)
        .await
        .map_err(failed)?;
    encode(&match r {
        Ok(l) => WireAppend::Ok(l),
        Err(AppendError::Conflict { log_id, hint }) => {
            WireAppend::Conflict(log_id, hint.map(|h| h.log_ids))
        }
        Err(AppendError::HigherVote(v)) => WireAppend::HigherVote(v),
    })
}

async fn vote(State(l): State<Local>, b: Bytes) -> Answer {
    encode(&l.meta.raft().vote(decode(&b)?).await.map_err(failed)?)
}

async fn pre_vote(State(l): State<Local>, b: Bytes) -> Answer {
    encode(&l.meta.raft().pre_vote(decode(&b)?).await.map_err(failed)?)
}

async fn write(State(l): State<Local>, b: Bytes) -> Answer {
    // Finishes even if the asking node goes away.
    let cmd: Command = decode(&b)?;
    let r = tokio::spawn(async move { l.meta.write_here(&cmd).await });
    encode(&r.await.map_err(failed)?)
}

async fn barrier(State(l): State<Local>) -> Answer {
    encode(&l.meta.barrier_here().await)
}

async fn remove_node(State(l): State<Local>, b: Bytes) -> Answer {
    encode(&remove_member(&l.meta, decode(&b)?).await)
}

async fn snapshot(State(l): State<Local>, body: Body) -> Answer {
    use tokio::io::AsyncWriteExt;
    let std_file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&l.incoming)
        .map_err(failed)?;
    // Unnamed from here on: nothing is left behind however this ends.
    std::fs::remove_file(&l.incoming).map_err(failed)?;
    let mut file = tokio::fs::File::from_std(std_file);
    let mut stream = body.into_data_stream();
    let (mut buf, mut head) = (Vec::new(), None);
    while let Some(b) = stream.try_next().await.map_err(bad)? {
        if head.is_some() {
            file.write_all(&b).await.map_err(failed)?;
            continue;
        }
        buf.extend_from_slice(&b);
        if buf.len() < 4 {
            continue;
        }
        let end = 4 + u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if end > 1 << 20 {
            return Err(bad("oversized snapshot header"));
        }
        if buf.len() >= end {
            head = Some(decode::<SnapshotHead>(&buf[4..end])?);
            file.write_all(&buf[end..]).await.map_err(failed)?;
        }
    }
    let head = head.ok_or_else(|| bad("incomplete snapshot"))?;
    file.flush().await.map_err(failed)?;
    let s = Snapshot {
        meta: head.meta,
        snapshot: SnapshotData::File(file.into_std().await),
    };
    let r = l.meta.raft().install_full_snapshot(head.vote, s).await;
    encode(&r.map_err(failed)?)
}

impl Local {
    fn store(&self, disk: DiskId) -> Answer<usize> {
        self.stores
            .iter()
            .position(|s| s.disk().superblock().disk_id == disk)
            .ok_or_else(|| Refusal(StatusCode::NOT_FOUND, format!("no disk {disk} here")))
    }
}

fn ids(p: &(String, String)) -> Answer<(DiskId, ChunkId)> {
    Ok((p.0.parse().map_err(bad)?, p.1.parse().map_err(bad)?))
}

/// Run file IO on a blocking thread.
async fn on_disk<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ChunkError> + Send + 'static,
) -> Answer<T> {
    let r = tokio::task::spawn_blocking(f).await.map_err(failed)?;
    r.map_err(refusal)
}

fn refusal(e: ChunkError) -> Refusal {
    let status = match e {
        ChunkError::NotFound(_) => StatusCode::NOT_FOUND,
        ChunkError::AlreadyExists(_) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    Refusal(status, e.to_string())
}

async fn put_chunk(
    State(l): State<Local>,
    Path(p): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    body: Body,
) -> Answer {
    let (disk, chunk) = ids(&p)?;
    let i = l.store(disk)?;
    let arg = |k: &str| q.get(k).ok_or_else(|| bad(format!("missing {k}")));
    let object: ObjectId = arg("object")?.parse().map_err(bad)?;
    let intent: IntentId = arg("intent")?.parse().map_err(bad)?;
    let max: u64 = arg("max")?.parse().map_err(bad)?;
    let no_space = || {
        let why = format!("disk {disk} has no space left for new data");
        Refusal(StatusCode::INSUFFICIENT_STORAGE, why)
    };
    if l.space.read(&l.stores, i).tight {
        return Err(no_space());
    }
    if max <= PACK_MAX {
        let limit = usize::try_from(max).map_err(bad)?;
        let data = axum::body::to_bytes(body, limit).await.map_err(bad)?;
        let digest = blake3::hash(&data);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let done = Box::new(move |r| {
            let _ = tx.send(r);
        });
        l.stores[i].append((chunk, object, intent), *digest.as_bytes(), &[&data], done);
        rx.await.map_err(failed)?.map_err(refusal)?;
        return encode(&Checksum {
            algorithm: ChecksumAlgorithm::Blake3,
            digest: digest.as_bytes().to_vec(),
        });
    }
    let s = l.stores.clone();
    let mut w = on_disk(move || s[i].create(chunk, object, intent, max)).await?;
    let mut stream = body.into_data_stream();
    // Dropping `w` on any error below removes the unfinished file.
    while let Some(first) = next_piece(&mut stream).await? {
        let mut batch = vec![first];
        let mut size = batch[0].len();
        while size < 1 << 20 {
            match futures_util::future::FutureExt::now_or_never(stream.next()) {
                Some(Some(b)) => {
                    let b = b.map_err(bad)?;
                    size += b.len();
                    batch.push(b);
                }
                _ => break,
            }
        }
        if l.space.read(&l.stores, i).full {
            return Err(no_space());
        }
        w = on_disk(move || write_all(w, &batch)).await?;
    }
    let info = on_disk(move || w.finish()).await?;
    // Older nodes read the digest and ignore what follows.
    encode(&(info.digest, info.crc32c))
}

fn write_all(mut w: ChunkWriter, batch: &[Bytes]) -> Result<ChunkWriter, ChunkError> {
    batch.iter().try_for_each(|b| w.write(b))?;
    Ok(w)
}

async fn next_piece(s: &mut axum::body::BodyDataStream) -> Answer<Option<Bytes>> {
    tokio::time::timeout(Duration::from_secs(60), s.try_next())
        .await
        .map_err(|_| Refusal(StatusCode::REQUEST_TIMEOUT, "sender is stalled".into()))?
        .map_err(bad)
}

async fn read(
    State(l): State<Local>,
    Path(p): Path<(String, String)>,
    Query(q): Query<HashMap<String, u64>>,
) -> Answer {
    let (disk, chunk) = ids(&p)?;
    let i = l.store(disk)?;
    let (offset, len) = match (q.get("offset"), q.get("len")) {
        (Some(o), Some(n)) if *n <= 16 << 20 => (*o, *n),
        _ => return Err(bad("offset and len are required")),
    };
    let data = on_disk(move || l.stores[i].open_shared(chunk)?.read(offset, len)).await?;
    Ok(data.into_response())
}

async fn verify(State(l): State<Local>, Path(p): Path<(String, String)>) -> Answer {
    let (disk, chunk) = ids(&p)?;
    let i = l.store(disk)?;
    encode(&on_disk(move || Ok(verified(&l.stores[i], chunk))).await?)
}

/// Read a whole chunk; `None` if it is absent or damaged. A damaged file is
/// moved to quarantine so an intact copy can take its place.
#[must_use]
pub fn verified(s: &ChunkStore, chunk: ChunkId) -> Option<(u64, Checksum)> {
    let r = s.open(chunk).and_then(|mut r| {
        r.verify()?;
        Ok((r.len(), r.digest()))
    });
    match r {
        Ok(v) => Some(v),
        Err(ChunkError::NotFound(_)) => None,
        Err(e) => {
            tracing::error!(error = %e, "damaged chunk");
            if let ChunkError::Corrupt { .. } = e
                && let Err(e) = s.quarantine(chunk, "failed verification during repair")
            {
                tracing::error!(error = %e, "cannot quarantine chunk");
            }
            None
        }
    }
}

async fn remove(State(l): State<Local>, Path(p): Path<(String, String)>) -> Answer {
    let (disk, chunk) = ids(&p)?;
    let i = l.store(disk)?;
    on_disk(move || l.stores[i].remove(chunk)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn by_intent(State(l): State<Local>, Path(disk): Path<String>, b: Bytes) -> Answer {
    let i = l.store(disk.parse().map_err(bad)?)?;
    let intents: Vec<IntentId> = decode(&b)?;
    encode(&on_disk(move || chunks_by_intent(&l.stores[i], &intents)).await?)
}

/// Chunk files written under any of `intents`.
pub fn chunks_by_intent(s: &ChunkStore, intents: &[IntentId]) -> Result<Vec<ChunkId>, ChunkError> {
    let wanted: std::collections::HashSet<_> = intents.iter().collect();
    let mut found = Vec::new();
    for id in s.list()? {
        match s.open(id) {
            Ok(r) if wanted.contains(&r.header().intent_id) => found.push(id),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "unreadable chunk during orphan scan"),
        }
    }
    Ok(found)
}
