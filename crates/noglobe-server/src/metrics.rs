//! Prometheus / OpenMetrics exposition.

use noglobe_chunk::ChunkStore;
use noglobe_disk::SuperblockHealth;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

use crate::space::Space;

type Labels = Vec<(String, String)>;
type Timer = Family<Labels, Histogram, fn() -> Histogram>;

/// 0.5 ms to 16 s.
fn timer() -> Histogram {
    Histogram::new(prometheus_client::metrics::histogram::exponential_buckets(
        0.0005, 2.0, 16,
    ))
}

/// How a sign-in to the console ended.
#[derive(Debug, Clone, Copy)]
pub enum SignIn {
    /// All steps are done; a right password alone does not count if a second
    /// factor is still to come.
    Success,
    Failure,
    /// The password was right, but the account is locked.
    Locked,
}

/// What a refused request was about.
#[derive(Debug, Clone, Copy)]
pub enum Service {
    /// Buckets and objects, through the S3 API or the console.
    S3,
    /// Users, policies and the administration of the server.
    Iam,
}

/// State of the cluster, read when the metrics are asked for.
#[derive(Debug, Clone, Default)]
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
    /// Of the disks of this node, in their order.
    pub space: Vec<Space>,
    /// Of the certificate for S3 and the console; None without TLS.
    pub certificate_end: Option<i64>,
}

#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    pub s3_requests: Family<Labels, Counter>,
    /// Until the response headers are ready; large bodies follow after that.
    pub s3_duration: Timer,
    sign_ins: Family<Labels, Counter>,
    pub accounts_locked: Counter,
    denied: Family<Labels, Counter>,
    pub s3_received: Counter,
    pub s3_sent: Counter,
    cluster: [Gauge; 8],
    /// Has no value until there is a certificate, and is then not shown.
    certificate_end: Family<Labels, Gauge>,
    /// Free bytes, size, and whether it takes new data, of each disk.
    space: Vec<[Gauge; 3]>,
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

        let space = [
            (
                "disk_free_bytes",
                "Bytes that can still be written to a disk",
            ),
            ("disk_size_bytes", "Size of the file system of a disk"),
            (
                "disk_accepts_data",
                "1 if there is enough space on a disk for new data",
            ),
        ]
        .map(|(name, help)| {
            let f = Family::<Labels, Gauge>::default();
            registry.register(name, help, f.clone());
            f
        });
        let space = stores
            .iter()
            .map(|s| {
                let id = s.disk().superblock().disk_id.to_string();
                let labels = vec![("disk_id".to_string(), id)];
                space.each_ref().map(|f| f.get_or_create(&labels).clone())
            })
            .collect();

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

        // Nothing a client chooses may become a label, such as a name or an
        // address: everybody could then fill the memory. All values exist from
        // the beginning, so that an alert sees the first increase too.
        let [sign_ins, denied] = [
            (
                "sign_ins",
                "Sign-ins to the console by result",
                "result",
                &["success", "failure", "locked"][..],
            ),
            (
                "requests_denied",
                "Requests refused because a permission was missing",
                "service",
                &["s3", "iam"][..],
            ),
        ]
        .map(|(name, help, label, values)| {
            let f = Family::<Labels, Counter>::default();
            for v in values {
                let _ = f.get_or_create(&vec![(label.into(), (*v).into())]);
            }
            registry.register(name, help, f.clone());
            f
        });
        let accounts_locked = Counter::default();
        registry.register(
            "accounts_locked",
            "Accounts locked after too many failed sign-ins",
            accounts_locked.clone(),
        );

        let [s3_received, s3_sent] = [
            (
                "s3_received_bytes",
                "Bytes received in the bodies of S3 requests",
            ),
            ("s3_sent_bytes", "Bytes sent in the bodies of S3 responses"),
        ]
        .map(|(name, help)| {
            let c = Counter::default();
            registry.register(name, help, c.clone());
            c
        });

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

        let certificate_end = Family::<Labels, Gauge>::default();
        registry.register(
            "tls_certificate_not_after_seconds",
            "When the TLS certificate ends, in seconds since 1970",
            certificate_end.clone(),
        );

        Self {
            registry,
            s3_requests,
            s3_duration,
            sign_ins,
            accounts_locked,
            denied,
            s3_received,
            s3_sent,
            cluster,
            certificate_end,
            space,
        }
    }

    pub fn sign_in(&self, result: SignIn) {
        let result = match result {
            SignIn::Success => "success",
            SignIn::Failure => "failure",
            SignIn::Locked => "locked",
        };
        self.sign_ins
            .get_or_create(&vec![("result".into(), result.into())])
            .inc();
    }

    pub fn denied(&self, service: Service) {
        let service = match service {
            Service::S3 => "s3",
            Service::Iam => "iam",
        };
        self.denied
            .get_or_create(&vec![("service".into(), service.into())])
            .inc();
    }

    pub fn render(&self, c: &ClusterGauges) -> Result<String, std::fmt::Error> {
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
        for ([free, size, accepts], s) in self.space.iter().zip(&c.space) {
            free.set(i64::try_from(s.free).unwrap_or(i64::MAX));
            size.set(i64::try_from(s.size).unwrap_or(i64::MAX));
            accepts.set(i64::from(!s.tight));
        }
        if let Some(end) = c.certificate_end {
            self.certificate_end.get_or_create(&Vec::new()).set(end);
        }
        let mut out = String::new();
        encode(&mut out, &self.registry)?;
        Ok(out)
    }
}
