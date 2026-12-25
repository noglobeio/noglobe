//! Noglobe server library. The `noglobed` binary is a thin wrapper around
//! [`Server`]; tests drive the same code paths.
//!
//! Scope so far: configuration, disk opening (never formatting), the
//! standalone metadata group and IAM, the S3 API with its object data path,
//! background garbage collection, the web console with its API, and the admin
//! listener (health, readiness, info, Prometheus metrics).

pub mod admin;
pub mod auth;
pub mod buckets_api;
pub mod config;
pub mod console;
pub mod iam_api;
pub mod identity;
pub mod keyfile;
pub mod maintenance;
pub mod metrics;
pub mod objects;
pub mod oidc;
mod preview;
pub mod s3;
pub mod security_api;
pub mod sso;
pub mod startup;
pub mod state;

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
        let first = stores.first().context("no disks")?.disk();
        let meta = identity::open_group(first).await?;
        let ident = match identity::load(&config, &meta).await {
            Ok(i) => i,
            Err(e) => {
                let _ = meta.shutdown().await;
                return Err(e);
            }
        };
        let state = Arc::new(AppState::new(config, stores, meta, ident));
        if !state.config.s3.listen.ip().is_loopback() {
            tracing::warn!(
                "the S3 API is served without TLS on a network address; object data is not encrypted in transit"
            );
        }
        maintenance::recover(&state).await?;
        Ok(Self { state, s3, admin })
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
        let wait = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
            let _ = rx.wait_for(|stop| *stop).await;
        };
        let s3 = axum::serve(
            self.s3,
            s3::router(self.state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(wait(rx.clone()));
        let admin = axum::serve(self.admin, admin::router(self.state.clone()))
            .with_graceful_shutdown(wait(rx.clone()));
        let upkeep = tokio::spawn(maintenance::run(self.state.clone(), rx));

        let state = self.state.clone();
        tokio::spawn(async move {
            shutdown.await;
            tracing::info!("shutdown requested; draining");
            state.ready.store(false, Ordering::SeqCst);
            let _ = tx.send(true);
        });

        self.state.ready.store(true, Ordering::SeqCst);
        tracing::info!(%s3_addr, %admin_addr, "noglobed ready");
        let (a, b) = tokio::join!(s3.into_future(), admin.into_future());
        let _ = upkeep.await;
        let closed = self.state.meta.shutdown().await;
        a.context("S3 listener")?;
        b.context("admin listener")?;
        closed.context("closing metadata group")?;
        tracing::info!("noglobed stopped");
        Ok(())
    }
}
