//! Noglobe server library. The `noglobed` binary is a thin wrapper around
//! [`Server`]; tests drive the same code paths.
//!
//! Scope so far: configuration, disk opening (never formatting), the
//! standalone metadata group and IAM, the S3 API with its object data path,
//! background garbage collection, the web console with its API, and the admin
//! listener (health, readiness, info, Prometheus metrics).

pub mod admin;
pub mod auth;
mod bucket_settings_api;
pub mod buckets_api;
pub mod cluster;
mod cluster_api;
pub mod config;
pub mod console;
pub mod delivery;
pub mod hashing;
pub mod iam_api;
pub mod identity;
pub mod keyfile;
pub mod kms;
pub mod lifecycle;
pub mod maintenance;
pub mod metrics;
pub mod net;
pub mod objects;
pub mod oidc;
mod preview;
pub mod rebalance;
pub mod s3;
pub mod scrub;
pub mod sealing;
pub mod security_api;
mod sharing_api;
pub mod space;
pub mod sso;
pub mod startup;
pub mod state;
pub mod targets;
pub mod trial;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Context;
use tokio::net::TcpListener;

pub use config::Config;
pub use state::AppState;

/// A server whose listeners are bound but not yet serving.
#[derive(Debug)]
pub struct Server {
    state: Arc<AppState>,
    s3: TcpListener,
    admin: TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
    /// Cluster tasks; they end with the server.
    links: Vec<tokio::task::JoinHandle<()>>,
}

