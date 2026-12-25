//! The cluster's own certificate authority.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P384_SHA384,
};

fn write_new(path: &Path, text: &str, mode: u32) -> anyhow::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    println!("created {}", path.display());
    Ok(())
}

fn params(name: &str, sans: Vec<String>, days: u32) -> anyhow::Result<CertificateParams> {
    let mut p = CertificateParams::new(sans)?;
    p.distinguished_name.push(DnType::CommonName, name);
    let now = SystemTime::now();
    // Tolerate clocks that are a little behind.
    p.not_before = (now - Duration::from_secs(3600)).into();
    p.not_after = (now + Duration::from_secs(u64::from(days) * 86400)).into();
    Ok(p)
}

pub fn create(dir: &Path, nodes: &[u64], days: u32) -> anyhow::Result<()> {
    if nodes.contains(&0) {
        bail!("node numbers start at 1");
    }
    fs::create_dir_all(dir)?;
    let (ca_crt, ca_key) = (dir.join("ca.crt"), dir.join("ca.key"));
    if !ca_crt.exists() && !ca_key.exists() {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384)?;
        let mut p = params("noglobe cluster CA", vec![], days)?;
        p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        write_new(&ca_key, &key.serialize_pem(), 0o600)?;
        write_new(&ca_crt, &p.self_signed(&key)?.pem(), 0o644)?;
    }
    let read = |p: &Path| fs::read_to_string(p).with_context(|| format!("reading {}", p.display()));
    let ca = Issuer::from_ca_cert_pem(&read(&ca_crt)?, KeyPair::from_pem(&read(&ca_key)?)?)?;
    for id in nodes {
        let (crt, key_path) = (
            dir.join(format!("node-{id}.crt")),
            dir.join(format!("node-{id}.key")),
        );
        if crt.exists() || key_path.exists() {
            println!("kept    {}", crt.display());
            continue;
        }
        let name = noglobe_server::cluster::node_name(*id);
        let key = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384)?;
        let mut p = params(&name, vec![name.clone()], days)?;
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        p.use_authority_key_identifier_extension = true;
        write_new(&key_path, &key.serialize_pem(), 0o600)?;
        write_new(&crt, &p.signed_by(&key, &ca)?.pem(), 0o644)?;
    }
    println!("Keep {} offline; nodes do not need it.", ca_key.display());
    Ok(())
}
