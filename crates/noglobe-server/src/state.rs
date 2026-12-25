use std::sync::atomic::AtomicBool;

use noglobe_chunk::ChunkStore;
use noglobe_meta::MetaGroup;

use crate::config::Config;
use crate::metrics::Metrics;

/// Process-wide state shared by all request handlers.
#[derive(Debug)]
pub struct AppState {
    pub config: Config,
    /// One chunk store per configured disk, in configuration order.
    pub stores: Vec<ChunkStore>,
    pub metrics: Metrics,
    /// True while the server accepts traffic; cleared when draining.
    pub ready: AtomicBool,
    /// Standalone metadata group (ADR-014 P1).
    pub meta: MetaGroup,
    pub identity: crate::identity::Identity,
    pub clock: Clock,
    pub auth: crate::auth::AuthRuntime,
    pub oidc: crate::oidc::Oidc,
    /// Identity of this node in chunk placements.
    pub node_id: noglobe_core::id::NodeId,
    /// Limits concurrent object writes (each needs a few MiB of memory).
    pub uploads: std::sync::Arc<tokio::sync::Semaphore>,
}

/// Concurrent object writes before clients are asked to slow down.
const MAX_UPLOADS: usize = 256;

/// Wall clock with an adjustable offset (tests advance time through it).
#[derive(Debug, Default)]
pub struct Clock {
    offset_nanos: std::sync::atomic::AtomicI64,
}

impl Clock {
    #[must_use]
    pub fn now(&self) -> noglobe_core::time::Timestamp {
        let t = noglobe_core::time::Timestamp::now();
        noglobe_core::time::Timestamp(
            t.0 + self.offset_nanos.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    /// Move the clock forward (tests only).
    pub fn advance_secs(&self, secs: i64) {
        self.offset_nanos
            .fetch_add(secs * 1_000_000_000, std::sync::atomic::Ordering::SeqCst);
    }
}

impl AppState {
    #[must_use]
    pub fn new(
        config: Config,
        stores: Vec<ChunkStore>,
        meta: MetaGroup,
        identity: crate::identity::Identity,
    ) -> Self {
        let metrics = Metrics::new(&stores);
        Self {
            auth: crate::auth::AuthRuntime::new(config.auth.max_concurrent_password_checks),
            oidc: crate::oidc::Oidc::default(),
            node_id: crate::objects::node_id(&stores),
            uploads: std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_UPLOADS)),
            config,
            stores,
            metrics,
            ready: AtomicBool::new(false),
            meta,
            identity,
            clock: Clock::default(),
        }
    }
}
