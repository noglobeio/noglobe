//! `noglobed --try`: a server to look around in. Everything it stores is in a
//! directory that it makes itself and removes when it stops.

use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use noglobe_core::id::ClusterId;
use noglobe_disk::FormatOptions;
use noglobe_iam::token;

use crate::Server;
use crate::config::Config;
use crate::identity::{self, RootPassword};

/// The directory of a trial. Dropping it removes the directory.
#[derive(Debug)]
pub struct Directory(PathBuf);

impl Directory {
    /// Always a new directory, never one that exists already.
    fn create(parent: &Path) -> io::Result<Self> {
        let name = format!("noglobe-try-{}", uuid::Uuid::new_v4().simple());
        let dir = std::path::absolute(parent)?.join(name);
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0)
            && e.kind() != ErrorKind::NotFound
        {
            eprintln!("noglobed: could not remove {}: {e}", self.0.display());
        }
    }
}

#[derive(Debug)]
pub struct Trial {
    pub server: Server,
    pub password: String,
    /// Has to outlive the server.
    pub directory: Directory,
}

/// Make the directory in `parent`, a root user with a random password, and
/// bind the listeners.
pub async fn start(parent: &Path, listen: SocketAddr) -> anyhow::Result<Trial> {
    let directory = Directory::create(parent)
        .with_context(|| format!("creating a directory in {}", parent.display()))?;
    let disk = directory.path().join("disk");
    std::fs::create_dir(&disk)?;
    let o = FormatOptions {
        cluster_id: ClusterId::generate(),
        confirm_path: disk.clone(),
    };
    noglobe_disk::format(&disk, &o).context("preparing the directory")?;

    let path = disk.to_str().context("the path must be UTF-8")?;
    let path = serde_json::to_string(path)?;
    let mut config = Config::parse(&format!("[[disk]]\npath = {path}\n"))?;
    config.s3.listen = listen;
    // The health check of a container asks there; elsewhere a real server may
    // have the port, and then any other will do.
    if std::net::TcpListener::bind(config.admin.listen).is_err() {
        config.admin.listen = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    }
    config.security.master_key_file = Some(directory.path().join("master.key"));
    config.auth.console_without_tls = true;
    config.auth.trial = true;

    let password = token::new_token();
    let given = RootPassword::Given(password.clone());
    identity::bootstrap(&config, identity::DEFAULT_ROOT, given).await?;
    // The database of the bootstrap is closed by tasks that end on their own.
    for _ in 0..100 {
        match Server::bind(config.clone()).await {
            Err(e) if format!("{e:#}").contains("already open") => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            server => {
                return Ok(Trial {
                    server: server?,
                    password,
                    directory,
                });
            }
        }
    }
    bail!("the metadata database stayed in use")
}
