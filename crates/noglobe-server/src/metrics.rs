//! Prometheus / OpenMetrics exposition.

use noglobe_chunk::ChunkStore;
use noglobe_disk::SuperblockHealth;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

type Labels = Vec<(String, String)>;
type Timer = Family<Labels, Histogram, fn() -> Histogram>;

/// 0.5 ms to 16 s.
fn timer() -> Histogram {
    Histogram::new(prometheus_client::metrics::histogram::exponential_buckets(
        0.0005, 2.0, 16,
    ))
}

/// State of the cluster, read when the metrics are asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClusterGauges {
    pub voters: usize,
    pub online: usize,
    pub has_leader: bool,
    /// Chunks with fewer replicas than wanted, counted up to a limit.
    pub repair_queue: usize,
    /// Notifications and copies that are not sent yet, of all buckets.
    pub events_waiting: usize,
    pub events_lost: usize,
    /// Found by the last check of each disk.
    pub scrub_lost: usize,
    /// Disks whose check gave up.
    pub scrub_stopped: usize,
}

#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    pub s3_requests: Family<Labels, Counter>,
    /// Until the response headers are ready; large bodies follow after that.
    pub s3_duration: Timer,
    cluster: [Gauge; 8],
}

impl Metrics {
    #[must_use]
    pub fn new(stores: &[ChunkStore]) -> Self {
        let mut registry = Registry::with_prefix("noglobe");

        let build_info = Family::<Labels, Gauge>::default();
        build_info
            .get_or_create(&vec![("version".into(), noglobe_core::VERSION.into())])
            .set(1);
        registry.register("build_info", "Noglobe build information", build_info);

        let disk_info = Family::<Labels, Gauge>::default();
        for d in stores.iter().map(ChunkStore::disk) {
            let health = match d.health() {
                SuperblockHealth::Healthy => "healthy",
                SuperblockHealth::Degraded { .. } => "degraded",
            };
            disk_info
                .get_or_create(&vec![
                    ("disk_id".into(), d.superblock().disk_id.to_string()),
                    ("superblock".into(), health.into()),
                ])
                .set(1);
        }
        registry.register(
            "disk_info",
            "Opened disks and superblock redundancy",
            disk_info,
        );

        let s3_requests = Family::<Labels, Counter>::default();
        registry.register(
            "s3_requests",
            "S3 requests by HTTP status",
            s3_requests.clone(),
        );

        let s3_duration = Timer::new_with_constructor(timer);
        registry.register(
            "s3_request_duration_seconds",
            "Time until an S3 response starts, by method",
            s3_duration.clone(),
        );

        let cluster = [
            ("cluster_voters", "Members of the metadata group"),
            ("cluster_nodes_online", "Members that can be reached"),
            ("cluster_has_leader", "1 if this node knows a leader"),
            (
                "repair_queue_chunks",
                "Chunks with fewer replicas than wanted",
            ),
            (
                "events_waiting",
                "Notifications and replication events that are not sent yet",
            ),
            (
                "events_lost",
                "Events that did not fit into the queues that are waiting now",
            ),
            (
                "scrub_lost_chunks",
                "Damaged chunks without a good copy, in the last check of all disks",
            ),
            (
                "scrub_stopped_disks",
                "Disks whose check ended early because too much was wrong",
            ),
        ]
        .map(|(name, help)| {
            let g = Gauge::default();
            registry.register(name, help, g.clone());
            g
        });

        Self {
            registry,
            s3_requests,
            s3_duration,
            cluster,
        }
    }

    pub fn render(&self, c: ClusterGauges) -> Result<String, std::fmt::Error> {
        let values = [
            c.voters,
            c.online,
            usize::from(c.has_leader),
            c.repair_queue,
            c.events_waiting,
            c.events_lost,
            c.scrub_lost,
            c.scrub_stopped,
        ];
        for (gauge, v) in self.cluster.iter().zip(values) {
            gauge.set(i64::try_from(v).unwrap_or(i64::MAX));
        }
        let mut out = String::new();
        encode(&mut out, &self.registry)?;
        Ok(out)
    }
}
