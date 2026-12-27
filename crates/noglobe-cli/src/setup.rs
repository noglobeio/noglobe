//! `noglobe setup`: everything a single server needs, in one step.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use noglobe_core::id::ClusterId;
use noglobe_disk::FormatOptions;
use noglobe_server::Config;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Configuration file to write. The master key is stored beside it.
    #[arg(
        long,
        env = "NOGLOBE_CONFIG",
        default_value = "/etc/noglobe/noglobe.toml"
    )]
    pub config: PathBuf,
    /// Directory on the disk to use, empty or not there yet. Repeat it for
    /// every physical disk; with two or more, objects have copies.
    #[arg(long = "disk", value_name = "DIR", required = true)]
    disks: Vec<PathBuf>,
    /// Address for the S3 API and the console.
    #[arg(long, default_value = "127.0.0.1:9000")]
    listen: SocketAddr,
    #[arg(long, default_value = "us-east-1")]
    region: String,
    /// Certificate chain (PEM); needed to listen on a network address.
    #[arg(long, value_name = "FILE", requires = "tls_key")]
    tls_cert: Option<PathBuf>,
    /// Private key of the certificate (PEM).
    #[arg(long, value_name = "FILE", requires = "tls_cert")]
    tls_key: Option<PathBuf>,
    /// Listen on a network address without TLS, because something else protects
    /// the connection: a TLS proxy in front, or a container port that is
    /// published on localhost only.
    #[arg(long, conflicts_with = "tls_cert")]
    without_tls: bool,
    /// Read the root password from the first line of stdin instead of
    /// generating one.
    #[arg(long)]
    pub password_stdin: bool,
    /// Read the root password from the first line of this file, for an
    /// orchestrator that mounts it as a secret (no shell needed).
    #[arg(long, value_name = "FILE", conflicts_with = "password_stdin")]
    pub password_file: Option<PathBuf>,
    /// Do nothing and succeed if the configuration already exists, so the step
    /// is safe to run on every start — an init container on an image with no
    /// shell to test for the file itself.
    #[arg(long)]
    pub skip_if_configured: bool,
}

/// `s` as a TOML string.
fn quoted(s: &str) -> anyhow::Result<String> {
    Ok(serde_json::to_string(s)?)
}

fn path(p: &Path) -> anyhow::Result<String> {
    let p = std::path::absolute(p)?;
    let s = p.to_str().context("paths must be UTF-8")?;
    quoted(s)
}

impl Args {
    fn text(&self) -> anyhow::Result<String> {
        let key = self.config.with_file_name("master.key");
        let mut t = format!(
            "# Written by `noglobe setup`. Every setting is explained at\n\
             # https://noglobe.io/docs/configuration.html\n\n\
             [s3]\nlisten = \"{}\"\nregion = {}\n",
            self.listen,
            quoted(&self.region)?
        );
        if let (Some(c), Some(k)) = (&self.tls_cert, &self.tls_key) {
            t += &format!(
                "tls_cert_file = {}\ntls_key_file = {}\n",
                path(c)?,
                path(k)?
            );
        }
        for d in &self.disks {
            t += &format!("\n[[disk]]\npath = {}\n", path(d)?);
        }
        t += &format!("\n[security]\nmaster_key_file = {}\n", path(&key)?);
        if self.without_tls {
            t += "\n[auth]\n# Something else has to protect the connection.\nconsole_without_tls = true\n";
        }
        Ok(t)
    }

    /// Writes the configuration and formats the disks. What exists already is
    /// never changed.
    pub fn prepare(&self) -> anyhow::Result<()> {
        if !self.listen.ip().is_loopback() && self.tls_cert.is_none() && !self.without_tls {
            bail!(
                "{} can be reached from the network: give --tls-cert and --tls-key, \
                 or --without-tls if something else protects the connection",
                self.listen
            );
        }
        for f in [&self.tls_cert, &self.tls_key].into_iter().flatten() {
            fs::File::open(f).with_context(|| format!("reading {}", f.display()))?;
        }
        let text = self.text()?;
        Config::parse(&text)?;
        for d in &self.disks {
            let free = match fs::read_dir(d) {
                Ok(mut l) => l.all(|e| e.is_ok_and(|e| e.file_name() == "lost+found")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Err(e) => return Err(e).with_context(|| format!("reading {}", d.display())),
            };
            if !free {
                bail!(
                    "{} is not empty; noglobe only takes empty directories",
                    d.display()
                );
            }
        }
        if let Some(dir) = self.config.parent().filter(|d| !d.as_os_str().is_empty()) {
            // The master key will be in it too.
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o640)
            .open(&self.config)
            .with_context(|| format!("creating {}", self.config.display()))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        println!("configuration  {}", self.config.display());
        if let Err(e) = self.format() {
            // It is ours, and without disks it would only be in the way.
            let _ = fs::remove_file(&self.config);
            return Err(e);
        }
        Ok(())
    }

    fn format(&self) -> anyhow::Result<()> {
        let cluster_id = ClusterId::generate();
        for d in &self.disks {
            match fs::create_dir(d) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(e).with_context(|| format!("creating {}", d.display()));
                }
                _ => {}
            }
            let o = FormatOptions {
                cluster_id,
                confirm_path: d.clone(),
            };
            noglobe_disk::format(d, &o).with_context(|| format!("formatting {}", d.display()))?;
            println!("disk           {}", d.display());
        }
        Ok(())
    }
}
