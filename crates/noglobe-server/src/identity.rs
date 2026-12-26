//! Opening the metadata group and bootstrapping IAM.
//!
//! Standalone (ADR-014 P1): one single-voter Raft group stored on the first
//! configured disk under `meta/groups/0`.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, bail};
use noglobe_core::time::Timestamp;
use noglobe_disk::Disk;
use noglobe_iam::model::{PolicyRecord, PolicyVersion, ROOT_USER, UserRecord};
use noglobe_iam::policy::builtin;
use noglobe_iam::secret::{self, MasterKey};
use noglobe_iam::{password, token};
use noglobe_meta::group::GroupConfig;
use noglobe_meta::iam::IamCommand;
use noglobe_meta::network::{LocalNetwork, LocalRouter};
use noglobe_meta::{Command, MetaGroup, MetaNode, RaftNodeId};

use crate::cluster::{self, Cluster};
use crate::config::Config;
use crate::keyfile::{KeyFile, Stored};
use crate::{keyfile, kms, startup};

pub const GROUP_DIR: &str = "groups/0";
const STANDALONE_NODE: RaftNodeId = 1;
const KEY_CHECK_PURPOSE: &str = "master-key-check";
const KEY_CHECK_PLAINTEXT: &[u8] = b"noglobe";

#[must_use]
pub fn group_dir(first_disk: &Disk) -> PathBuf {
    first_disk.layout().meta().join(GROUP_DIR)
}

/// Open (and on first start, initialize) the standalone metadata group.
pub async fn open_group(first_disk: &Disk) -> anyhow::Result<MetaGroup> {
    open_alone(first_disk, STANDALONE_NODE, "").await
}

/// Open the group without any peers. Fails to elect a leader (and so to
/// serve anything) if the group already has other members.
async fn open_alone(disk: &Disk, id: RaftNodeId, addr: &str) -> anyhow::Result<MetaGroup> {
    let dir = group_dir(disk);
    let router = LocalRouter::new();
    let net = LocalNetwork {
        router: router.clone(),
        from: id,
    };
    let group = MetaGroup::open(&dir, id, &GroupConfig::default(), net)
        .await
        .with_context(|| format!("opening metadata group in {}", dir.display()))?;
    router.register(id, group.raft().clone());
    let me = MetaNode {
        addr: addr.to_string(),
    };
    group
        .initialize([(id, me)].into())
        .await
        .context("initializing metadata group")?;
    Ok(group)
}

/// Open the group as a member of a cluster. A node without group state is
/// *not* initialized here: it waits until the leader adds it. Otherwise a
/// node that lost its disk would start an empty cluster of its own.
pub async fn open_member(first_disk: &Disk, cluster: Arc<Cluster>) -> anyhow::Result<MetaGroup> {
    let dir = group_dir(first_disk);
    let net = cluster::Network(cluster.clone());
    MetaGroup::open_with(
        &dir,
        cluster.id,
        &cluster::group_config(),
        net,
        Some(cluster),
    )
    .await
    .with_context(|| format!("opening metadata group in {}", dir.display()))
}

/// IAM state the server needs at startup.
#[derive(Debug)]
pub struct Identity {
    pub bootstrapped: bool,
    /// Present iff bootstrapped.
    pub master_keys: Vec<MasterKey>,
}

impl Identity {
    /// The key new secrets are sealed with; the others only open old ones.
    #[must_use]
    pub fn active_key(&self) -> Option<&MasterKey> {
        self.master_keys.last()
    }
}

/// Check bootstrap state and load the master key, verifying it is the key
/// this cluster was bootstrapped with.
pub async fn load(config: &Config, group: &MetaGroup) -> anyhow::Result<Identity> {
    let (bootstrapped, check) = group
        .read(|v| Ok((v.is_bootstrapped()?, v.master_key_check()?)))
        .await?;
    if !bootstrapped {
        tracing::warn!(
            "IAM is not bootstrapped: run `noglobe admin bootstrap` with the server stopped"
        );
        return Ok(Identity {
            bootstrapped,
            master_keys: Vec::new(),
        });
    }
    let Some(path) = &config.security.master_key_file else {
        bail!("IAM is bootstrapped but security.master_key_file is not configured");
    };
    let file = KeyFile::read(path)?;
    let kms = kms::of(config)?;
    if kms.is_some() && file.keys.iter().any(|(_, k)| matches!(k, Stored::Plain(_))) {
        tracing::warn!(
            "the master key file has keys that are not wrapped: run `noglobe admin master-key wrap`"
        );
    }
    let keys = file.open(kms.as_ref()).await?;
    let check = check.context("bootstrap record lacks the master key check value")?;
    if secret::open(&keys, KEY_CHECK_PURPOSE, b"", &check).is_err() {
        bail!(
            "master key file {} does not belong to this cluster",
            path.display()
        );
    }
    Ok(Identity {
        bootstrapped,
        master_keys: keys,
    })
}

