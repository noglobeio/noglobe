//! Server configuration (TOML). Unknown keys are rejected so typos never
//! silently fall back to defaults.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub s3: S3Config,
    #[serde(default)]
    pub admin: AdminConfig,
    #[serde(default, rename = "disk")]
    pub disks: Vec<DiskConfig>,
    #[serde(default)]
    pub log: LogConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    /// Required with `mode = "distributed"`, refused otherwise.
    pub cluster: Option<ClusterConfig>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StorageConfig {
    /// Hours before the data of deleted and overwritten objects is removed
    /// from the disks, 1 to 24. Downloads that were already running when the
    /// object was deleted can finish in this time. The same on every node.
    pub keep_deleted_hours: u8,
    /// Store objects over 1 MiB as shards instead of three copies when four or
    /// more nodes can be reached.
    pub erasure_coding: bool,
    /// Encrypt all new objects, whatever the client or the bucket says. The
    /// same on every node.
    pub encrypt: bool,
    /// Read everything on this node's disks again after this many days and
    /// replace what is damaged; 0 switches the check off.
    pub scrub_days: u16,
    /// How fast each disk is read for that.
    pub scrub_mib_per_second: u32,
    /// Space that stays free on each disk. Without a value 2 % of it, 1 to
    /// 5 GiB; see [`crate::space`].
    pub keep_free_gib: Option<u32>,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            keep_deleted_hours: 24,
            erasure_coding: true,
            encrypt: false,
            scrub_days: 30,
            scrub_mib_per_second: 32,
            keep_free_gib: None,
        }
    }
}

/// Membership of this node in a cluster (ADR-016).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterConfig {
    /// This node's number. A lost node's number may be used
    /// again only after that node was removed from the cluster.
    pub node: u64,
    /// Address the other nodes connect to (mutual TLS).
    pub listen: SocketAddr,
    /// Files made by `noglobe cluster certs`.
    pub ca_file: PathBuf,
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
    /// Every node of the cluster, including this one.
    #[serde(rename = "peer")]
    pub peers: Vec<PeerConfig>,
    /// Raft timing, in milliseconds. The defaults suit a local network. Raise
    /// them where the network is slow or the machines are busy or shared (a
    /// cloud VM whose virtual CPUs are paused for tens of milliseconds): that
    /// trades slower failover for fewer needless leader changes. The election
    /// window must be longer than the heartbeat. The same on every node.
    #[serde(default = "default_heartbeat_ms")]
    pub heartbeat_ms: u64,
    #[serde(default = "default_election_min_ms")]
    pub election_timeout_min_ms: u64,
    #[serde(default = "default_election_max_ms")]
    pub election_timeout_max_ms: u64,
}

fn default_heartbeat_ms() -> u64 {
    100
}
fn default_election_min_ms() -> u64 {
    200
}
fn default_election_max_ms() -> u64 {
    400
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerConfig {
    pub id: u64,
    /// `host:port`; host names are looked up again for every connection.
    pub address: String,
}

/// Console authentication settings (console-and-iam.md §4).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthConfig {
    /// Session idle timeout.
    pub idle_timeout_secs: u64,
    /// Absolute session lifetime.
    pub session_lifetime_secs: u64,
    /// Failed logins within the window that lock an account.
    pub lockout_threshold: u32,
    pub lockout_window_secs: u64,
    pub lockout_duration_secs: u64,
    /// Failed attempts from one IP before it is throttled.
    pub ip_threshold: u32,
    /// Concurrent Argon2 verifications (each uses 64 MiB).
    pub max_concurrent_password_checks: usize,
    /// Address people open the console at, e.g. `https://storage.example.com`.
    /// Needed for single sign-on behind a reverse proxy; without it, single
    /// sign-on works only when the console is opened on a loopback address.
    pub public_url: Option<String>,
    /// Allow the console on a network address without TLS here. Only for
    /// when something else protects the connection: a TLS proxy in front, or
    /// a container port that is published on localhost only.
    pub console_without_tls: bool,
    /// Set by `noglobed --try` ([`crate::trial`]) and by nothing else: a
    /// configuration file that names it is refused. Administrators may then
    /// work without a second factor, because the server is gone when it stops.
    #[serde(skip)]
    pub trial: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            idle_timeout_secs: 30 * 60,
            session_lifetime_secs: 12 * 3600,
            lockout_threshold: 10,
            lockout_window_secs: 15 * 60,
            lockout_duration_secs: 15 * 60,
            ip_threshold: 20,
            max_concurrent_password_checks: 4,
            public_url: None,
            console_without_tls: false,
            trial: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    /// Cluster master key file (mode 0600, **not** on a data disk). Seals
    /// access-key and TOTP secrets. Required once IAM is bootstrapped.
    pub master_key_file: Option<PathBuf>,
    /// Service that has encrypted the keys in that file.
    pub kms: Option<KmsConfig>,
}

