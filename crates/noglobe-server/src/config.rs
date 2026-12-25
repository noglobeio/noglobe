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
    pub security: SecurityConfig,
    #[serde(default)]
    pub auth: AuthConfig,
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
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    /// Cluster master key file (mode 0600, **not** on a data disk). Seals
    /// access-key and TOTP secrets. Required once IAM is bootstrapped.
    pub master_key_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Single process, local disks, embedded metadata. No consensus.
    #[default]
    Standalone,
    /// Multi-node with consensus metadata. Planned; rejected at startup.
    Distributed,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Config {
    pub listen: SocketAddr,
    pub region: String,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 9000)),
            region: "us-east-1".into(),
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
        if self.mode == Mode::Distributed {
            return invalid(
                "mode = \"distributed\" is planned but not implemented in this release",
            );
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
}