/// How the root password is chosen.
#[derive(Debug, Clone)]
pub enum RootPassword {
    Given(String),
    Generate,
}

#[derive(Debug)]
pub struct BootstrapReport {
    pub user: String,
    /// Set when the password was generated; shown once.
    pub generated_password: Option<String>,
    pub master_key_created: bool,
    pub master_key_file: PathBuf,
}

/// `noglobe admin bootstrap`: create the root user, built-in policies and
/// (if missing) the master key file. Runs with the server **stopped**: it
/// takes the exclusive disk locks, so it fails while `noglobed` is running.
pub async fn bootstrap(
    config: &Config,
    user: &str,
    pw: RootPassword,
) -> anyhow::Result<BootstrapReport> {
    config.validate()?;
    let user = &noglobe_iam::model::new_name("user", user).map_err(anyhow::Error::msg)?;
    let Some(key_path) = config.security.master_key_file.clone() else {
        bail!("set security.master_key_file in the configuration before bootstrapping");
    };
    let (password, generated) = match pw {
        RootPassword::Given(p) => (p, None),
        RootPassword::Generate => {
            let p = token::new_token();
            (p.clone(), Some(p))
        }
    };
    password::check_policy(&password, user)
        .map_err(|e| anyhow::anyhow!("root password rejected: {e}"))?;

    let disks = {
        let config = config.clone();
        tokio::task::spawn_blocking(move || startup::open_disks(&config)).await??
    };
    let first = disks.first().context("no disks configured")?;
    let (id, addr) = match &config.cluster {
        None => (STANDALONE_NODE, ""),
        Some(c) => {
            let me = c.peers.iter().find(|p| p.id == c.node);
            (c.node, me.map_or("", |p| p.address.as_str()))
        }
    };
    let group = open_alone(first, id, addr).await?;
    let result = async {
        if group.read(|v| v.is_bootstrapped()).await? {
            bail!("IAM is already bootstrapped");
        }
        let kms = kms::of(config)?;
        let (keys, created) = if key_path.exists() {
            let file = KeyFile::read(&key_path)?;
            (file.open(kms.as_ref()).await?, false)
        } else {
            (keyfile::create(&key_path, kms.as_ref()).await?, true)
        };
        let key = keys.last().context("the master key file is empty")?;
        let hash = {
            let password = password.clone();
            tokio::task::spawn_blocking(move || {
                password::hash(&password, password::HashParams::default())
            })
            .await??
        };
        let now = Timestamp::now();
        let mut root = UserRecord::new(user, now);
        root.is_root = true;
        root.password_hash = Some(hash);
        root.password_changed_at = Some(now);
        let builtin_policies = builtin::ALL
            .iter()
            .map(|(n, d)| PolicyRecord {
                name: (*n).to_string(),
                builtin: true,
                created_at: now,
                versions: vec![PolicyVersion {
                    created_at: now,
                    document: (*d).to_string(),
                }],
            })
            .collect();
        let key_check = secret::seal(key, KEY_CHECK_PURPOSE, b"", KEY_CHECK_PLAINTEXT);
        group
            .write(Command::Iam(IamCommand::Bootstrap {
                root: Box::new(root),
                builtin_policies,
                key_check,
            }))
            .await?
            .map_err(|e| anyhow::anyhow!("bootstrap rejected: {e}"))?;
        Ok(BootstrapReport {
            user: user.to_string(),
            generated_password: generated,
            master_key_created: created,
            master_key_file: key_path.clone(),
        })
    }
    .await;
    group.shutdown().await?;
    drop(disks);
    result
}

/// Default root user name.
pub const DEFAULT_ROOT: &str = ROOT_USER;
