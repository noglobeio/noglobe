//! The cluster master key file.
//!
//! ```text
//! noglobe-master-key v1
//! id=1
//! key=<base64 of 32 bytes>
//! ```
//! Created with mode 0600 by `noglobe admin bootstrap` if missing. Loading
//! refuses files readable by group or others.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, bail};
use noglobe_iam::secret::MasterKey;

const HEADER: &str = "noglobe-master-key v1";

pub fn load(path: &Path) -> anyhow::Result<MasterKey> {
    let meta = fs::metadata(path)
        .with_context(|| format!("reading master key file {}", path.display()))?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        bail!(
            "master key file {} has mode {mode:o}; it must not be readable by group or others (chmod 600)",
            path.display()
        );
    }
    let text = fs::read_to_string(path)
        .with_context(|| format!("reading master key file {}", path.display()))?;
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        bail!("{} is not a noglobe master key file", path.display());
    }
    let (mut id, mut key) = (None, None);
    for line in lines {
        match line.split_once('=') {
            Some(("id", v)) => id = Some(v.parse::<u32>().context("master key id")?),
            Some(("key", v)) => {
                let raw = data_encoding::BASE64
                    .decode(v.as_bytes())
                    .context("master key encoding")?;
                let arr: [u8; 32] = raw
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("master key must be 32 bytes"))?;
                key = Some(arr);
            }
            _ if line.trim().is_empty() => {}
            _ => bail!("unexpected line in master key file {}", path.display()),
        }
    }
    match (id, key) {
        (Some(id), Some(key)) => Ok(MasterKey::from_bytes(id, key)),
        _ => bail!("master key file {} is incomplete", path.display()),
    }
}

/// Create a new key file (fails if it exists). Returns the key.
pub fn create(path: &Path) -> anyhow::Result<MasterKey> {
    let key = MasterKey::generate(1);
    let body = format!(
        "{HEADER}\nid={}\nkey={}\n",
        key.id(),
        data_encoding::BASE64.encode(key.as_bytes())
    );
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating master key file {}", path.display()))?;
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    if let Some(dir) = path.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(key)
}
