//! Accepting connections: TLS, timeouts and limits for every listener.
//!
//! The limits exist because a server that waits forever for a client that
//! never finishes its request can be exhausted by a handful of slow peers.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::ConnectInfo;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::GracefulShutdown;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert, WebPkiClientVerifier};
use rustls::sign::CertifiedKey;
use rustls::{RootCertStore, ServerConfig};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

/// A client must send its complete request head within this time; an idle
/// kept-alive connection is closed after it as well.
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long running requests may take to finish after a shutdown request.
const DRAIN: Duration = Duration::from_secs(30);
const MAX_CONNECTIONS: usize = 16 * 1024;
/// How often certificate files are checked for replacement.
const CERT_CHECK: Duration = Duration::from_secs(60);

pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

pub(crate) fn load_certs(path: &Path) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .with_context(|| format!("reading certificates from {}", path.display()))?;
    anyhow::ensure!(!certs.is_empty(), "no certificate in {}", path.display());
    Ok(certs)
}

pub(crate) fn load_key(path: &Path) -> anyhow::Result<PrivateKeyDer<'static>> {
    PrivateKeyDer::from_pem_file(path)
        .with_context(|| format!("reading the private key from {}", path.display()))
}

/// Serves the certificate found in two files and picks up replacements, so
/// that renewing a certificate needs no restart.
#[derive(Debug)]
struct Certificate {
    cert: PathBuf,
    key: PathBuf,
    current: RwLock<Arc<CertifiedKey>>,
    end: CertificateEnd,
}

/// When the certificate that is served now ends, in seconds since 1970; 0 if
/// that cannot be read.
#[derive(Debug, Clone, Default)]
pub struct CertificateEnd(Arc<AtomicI64>);

impl CertificateEnd {
    #[must_use]
    pub fn get(&self) -> Option<i64> {
        Some(self.0.load(Ordering::Relaxed)).filter(|t| *t != 0)
    }
}

type Stamp = Option<(std::time::SystemTime, std::time::SystemTime)>;

impl Certificate {
    fn open(cert: &Path, key: &Path) -> anyhow::Result<Self> {
        let (current, end) = Self::read(cert, key)?;
        Ok(Self {
            cert: cert.to_path_buf(),
            key: key.to_path_buf(),
            current: RwLock::new(current),
            end: CertificateEnd(Arc::new(AtomicI64::new(end))),
        })
    }

    /// The pair, and when its own certificate ends, the first of the chain.
    fn read(cert: &Path, key: &Path) -> anyhow::Result<(Arc<CertifiedKey>, i64)> {
        let chain = load_certs(cert)?;
        // Only a metric: a date that cannot be read must not stop the server.
        let end = match x509_parser::parse_x509_certificate(&chain[0]) {
            Ok((_, c)) => c.validity().not_after.timestamp(),
            Err(e) => {
                tracing::warn!(file = %cert.display(), "cannot read when the TLS certificate ends: {e}");
                0
            }
        };
        let ck = CertifiedKey::from_der(chain, load_key(key)?, &provider())
            .with_context(|| format!("{} and {}", cert.display(), key.display()))?;
        Ok((Arc::new(ck), end))
    }

    fn stamp(&self) -> Stamp {
        let at = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        Some((at(&self.cert)?, at(&self.key)?))
    }

    async fn watch(self: Arc<Self>) {
        let mut seen = self.stamp();
        loop {
            tokio::time::sleep(CERT_CHECK).await;
            self.refresh(&mut seen);
        }
    }

    /// Take the files again if they are not those of `seen` any more.
    fn refresh(&self, seen: &mut Stamp) {
        let now = self.stamp();
        if now == *seen || now.is_none() {
            return;
        }
        match Self::read(&self.cert, &self.key) {
            Ok((ck, end)) => {
                if let Ok(mut c) = self.current.write() {
                    *c = ck;
                }
                self.end.0.store(end, Ordering::Relaxed);
                *seen = now;
                tracing::info!(file = %self.cert.display(), "TLS certificate reloaded");
            }
            // Perhaps only one file was replaced so far; keep the old pair.
            Err(e) => tracing::warn!("cannot reload the TLS certificate: {e:#}"),
        }
    }
}

impl ResolvesServerCert for Certificate {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.current.read().ok().map(|c| c.clone())
    }
}

/// TLS for a public listener (TLS 1.2 and 1.3; hybrid post-quantum key
/// exchange with clients that support it).
pub fn public_tls(cert: &Path, key: &Path) -> anyhow::Result<(Arc<ServerConfig>, CertificateEnd)> {
    let certificate = Arc::new(Certificate::open(cert, key)?);
    let end = certificate.end.clone();
    tokio::spawn(certificate.clone().watch());
    let mut c = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certificate);
    c.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok((Arc::new(c), end))
}