/// Start the cluster listener and wait until this node is a member that can
/// serve metadata.
async fn join_cluster(
    c: &config::ClusterConfig,
    stores: &Arc<Vec<noglobe_chunk::ChunkStore>>,
    space: &Arc<space::Meter>,
) -> anyhow::Result<(
    noglobe_meta::MetaGroup,
    Arc<cluster::Cluster>,
    Vec<tokio::task::JoinHandle<()>>,
)> {
    let disk = stores.first().context("no disks")?.disk();
    let cluster_id = disk.superblock().cluster_id;
    let tls = net::cluster_tls(&c.ca_file, &c.cert_file, &c.key_file)?;
    let view = Arc::new(cluster::Cluster::new(c, cluster_id)?);
    let listener = TcpListener::bind(c.listen)
        .await
        .with_context(|| format!("binding cluster listener {}", c.listen))?;
    let meta = identity::open_member(disk, view.clone()).await?;
    let local = cluster::Local {
        id: c.node,
        cluster_id,
        stores: stores.clone(),
        space: space.clone(),
        meta: meta.clone(),
        incoming: identity::group_dir(disk).join("incoming-snapshot"),
    };
    // Never stopped through the channel: peers must reach this node until
    // its last request is done.
    let (keep, stop) = tokio::sync::watch::channel(false);
    let links = vec![
        tokio::spawn(async move {
            let _keep = keep;
            if let Err(e) = net::serve(listener, cluster::router(local), Some(tls), stop).await {
                tracing::error!(error = %e, "cluster listener failed");
            }
        }),
        tokio::spawn(view.clone().watch()),
        tokio::spawn(view.clone().admit(meta.clone())),
    ];
    let mut told = false;
    while let Err(e) = meta.read(|_| Ok(())).await {
        if !told {
            tracing::info!(node = c.node, reason = %e, "waiting for the cluster (a new node must be reachable by the leader, a restarted one needs a majority)");
            told = true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    tracing::info!(node = c.node, leader = ?meta.leader(), "joined the cluster");
    Ok((meta, view, links))
}

/// Resolves when the metadata group has given up, with the reason.
async fn metadata_failure(state: &AppState) -> String {
    use openraft::async_runtime::WatchReceiver;
    loop {
        if let Err(e) = &state.meta.raft().metrics().borrow_watched().running_state {
            return e.to_string();
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

impl Server {
    /// Open disks and bind listeners. Fails without side effects on disks
    /// other than lock files if anything is wrong.
    pub async fn bind(config: Config) -> anyhow::Result<Self> {
        config.validate()?;
        let stores = {
            let config = config.clone();
            tokio::task::spawn_blocking(move || startup::open_stores(&config))
                .await
                .context("disk open task panicked")??
        };
        let s3 = TcpListener::bind(config.s3.listen)
            .await
            .with_context(|| format!("binding S3 listener {}", config.s3.listen))?;
        let admin = TcpListener::bind(config.admin.listen)
            .await
            .with_context(|| format!("binding admin listener {}", config.admin.listen))?;
        let (tls, certificate) = match (&config.s3.tls_cert_file, &config.s3.tls_key_file) {
            (Some(c), Some(k)) => {
                let (tls, end) = net::public_tls(c, k).context("S3 listener TLS")?;
                (Some(tls), Some(end))
            }
            _ => (None, None),
        };
        let stores = Arc::new(stores);
        let space = space::Meter::new(stores.len(), config.storage.keep_free_gib);
        let space = Arc::new(space);
        let first = stores.first().context("no disks")?.disk();
        let (meta, cluster, links) = match &config.cluster {
            None => (identity::open_group(first).await?, None, Vec::new()),
            Some(c) => {
                let (m, c, links) = join_cluster(c, &stores, &space).await?;
                (m, Some(c), links)
            }
        };
        let ident = match identity::load(&config, &meta).await {
            Ok(i) => i,
            Err(e) => {
                let _ = meta.shutdown().await;
                return Err(e);
            }
        };
        let mut state = AppState::with_cluster(config, stores, meta, ident, cluster, space);
        state.certificate = certificate;
        let state = Arc::new(state);
        if tls.is_none() && !state.config.s3.listen.ip().is_loopback() {
            tracing::warn!(
                "the S3 API is served without TLS on a network address; object data is not encrypted in transit"
            );
        }
        // In a cluster, open intents may belong to uploads on other nodes;
        // those of a crashed node expire instead.
        if state.cluster.is_none() {
            maintenance::recover(&state).await?;
        }
        Ok(Self {
            state,
            s3,
            admin,
            tls,
            links,
        })
    }

    #[must_use]
    pub fn state(&self) -> &Arc<AppState> {
        &self.state
    }

    pub fn s3_addr(&self) -> std::io::Result<SocketAddr> {
        self.s3.local_addr()
    }

    pub fn admin_addr(&self) -> std::io::Result<SocketAddr> {
        self.admin.local_addr()
    }

    /// Serve until `shutdown` resolves, then drain in-flight requests.
    pub async fn serve(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> anyhow::Result<()> {
        let (s3_addr, admin_addr) = (self.s3_addr()?, self.admin_addr()?);
        let (tx, rx) = tokio::sync::watch::channel(false);
        let scheme = if self.tls.is_some() { "https" } else { "http" };
        let s3 = net::serve(
            self.s3,
            s3::router(self.state.clone()),
            self.tls,
            rx.clone(),
        );
        let admin = net::serve(
            self.admin,
            admin::router(self.state.clone()),
            None,
            rx.clone(),
        );
        let upkeep = tokio::spawn(maintenance::run(self.state.clone(), rx.clone()));
        let rules = tokio::spawn(lifecycle::run(self.state.clone(), rx.clone()));
        let events = tokio::spawn(delivery::run(self.state.clone(), rx.clone()));
        let check = tokio::spawn(scrub::run(self.state.clone(), rx));

        let state = self.state.clone();
        let broken = tokio::spawn(async move {
            // Metadata that could not be written stays unusable until it is
            // opened again. Whoever started this process starts it again.
            let broken = tokio::select! {
                () = shutdown => None,
                e = metadata_failure(&state) => Some(e),
            };
            match &broken {
                None => tracing::info!("shutdown requested; draining"),
                Some(e) => tracing::error!(error = %e, "the metadata cannot be written; stopping"),
            }
            state.ready.store(false, Ordering::SeqCst);
            let _ = tx.send(true);
            broken
        });

        self.state.ready.store(true, Ordering::SeqCst);
        tracing::info!(%s3_addr, scheme, %admin_addr, "noglobed ready");
        let (a, b) = tokio::join!(s3, admin);
        let _ = tokio::join!(upkeep, rules, events, check);
        let closed = self.state.meta.shutdown().await;
        for l in self.links {
            l.abort();
        }
        if let Ok(Some(e)) = broken.await {
            anyhow::bail!("the metadata cannot be written: {e}");
        }
        a.context("S3 listener")?;
        b.context("admin listener")?;
        closed.context("closing metadata group")?;
        tracing::info!("noglobed stopped");
        Ok(())
    }
}
