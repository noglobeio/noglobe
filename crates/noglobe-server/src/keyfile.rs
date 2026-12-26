//! The cluster master key file.
//!
//! ```text
//! noglobe-master-key v1        noglobe-master-key v2
//! id=1                         active=2
//! key=<base64 of 32 bytes>     key 1 plain <base64 of 32 bytes>
//!                              key 2 vault vault:v1:<ciphertext>
//! ```
//! Version 1 has one key, as `noglobe admin bootstrap` creates it. Version 2
//! has every key anything may still be sealed with; new secrets are sealed
//! with the active one. A key that a key management service has wrapped can
//! only be used after asking that service ([`crate::kms`]).
//!
//! Loading refuses files readable by group or others.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, bail, ensure};
use data_encoding::BASE64;
use noglobe_iam::secret::MasterKey;
use zeroize::Zeroizing;

use crate::kms::Vault;

const V1: &str = "noglobe-master-key v1";
const V2: &str = "noglobe-master-key v2";

#[derive(Clone, PartialEq, Eq)]
pub enum Stored {
    Plain(Zeroizing<[u8; 32]>),
    /// As the service returned it.
    Wrapped(String),
}

impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind())
    }
}

impl Stored {
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Plain(_) => "plain",
            Self::Wrapped(_) => "vault",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyFile {
    pub active: u32,
    pub keys: Vec<(u32, Stored)>,
}

fn plain(v: &str) -> anyhow::Result<Stored> {
    let raw = BASE64.decode(v.as_bytes()).context("master key encoding")?;
    let raw = Zeroizing::new(raw);
    let key = <[u8; 32]>::try_from(raw.as_slice());
    let key = key.map_err(|_| anyhow::anyhow!("master key must be 32 bytes"))?;
    Ok(Stored::Plain(Zeroizing::new(key)))
}

/// Read a file with secrets that nobody else may read.
pub(crate) fn read_private(path: &Path, what: &str) -> anyhow::Result<Zeroizing<String>> {
    let about = || format!("reading {what} {}", path.display());
    let mode = fs::metadata(path).with_context(about)?.permissions().mode() & 0o777;
    ensure!(
        mode & 0o077 == 0,
        "{what} {} has mode {mode:o}; it must not be readable by group or others (chmod 600)",
        path.display()
    );
    Ok(Zeroizing::new(
        fs::read_to_string(path).with_context(about)?,
    ))
}

impl KeyFile {
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let text = read_private(path, "master key file")?;
        Self::parse(&text).with_context(|| format!("master key file {}", path.display()))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        let mut lines = text.lines();
        let version = lines.next();
        let lines = lines.filter(|l| !l.trim().is_empty());
        let (mut active, mut keys) = (None, Vec::new());
        match version {
            Some(V1) => {
                let mut key = None;
                for line in lines {
                    match line.split_once('=') {
                        Some(("id", v)) => active = Some(v.parse().context("master key id")?),
                        Some(("key", v)) => key = Some(plain(v)?),
                        _ => bail!("unexpected line"),
                    }
                }
                keys.extend(active.zip(key));
            }
            Some(V2) => {
                for line in lines {
                    if let Some(v) = line.strip_prefix("active=") {
                        active = Some(v.parse().context("active master key")?);
                        continue;
                    }
                    let words: Vec<_> = line.split_whitespace().collect();
                    let ["key", id, kind, value] = words[..] else {
                        bail!("unexpected line");
                    };
                    let id: u32 = id.parse().context("master key id")?;
                    ensure!(!keys.iter().any(|(i, _)| *i == id), "key {id} occurs twice");
                    let value = match kind {
                        "plain" => plain(value)?,
                        "vault" => Stored::Wrapped(value.to_string()),
                        _ => bail!("unknown kind of key {kind:?}"),
                    };
                    keys.push((id, value));
                }
            }
            _ => bail!("this is not a noglobe master key file"),
        }
        let active = active.context("the file is incomplete")?;
        ensure!(
            keys.iter().any(|(i, _)| *i == active),
            "the file is incomplete: key {active} is missing"
        );
        Ok(Self { active, keys })
    }

    fn text(&self) -> Zeroizing<String> {
        let mut out = Zeroizing::new(String::new());
        // Older versions can read this one.
        if let [(id, Stored::Plain(k))] = &self.keys[..] {
            *out = format!("{V1}\nid={id}\nkey={}\n", BASE64.encode(&**k));
            return out;
        }
        *out = format!("{V2}\nactive={}\n", self.active);
        for (id, k) in &self.keys {
            let value = match k {
                Stored::Plain(k) => Zeroizing::new(BASE64.encode(&**k)),
                Stored::Wrapped(v) => Zeroizing::new(v.clone()),
            };
            out.push_str(&format!("key {id} {} {}\n", k.kind(), *value));
        }
        out
    }

