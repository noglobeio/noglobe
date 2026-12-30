use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use noglobe_chunk::ChunkStore;
use noglobe_meta::MetaGroup;

use crate::config::Config;
use crate::metrics::Metrics;

/// Process-wide state shared by all request handlers.
#[derive(Debug)]
pub struct AppState {
    pub config: Config,
    /// One chunk store per configured disk, in configuration order.
    pub stores: Arc<Vec<ChunkStore>>,
    /// The other nodes; `None` in a standalone deployment.
    pub cluster: Option<Arc<crate::cluster::Cluster>>,
    /// Disks declared lost; refreshed by maintenance.
    pub lost_disks: std::sync::RwLock<Vec<noglobe_core::id::DiskId>>,
    /// Free space on the disks of this node.
    pub space: Arc<crate::space::Meter>,
    pub metrics: Metrics,
    /// None without TLS.
    pub certificate: Option<crate::net::CertificateEnd>,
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
    /// Limits concurrent large object writes, see [`UPLOAD_MEMORY`].
    pub uploads: Arc<tokio::sync::Semaphore>,
    /// Memory for small uploads, which are received completely, in units of
    /// [`UPLOAD_UNIT`] bytes.
    pub small_uploads: Arc<tokio::sync::Semaphore>,
    /// Nodes that hold a small upload in memory at the same time. The nodes
    /// receive each other's replicas, so each counts its uploads this often.
    pub upload_copies: u64,
    pub md5: crate::hashing::Md5Queue,
    /// Transfers of large objects to clients that are under way.
    pub long_reads: AtomicUsize,
    /// Starts the next maintenance pass at once.
    pub upkeep: tokio::sync::Notify,
    /// Processors this process may use.
    pub cpus: usize,
}

/// Objects received at the same time; further uploads wait for their turn.
const MAX_UPLOADS: usize = 256;
pub const UPLOAD_UNIT: u64 = 4096;

/// Memory for one large upload: two batches of 1 MiB and the write buffer. In a
/// cluster also what waits for other nodes, and what they send in return.
const UPLOAD_MEMORY: u64 = 4 * 1024 * 1024;
const UPLOAD_MEMORY_CLUSTER: u64 = 8 * 1024 * 1024;

/// Memory for uploads of each kind: a quarter of what this process may use.
/// Clients that have to wait keep their data in buffers of the kernel, which
/// are limited for the whole machine, so it must not be too little.
fn upload_memory() -> u64 {
    const MIB: u64 = 1024 * 1024;
    (memory_limit().unwrap_or(1024 * MIB) / 4).clamp(64 * MIB, 4096 * MIB)
}

/// Limit of the control group (container, systemd unit) or of the machine.
fn memory_limit() -> Option<u64> {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let group = [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .iter()
    .find_map(|p| read(p)?.trim().parse::<u64>().ok());
    let machine = read("/proc/meminfo").and_then(|m| {
        let kib = m.strip_prefix("MemTotal:")?.split_whitespace().next()?;
        Some(kib.parse::<u64>().ok()? * 1024)
    });
    match (group, machine) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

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
        stores: impl Into<Arc<Vec<ChunkStore>>>,
        meta: MetaGroup,
        identity: crate::identity::Identity,
    ) -> Self {
        let stores = stores.into();
        let space = crate::space::Meter::new(stores.len(), config.storage.keep_free_gib);
        Self::with_cluster(config, stores, meta, identity, None, Arc::new(space))
    }

    #[must_use]
    pub fn with_cluster(
        config: Config,
        stores: impl Into<Arc<Vec<ChunkStore>>>,
        meta: MetaGroup,
        identity: crate::identity::Identity,
        cluster: Option<Arc<crate::cluster::Cluster>>,
        space: Arc<crate::space::Meter>,
    ) -> Self {
        let stores = stores.into();
        let metrics = Metrics::new(&stores);
        let each = match cluster {
            Some(_) => UPLOAD_MEMORY_CLUSTER,
            None => UPLOAD_MEMORY,
        };
        let large_uploads = usize::try_from(upload_memory() / each)
            .unwrap_or(MAX_UPLOADS)
            .clamp(8, MAX_UPLOADS);
        Self {
            auth: crate::auth::AuthRuntime::new(config.auth.max_concurrent_password_checks),
            oidc: crate::oidc::Oidc::default(),
            node_id: crate::objects::node_id(&stores, meta.id()),
            uploads: Arc::new(tokio::sync::Semaphore::new(large_uploads)),
            upload_copies: if cluster.is_some() { 3 } else { 1 },
            md5: crate::hashing::Md5Queue::default(),
            long_reads: AtomicUsize::new(0),
            upkeep: tokio::sync::Notify::new(),
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
            small_uploads: Arc::new(tokio::sync::Semaphore::new(
                usize::try_from(upload_memory() / UPLOAD_UNIT).unwrap_or(1),
            )),
            config,
            stores,
            cluster,
            lost_disks: std::sync::RwLock::default(),
            space,
            metrics,
            certificate: None,
            ready: AtomicBool::new(false),
            meta,
            identity,
            clock: Clock::default(),
        }
    }

    /// May passwords and session cookies travel over the S3 listener?
    #[must_use]
    pub fn console_allowed(&self) -> bool {
        let s3 = &self.config.s3;
        s3.listen.ip().is_loopback()
            || s3.tls_cert_file.is_some()
            || self.config.auth.console_without_tls
    }

    /// Must a chunk that is being written to `disk`, one of this node, stop?
    #[must_use]
    pub fn disk_is_full(&self, disk: noglobe_core::id::DiskId) -> bool {
        let mut stores = self.stores.iter();
        let i = stores.position(|s| s.disk().superblock().disk_id == disk);
        i.is_some_and(|i| self.space.read(&self.stores, i).full)
    }

    /// Placement record for a replica on `disk`.
    #[must_use]
    pub fn target(
        &self,
        disk: noglobe_core::id::DiskId,
    ) -> noglobe_core::topology::PlacementTarget {
        let member = self.cluster.as_ref().and_then(|c| c.owner(disk));
        noglobe_core::topology::PlacementTarget {
            node_id: member.map_or(self.node_id, |p| {
                crate::objects::node_id(&self.stores, p.id)
            }),
            disk_id: disk,
        }
    }
}
