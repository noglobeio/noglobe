//! Prometheus / OpenMetrics exposition.

use noglobe_chunk::ChunkStore;
use noglobe_disk::SuperblockHealth;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

type Labels = Vec<(String, String)>;

#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    pub s3_requests: Family<Labels, Counter>,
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

        Self {
            registry,
            s3_requests,
        }
    }

    pub fn render(&self) -> Result<String, std::fmt::Error> {
        let mut out = String::new();
        encode(&mut out, &self.registry)?;
        Ok(out)
    }
}