/// The transit engine of HashiCorp Vault or OpenBao.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KmsConfig {
    /// `https://host:port`
    pub url: String,
    /// Name of the key in the engine.
    pub key: String,
    /// Where the engine is mounted.
    #[serde(default = "transit")]
    pub mount: String,
    /// Token that may encrypt and decrypt with the key (mode 0600).
    pub token_file: PathBuf,
    /// Certificates to trust besides the usual ones.
    pub ca_file: Option<PathBuf>,
}

fn transit() -> String {
    "transit".into()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Single process, local disks, embedded metadata. No consensus.
    #[default]
    Standalone,
    /// Several nodes with replicated metadata and data ([`ClusterConfig`]).
    Distributed,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Config {
    pub listen: SocketAddr,
    pub region: String,
    /// PEM certificate chain and private key; with both, the listener speaks
    /// HTTPS only. Replaced files are picked up without a restart.
    #[serde(default)]
    pub tls_cert_file: Option<PathBuf>,
    #[serde(default)]
    pub tls_key_file: Option<PathBuf>,
    /// The address applications and visitors use, for links to objects;
    /// without it, that of the console.
    #[serde(default)]
    pub public_url: Option<String>,
    /// May objects be made public and shared with links at all?
    #[serde(default = "yes")]
    pub sharing: bool,
    /// Names under which buckets have hosts of their own: with
    /// `["s3.example.com"]`, `https://photos.s3.example.com/a.jpg` is `a.jpg` in
    /// the bucket `photos`. Needs DNS and a certificate for `*.s3.example.com`.
    /// Addresses with the bucket in the path work as well.
    #[serde(default)]
    pub domains: Vec<String>,
    /// CIDR ranges of reverse proxies in front of noglobe that are allowed to
    /// set `X-Forwarded-For` / `X-Real-IP`. Empty (the default) ignores those
    /// headers and uses the socket address, which a client cannot forge. Set it
    /// only to the proxy's own address, e.g. `["10.0.0.1/32"]`; otherwise a
    /// client could spoof its address and evade the login throttle.
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 9000)),
            region: "us-east-1".into(),
            tls_cert_file: None,
            tls_key_file: None,
            public_url: None,
            sharing: true,
            domains: Vec::new(),
            trusted_proxies: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminConfig {
    pub listen: SocketAddr,
}

impl Default for AdminConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 9001)),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskConfig {
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogConfig {
    #[serde(default)]
    pub format: LogFormat,
    /// Write one line for every S3 request, with the target `access`.
    #[serde(default)]
    pub access: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {0}: {1}")]
    Read(PathBuf, std::io::Error),
    #[error("parsing {0}: {1}")]
    Parse(PathBuf, toml::de::Error),
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

impl ConfigError {
    /// There is no such file, so probably nobody has set this server up yet.
    #[must_use]
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Read(_, e) if e.kind() == std::io::ErrorKind::NotFound)
    }
}