/// TLS 1.3 for the cluster listener. Only clients with a certificate from
/// the cluster's own authority get through the handshake.
pub fn cluster_tls(ca: &Path, cert: &Path, key: &Path) -> anyhow::Result<Arc<ServerConfig>> {
    let mut roots = RootCertStore::empty();
    for c in load_certs(ca)? {
        roots.add(c).context("cluster CA certificate")?;
    }
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .context("cluster CA certificate")?;
    let c = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(load_certs(cert)?, load_key(key)?)
        .context("cluster node certificate")?;
    Ok(Arc::new(c))
}

/// Accept connections until `stop` becomes true, then let running requests
/// finish (up to [`DRAIN`]).
pub async fn serve(
    listener: TcpListener,
    router: Router,
    tls: Option<Arc<ServerConfig>>,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut http = auto::Builder::new(TokioExecutor::new());
    http.http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_buf_size(16 * 1024);
    http.http2()
        .timer(TokioTimer::new())
        .max_concurrent_streams(256)
        .max_header_list_size(64 * 1024)
        .keep_alive_interval(Duration::from_secs(30))
        .keep_alive_timeout(Duration::from_secs(20));
    let http = Arc::new(http);
    let acceptor = tls.map(TlsAcceptor::from);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let graceful = GracefulShutdown::new();
    // Owned here, so no connection outlives this function.
    let mut connections = tokio::task::JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let accepted = tokio::select! {
            a = listener.accept() => a,
            _ = stop.wait_for(|s| *s) => break,
        };
        let (tcp, peer) = match accepted {
            Ok(a) => a,
            Err(e) => {
                // Out of file descriptors, or the peer is already gone.
                tracing::debug!(error = %e, "accept failed");
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            tracing::warn!("connection limit reached; refusing a client");
            continue;
        };
        let _ = tcp.set_nodelay(true);
        let (router, http, acceptor) = (router.clone(), http.clone(), acceptor.clone());
        let watcher = graceful.watcher();
        connections.spawn(async move {
            let _slot = slot;
            match acceptor {
                None => connection(tcp, peer, router, &http, watcher).await,
                Some(a) => {
                    let done = tokio::time::timeout(HANDSHAKE_TIMEOUT, a.accept(tcp)).await;
                    match done {
                        Ok(Ok(io)) => connection(io, peer, router, &http, watcher).await,
                        Ok(Err(e)) => tracing::debug!(%peer, error = %e, "TLS handshake failed"),
                        Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
                    }
                }
            }
        });
    }
    drop(listener);
    if tokio::time::timeout(DRAIN, graceful.shutdown())
        .await
        .is_err()
    {
        tracing::warn!("closing connections that did not finish in time");
    }
    Ok(())
}

async fn connection<I>(
    io: I,
    peer: SocketAddr,
    router: Router,
    http: &auto::Builder<TokioExecutor>,
    watcher: hyper_util::server::graceful::Watcher,
) where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
        let mut req = req.map(axum::body::Body::new);
        req.extensions_mut().insert(ConnectInfo(peer));
        router.clone().oneshot(req)
    });
    let conn = http.serve_connection_with_upgrades(TokioIo::new(io), service);
    if let Err(e) = watcher.watch(conn.into_owned()).await {
        tracing::debug!(%peer, error = %e, "connection ended with an error");
    }
}

/// Build a client that trusts the certificate authorities of the system, and
/// say what to do if it has none.
pub(crate) fn client(b: reqwest::ClientBuilder) -> anyhow::Result<reqwest::Client> {
    b.build().map_err(|e| {
        let e = anyhow::Error::new(e);
        if format!("{e:#}").contains("No CA certificates") {
            e.context(
                "this system has no certificate authorities, install its package ca-certificates",
            )
        } else {
            e
        }
    })
}

/// Connect-time options shared by outgoing cluster connections.
pub(crate) fn tune(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    b.connect_timeout(Duration::from_secs(2))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(5))
        .pool_max_idle_per_host(64)
        .pool_idle_timeout(Duration::from_secs(45))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Writes a new pair that ends in the year `end`.
    fn renew(cert: &Path, key: &Path, end: i32) {
        let pair = rcgen::KeyPair::generate().unwrap();
        let mut p = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
        p.not_after = rcgen::date_time_ymd(end, 1, 1);
        std::fs::write(cert, p.self_signed(&pair).unwrap().pem()).unwrap();
        std::fs::write(key, pair.serialize_pem()).unwrap();
    }

    #[test]
    fn the_end_follows_a_replaced_certificate() {
        let d = tempfile::tempdir().unwrap();
        let (cert, key) = (d.path().join("tls.crt"), d.path().join("tls.key"));
        renew(&cert, &key, 2030);
        let c = Certificate::open(&cert, &key).unwrap();
        let end = c.end.clone();
        assert_eq!(end.get(), Some(1_893_456_000));

        let mut seen = None;
        renew(&cert, &key, 2031);
        c.refresh(&mut seen);
        assert_eq!(end.get(), Some(1_924_992_000));

        // What cannot be used is not served, so its end does not count.
        std::fs::write(&key, "nonsense").unwrap();
        c.refresh(&mut seen);
        assert_eq!(end.get(), Some(1_924_992_000));
    }
}