    /// Fails if the file exists.
    fn create(&self, path: &Path) -> anyhow::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("creating master key file {}", path.display()))?;
        f.write_all(self.text().as_bytes())?;
        f.sync_all()?;
        sync_parent(path)
    }

    /// Take the place of the file in one step: afterwards there is either the
    /// old or the new one, never a part.
    pub fn replace(&self, path: &Path) -> anyhow::Result<()> {
        let mut name = path.file_name().context("no file name")?.to_os_string();
        name.push(".new");
        let new = path.with_file_name(name);
        // Left by an attempt that failed before it changed anything.
        if new.exists() {
            fs::remove_file(&new)?;
        }
        self.create(&new)?;
        ensure!(
            Self::read(&new)? == *self,
            "the new file cannot be read back"
        );
        fs::rename(&new, path)?;
        sync_parent(path)
    }

    /// A new key that is not used yet, so that it can be brought to all nodes
    /// first. Returns its number.
    pub fn add(&mut self) -> anyhow::Result<u32> {
        let last = self.keys.iter().map(|(i, _)| *i).max().unwrap_or(0);
        let id = last.checked_add(1).context("no number is left")?;
        let key = MasterKey::generate(id);
        self.keys
            .push((id, Stored::Plain(Zeroizing::new(*key.as_bytes()))));
        Ok(id)
    }

    pub fn activate(&mut self, id: u32) -> anyhow::Result<()> {
        let known = self.keys.iter().any(|(i, _)| *i == id);
        ensure!(known, "there is no key {id} in the file");
        self.active = id;
        Ok(())
    }

    /// Have every plain key wrapped, and make sure that it can be unwrapped.
    pub async fn wrap(&mut self, kms: &Vault) -> anyhow::Result<usize> {
        let mut n = 0;
        for (id, k) in &mut self.keys {
            let Stored::Plain(key) = k else { continue };
            let wrapped = kms.wrap(key).await?;
            ensure!(
                *kms.unwrap(&wrapped).await? == **key,
                "the key management service returned something else than key {id}"
            );
            *k = Stored::Wrapped(wrapped);
            n += 1;
        }
        Ok(n)
    }

    pub async fn unwrap_all(&mut self, kms: Option<&Vault>) -> anyhow::Result<()> {
        for (id, k) in &mut self.keys {
            if let Stored::Wrapped(w) = k {
                let kms = kms.with_context(|| {
                    format!("key {id} is wrapped, but [security.kms] is not configured")
                })?;
                *k = Stored::Plain(kms.unwrap(w).await?);
            }
        }
        Ok(())
    }

    /// Usable keys, the active one last.
    pub async fn open(mut self, kms: Option<&Vault>) -> anyhow::Result<Vec<MasterKey>> {
        self.unwrap_all(kms).await?;
        self.keys.sort_by_key(|(id, _)| (*id == self.active, *id));
        let key = |(id, k): &(u32, Stored)| match k {
            Stored::Plain(k) => Some(MasterKey::from_bytes(*id, **k)),
            Stored::Wrapped(_) => None,
        };
        Ok(self.keys.iter().filter_map(key).collect())
    }
}

fn sync_parent(path: &Path) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Create a file with one new key (fails if it exists), wrapped if there is a
/// key management service.
pub async fn create(path: &Path, kms: Option<&Vault>) -> anyhow::Result<Vec<MasterKey>> {
    let mut f = KeyFile {
        active: 1,
        keys: Vec::new(),
    };
    f.add()?;
    if let Some(kms) = kms {
        f.wrap(kms).await?;
    }
    f.create(path)?;
    f.open(kms).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_versions_are_read_and_written() {
        let one = format!("{V1}\nid=3\nkey={}\n", BASE64.encode(&[7; 32]));
        let mut f = KeyFile::parse(&one).unwrap();
        assert_eq!(*f.text(), one);
        assert_eq!(f.add().unwrap(), 4);
        assert_eq!(f.active, 3, "not used before it is everywhere");
        f.keys.push((9, Stored::Wrapped("vault:v1:abc".into())));
        assert_eq!(KeyFile::parse(&f.text()).unwrap(), f);
        f.activate(4).unwrap();
        assert!(f.activate(5).is_err());
        assert!(!format!("{f:?}").contains('7'), "keys are not shown");
        for bad in [
            "",
            "something",
            &format!("{V1}\nid=3\n"),
            &format!("{V1}\nid=3\nkey=AAAA\n"),
            &format!("{V2}\nactive=1\n"),
            &format!("{V2}\nactive=2\nkey 1 vault x\n"),
            &format!("{V2}\nactive=1\nkey 1 vault x\nkey 1 vault y\n"),
            &format!("{V2}\nactive=1\nkey 1 other x\n"),
        ] {
            assert!(KeyFile::parse(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_active_key_seals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k");
        create(&path, None).await.unwrap();
        assert!(create(&path, None).await.is_err(), "never replaced");
        let mut f = KeyFile::read(&path).unwrap();
        f.add().unwrap();
        f.add().unwrap();
        f.activate(2).unwrap();
        f.replace(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let keys = KeyFile::read(&path).unwrap().open(None).await.unwrap();
        let ids: Vec<_> = keys.iter().map(MasterKey::id).collect();
        assert_eq!(ids, [1, 3, 2]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(KeyFile::read(&path).is_err());
    }
}