impl ClusterConfig {
    fn validate(&self) -> Result<(), String> {
        let mut ids = HashSet::new();
        let mut addresses = HashSet::new();
        for p in &self.peers {
            if p.id == 0 || !ids.insert(p.id) {
                return Err("cluster.peer ids must be unique and greater than zero".into());
            }
            let port = p.address.rsplit_once(':').map(|(_, n)| n.parse::<u16>());
            if !matches!(port, Some(Ok(n)) if n > 0) {
                return Err(format!("cluster.peer address {:?} needs a port", p.address));
            }
            if !addresses.insert(&p.address) {
                return Err(format!(
                    "cluster.peer address {:?} is used twice",
                    p.address
                ));
            }
        }
        if !ids.contains(&self.node) {
            return Err("cluster.node must be one of the cluster.peer entries".into());
        }
        if self.peers.len() > 7 {
            return Err("at most 7 nodes are supported".into());
        }
        if self.heartbeat_ms < 10 {
            return Err("cluster.heartbeat_ms must be at least 10".into());
        }
        if self.election_timeout_min_ms <= self.heartbeat_ms {
            return Err(
                "cluster.election_timeout_min_ms must be greater than cluster.heartbeat_ms".into(),
            );
        }
        if self.election_timeout_max_ms <= self.election_timeout_min_ms {
            return Err(
                "cluster.election_timeout_max_ms must be greater than cluster.election_timeout_min_ms"
                    .into(),
            );
        }
        Ok(())
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text =
            std::fs::read_to_string(path).map_err(|e| ConfigError::Read(path.to_path_buf(), e))?;
        Self::parse(&text).map_err(|e| match e {
            ConfigError::Parse(_, err) => ConfigError::Parse(path.to_path_buf(), err),
            other => other,
        })
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(text).map_err(|e| ConfigError::Parse(PathBuf::new(), e))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |m: &str| Err(ConfigError::Invalid(m.into()));
        match (&self.cluster, self.mode) {
            (None, Mode::Standalone) => {}
            (Some(_), Mode::Standalone) => {
                return invalid("[cluster] needs mode = \"distributed\"");
            }
            (None, Mode::Distributed) => {
                return invalid("mode = \"distributed\" needs a [cluster] section");
            }
            (Some(c), Mode::Distributed) => c.validate().map_err(ConfigError::Invalid)?,
        }
        if !(1..=24).contains(&self.storage.keep_deleted_hours) {
            return invalid("storage.keep_deleted_hours must be between 1 and 24");
        }
        if self.s3.tls_cert_file.is_some() != self.s3.tls_key_file.is_some() {
            return invalid("s3.tls_cert_file and s3.tls_key_file belong together");
        }
        for p in &self.s3.trusted_proxies {
            if p.parse::<ipnet::IpNet>().is_err() {
                return invalid(&format!(
                    "s3.trusted_proxies entry {p:?} is not a CIDR range like 10.0.0.0/24"
                ));
            }
        }
        if self.disks.is_empty() {
            return invalid("at least one [[disk]] is required");
        }
        let mut seen = HashSet::new();
        for d in &self.disks {
            if !d.path.is_absolute() {
                return invalid("disk paths must be absolute");
            }
            if !seen.insert(&d.path) {
                return invalid("duplicate disk path");
            }
        }
        if self.s3.listen == self.admin.listen && self.s3.listen.port() != 0 {
            return invalid("s3.listen and admin.listen must differ");
        }
        if let Some(k) = &self.security.kms {
            let url = k.url.parse::<reqwest::Url>().ok();
            let local = |u: &reqwest::Url| {
                let host = u.host_str().unwrap_or_default();
                let ip = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
                host == "localhost" || ip.is_ok_and(|i| i.is_loopback())
            };
            let safe = |u: &reqwest::Url| match u.scheme() {
                "https" => u.host_str().is_some(),
                "http" => local(u),
                _ => false,
            };
            if !url.as_ref().is_some_and(safe) {
                return invalid("security.kms.url must begin with https://");
            }
            if k.key.is_empty() || k.mount.is_empty() {
                return invalid("security.kms.key and mount must not be empty");
            }
        }
        if let Some(k) = &self.security.master_key_file {
            if !k.is_absolute() {
                return invalid("security.master_key_file must be an absolute path");
            }
            if self.disks.iter().any(|d| k.starts_with(&d.path)) {
                return invalid("security.master_key_file must not be on a data disk");
            }
        }
        let a = &self.auth;
        if a.idle_timeout_secs == 0
            || a.session_lifetime_secs == 0
            || a.lockout_threshold == 0
            || a.ip_threshold == 0
            || a.max_concurrent_password_checks == 0
        {
            return invalid("auth settings must be greater than zero");
        }
        if let Some(u) = &a.public_url
            && let Err(e) = crate::oidc::check_origin(u)
        {
            return invalid(&format!("auth.public_url: {e}"));
        }
        if let Some(u) = &self.s3.public_url {
            let url = reqwest::Url::parse(u).ok();
            let origin = |u: &reqwest::Url| {
                matches!(u.scheme(), "http" | "https") && u.path() == "/" && u.query().is_none()
            };
            if !url.as_ref().is_some_and(origin) {
                return invalid("s3.public_url must look like https://s3.example.com");
            }
        }
        for d in &self.s3.domains {
            let label = |l: &str| {
                let ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
                !l.is_empty() && l.len() <= 63 && l.bytes().all(ok)
            };
            if !d.split('.').all(label) || d.parse::<std::net::Ipv4Addr>().is_ok() {
                return invalid(&format!(
                    "s3.domains entry {d:?} must be a host name in lower case, like s3.example.com"
                ));
            }
            // Its first label would be taken for a bucket, and the console be gone.
            for (name, u) in [
                ("auth.public_url", &a.public_url),
                ("s3.public_url", &self.s3.public_url),
            ] {
                let url = u.as_ref().and_then(|u| reqwest::Url::parse(u).ok());
                let host = url.as_ref().and_then(|u| u.host_str()).unwrap_or_default();
                let named = self.s3.domains.iter().any(|d| d == host);
                if !named && crate::s3::hosts::below(host, d).is_some() {
                    return invalid(&format!(
                        "{name} is below {d:?} of s3.domains, where the names are buckets"
                    ));
                }
            }
        }
        if self.s3.region.is_empty() {
            return invalid("s3.region must not be empty");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal() {
        let c = Config::parse("[[disk]]\npath = \"/data/d1\"\n").unwrap();
        assert_eq!(c.mode, Mode::Standalone);
        assert_eq!(c.s3.listen.port(), 9000);
        assert_eq!(c.disks.len(), 1);
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::parse("[[disk]]\npath = \"/d\"\nauto_format = true\n").is_err());
    }

    #[test]
    fn rejects_no_disks_relative_duplicate_and_distributed() {
        assert!(Config::parse("").is_err());
        assert!(Config::parse("[[disk]]\npath = \"rel\"\n").is_err());
        assert!(Config::parse("[[disk]]\npath = \"/d\"\n[[disk]]\npath = \"/d\"\n").is_err());
        assert!(Config::parse("mode = \"distributed\"\n[[disk]]\npath = \"/d\"\n").is_err());
    }

    #[test]
    fn cluster_timing_defaults_and_validation() {
        let cfg = |extra: &str| {
            format!(
                "mode = \"distributed\"\n[[disk]]\npath = \"/d\"\n\
                 [cluster]\nnode = 1\nlisten = \"127.0.0.1:9100\"\n\
                 ca_file = \"/ca\"\ncert_file = \"/c\"\nkey_file = \"/k\"\n{extra}\
                 [[cluster.peer]]\nid = 1\naddress = \"a:9100\"\n"
            )
        };
        let cl = Config::parse(&cfg("")).unwrap().cluster.unwrap();
        assert_eq!(
            (
                cl.heartbeat_ms,
                cl.election_timeout_min_ms,
                cl.election_timeout_max_ms
            ),
            (100, 200, 400)
        );
        let tuned = cfg(
            "heartbeat_ms = 300\nelection_timeout_min_ms = 1000\nelection_timeout_max_ms = 2000\n",
        );
        assert_eq!(
            Config::parse(&tuned)
                .unwrap()
                .cluster
                .unwrap()
                .election_timeout_max_ms,
            2000
        );
        // The election window must be longer than the heartbeat, and max > min.
        assert!(
            Config::parse(&cfg("heartbeat_ms = 500\nelection_timeout_min_ms = 400\n")).is_err()
        );
        assert!(
            Config::parse(&cfg(
                "election_timeout_min_ms = 400\nelection_timeout_max_ms = 400\n"
            ))
            .is_err()
        );
    }
}
