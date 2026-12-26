//! Finds the limits of an S3 server: more and more connections, each sending
//! one request after the other, until most requests fail or the server is
//! gone. Works the same against every S3-compatible server.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail};
use bytes::Bytes;
use clap::Parser;
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::{self, SendRequest};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::time::timeout;

const CONNECT: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(60);

#[derive(Debug, Parser)]
struct Args {
    /// Server as host:port.
    #[arg(long)]
    host: String,
    /// Nodes of a cluster as host:port; connections are spread over them and
    /// move on to the next one when a node fails. Default: only `--host`.
    #[arg(long, value_delimiter = ',')]
    nodes: Vec<String>,
    #[arg(long, env = "ACCESS_KEY")]
    access_key: String,
    #[arg(long, env = "SECRET_KEY")]
    secret_key: String,
    /// Name in the results.
    #[arg(long)]
    system: String,
    #[arg(long, default_value = "bench")]
    bucket: String,
    /// `get`, `put` or `mixed` (70 % reads).
    #[arg(long)]
    op: String,
    /// Object size in bytes.
    #[arg(long)]
    size: usize,
    /// How many different objects are read, in mixed order. Default: 64, but at
    /// most 2 GiB in total.
    #[arg(long)]
    objects: Option<u64>,
    /// Connections in each step.
    #[arg(long, value_delimiter = ',')]
    steps: Vec<usize>,
    /// Seconds per step.
    #[arg(long, default_value_t = 8)]
    secs: u64,
    /// File that receives one JSON line per step.
    #[arg(long)]
    out: String,
    /// Address for Prometheus to read live values from.
    #[arg(long, default_value = "0.0.0.0:9901")]
    metrics: String,
}

fn hmac(key: &[u8], data: &str) -> [u8; 32] {
    #[allow(clippy::expect_used)] // HMAC takes keys of any length
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    m.update(data.as_bytes());
    m.finalize().into_bytes().into()
}

fn hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(b)
}

/// `20261231T235959Z` for the current time.
fn stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86400, secs % 86400);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe + z / 146_097 * 400 + u64::from(m <= 2);
    let (h, min, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{y:04}{m:02}{d:02}T{h:02}{min:02}{s:02}Z")
}

#[derive(Debug)]
struct Load {
    args: Args,
    body: Bytes,
    serial: AtomicU64,
    stop: AtomicBool,
    connected: AtomicUsize,
    /// Latencies in microseconds and failures of the current second.
    window: Vec<Mutex<Window>>,
    /// Text served to Prometheus.
    live: Mutex<String>,
    totals: Mutex<BTreeMap<&'static str, u64>>,
}

#[derive(Debug, Default)]
struct Window {
    micros: Vec<u32>,
    failed: BTreeMap<&'static str, u64>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Load {
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Bytes,
    ) -> anyhow::Result<Request<Full<Bytes>>> {
        let (host, at) = (&self.args.host, stamp());
        let day = &at[..8];
        let scope = format!("{day}/us-east-1/s3/aws4_request");
        let signed = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!(
            "{method}\n{path}\n\nhost:{host}\nx-amz-content-sha256:UNSIGNED-PAYLOAD\nx-amz-date:{at}\n\n{signed}\nUNSIGNED-PAYLOAD"
        );
        let text = format!(
            "AWS4-HMAC-SHA256\n{at}\n{scope}\n{}",
            hex(&Sha256::digest(canonical))
        );
        let mut key = hmac(format!("AWS4{}", self.args.secret_key).as_bytes(), day);
        for part in ["us-east-1", "s3", "aws4_request"] {
            key = hmac(&key, part);
        }
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
            self.args.access_key,
            hex(&hmac(&key, &text))
        );
        Ok(Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .header("x-amz-date", at)
            .header("x-amz-content-sha256", "UNSIGNED-PAYLOAD")
            .header("authorization", auth)
            .body(Full::new(body))?)
    }

    async fn connect(&self, slot: usize) -> anyhow::Result<SendRequest<Full<Bytes>>> {
        let nodes = &self.args.nodes;
        let to = nodes.get(slot % nodes.len().max(1));
        let tcp = TcpStream::connect(to.unwrap_or(&self.args.host));
        let tcp = timeout(CONNECT, tcp).await??;
        tcp.set_nodelay(true)?;
        let (sender, conn) = timeout(CONNECT, http1::handshake(TokioIo::new(tcp))).await??;
        tokio::spawn(conn);
        Ok(sender)
    }

    /// Send a request and read the whole answer.
    async fn send(
        &self,
        c: &mut SendRequest<Full<Bytes>>,
        method: Method,
        path: &str,
        body: Bytes,
    ) -> anyhow::Result<(StatusCode, usize)> {
        c.ready().await?;
        let r = c.send_request(self.request(method, path, body)?).await?;
        let status = r.status();
        let (mut body, mut n) = (r.into_body(), 0);
        while let Some(f) = body.frame().await {
            n += f?.data_ref().map_or(0, Bytes::len);
        }
        Ok((status, n))
    }

    /// One closed-loop client: the next request follows the last answer.
    async fn client(self: Arc<Self>, slot: usize) {
        let window = &self.window[slot % self.window.len()];
        let fail = |why| *lock(window).failed.entry(why).or_default() += 1;
        let mut open: Option<SendRequest<Full<Bytes>>> = None;
        let mut node = slot;
        while !self.stop.load(Ordering::Relaxed) {
            let mut c = match open.take() {
                Some(c) => c,
                None => match self.connect(node).await {
                    Ok(c) => {
                        self.connected.fetch_add(1, Ordering::Relaxed);
                        c
                    }
                    Err(_) => {
                        fail("no connection");
                        node += 1;
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                },
            };
            let n = self.serial.fetch_add(1, Ordering::Relaxed);
            let read = match self.args.op.as_str() {
                "get" => true,
                "put" => false,
                _ => n % 10 < 7,
            };
            let (bucket, size) = (&self.args.bucket, self.args.size);
            let begun = Instant::now();
            let r = if read {
                let path = format!("/{bucket}/ramp-{size}/{}", self.nth(n));
                timeout(REQUEST, self.send(&mut c, Method::GET, &path, Bytes::new())).await
            } else {
                let path = format!("/{bucket}/ramp-new/{n}");
                timeout(
                    REQUEST,
                    self.send(&mut c, Method::PUT, &path, self.body.clone()),
                )
                .await
            };
            let micros = u32::try_from(begun.elapsed().as_micros()).unwrap_or(u32::MAX);
            let healthy = match r {
                Ok(Ok((s, got))) if s.is_success() && (!read || got == size) => {
                    lock(window).micros.push(micros);
                    true
                }
                Ok(Ok((StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS, _))) => {
                    fail("busy (503)");
                    // Clients back off when asked to.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    true
                }
                Ok(Ok(_)) => {
                    fail("wrong answer");
                    true
                }
                Ok(Err(_)) => {
                    fail("connection broken");
                    false
                }
                Err(_) => {
                    fail("no answer in 60 s");
                    false
                }
            };
            if healthy && !c.is_closed() {
                open = Some(c);
            } else {
                self.connected.fetch_sub(1, Ordering::Relaxed);
                node += 1;
            }
        }
        if open.is_some() {
            self.connected.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn take_window(&self) -> Window {
        let mut all = Window::default();
        for w in &self.window {
            let w = std::mem::take(&mut *lock(w));
            all.micros.extend(w.micros);
            for (k, n) in w.failed {
                *all.failed.entry(k).or_default() += n;
            }
        }
        all.micros.sort_unstable();
        all
    }

    fn publish(&self, w: &Window, clients: usize) {
        let l = format!(
            "system=\"{}\",op=\"{}\",size=\"{}\"",
            self.args.system, self.args.op, self.args.size
        );
        let mut t = lock(&self.totals);
        *t.entry("ok").or_default() += w.micros.len() as u64;
        for (k, n) in &w.failed {
            *t.entry(k).or_default() += n;
        }
        let mut s = format!("ramp_connections{{{l}}} {clients}\n");
        for (result, n) in t.iter() {
            s += &format!("ramp_requests_total{{{l},result=\"{result}\"}} {n}\n");
        }
        s += &format!(
            "ramp_latency_seconds{{{l},stat=\"mean\"}} {}\n",
            mean(&w.micros) / 1000.0
        );
        for q in [50.0, 95.0, 99.0] {
            let v = quantile(&w.micros, q) / 1000.0;
            s += &format!("ramp_latency_seconds{{{l},stat=\"p{q}\"}} {v}\n");
        }
        *lock(&self.live) = s;
    }

    /// Every object once in each round, but not in the order of their names.
    fn nth(&self, n: u64) -> u64 {
        // A prime, so it shares no factor with a smaller number of objects.
        let n = u128::from(n) * 2_654_435_761 % u128::from(self.objects());
        u64::try_from(n).unwrap_or(0)
    }

    fn objects(&self) -> u64 {
        let few = ((2 << 30) / self.args.size.max(1) as u64).clamp(1, 64);
        self.args.objects.unwrap_or(few).max(1)
    }

    /// Store the objects that will be read. Not part of any measurement.
    async fn seed(self: &Arc<Self>) -> anyhow::Result<()> {
        let next = Arc::new(AtomicU64::new(0));
        let tasks: Vec<_> = (0..self.objects().min(64))
            .map(|slot| {
                let (load, next) = (self.clone(), next.clone());
                tokio::spawn(async move {
                    let mut c = load.connect(usize::try_from(slot)?).await?;
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= load.objects() {
                            return anyhow::Ok(());
                        }
                        let path = format!("/{}/ramp-{}/{i}", load.args.bucket, load.args.size);
                        let put = load.send(&mut c, Method::PUT, &path, load.body.clone());
                        let (s, _) = put.await?;
                        if !s.is_success() {
                            bail!("storing {path}: {s}");
                        }
                    }
                })
            })
            .collect();
        for t in tasks {
            t.await??;
        }
        Ok(())
    }

    /// Delete what a step has written, so that long tests do not fill the
    /// disk. Not part of any measurement.
    async fn clean(self: &Arc<Self>, written: std::ops::Range<u64>) {
        let next = Arc::new(AtomicU64::new(written.start));
        let tasks: Vec<_> = (0..32)
            .map(|slot| {
                let (load, next) = (self.clone(), next.clone());
                tokio::spawn(async move {
                    let mut c = load.connect(slot).await?;
                    loop {
                        let n = next.fetch_add(1, Ordering::Relaxed);
                        if n >= written.end {
                            return anyhow::Ok(());
                        }
                        let path = format!("/{}/ramp-new/{n}", load.args.bucket);
                        let r = load.send(&mut c, Method::DELETE, &path, Bytes::new());
                        if !matches!(timeout(REQUEST, r).await, Ok(Ok(_))) {
                            c = load.connect(slot).await?;
                        }
                    }
                })
            })
            .collect();
        for t in tasks {
            let _ = t.await;
        }
    }

    /// Create the bucket and the objects that are read.
    async fn prepare(self: &Arc<Self>) -> anyhow::Result<()> {
        let mut c = self.connect(0).await.context("connecting")?;
        let bucket = format!("/{}", self.args.bucket);
        let (s, _) = self
            .send(&mut c, Method::PUT, &bucket, Bytes::new())
            .await?;
        if !s.is_success() && s != StatusCode::CONFLICT {
            bail!("creating the bucket: {s}");
        }
        if self.args.op != "put" {
            self.seed().await?;
        }
        Ok(())
    }

    /// Does the server answer a simple request within ten seconds?
    async fn answers(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        let bucket = format!("/{}", self.args.bucket);
        for node in 0.. {
            if Instant::now() >= deadline {
                break;
            }
            if let Ok(mut c) = self.connect(node).await {
                let r = self.send(&mut c, Method::HEAD, &bucket, Bytes::new());
                if matches!(timeout(Duration::from_secs(5), r).await, Ok(Ok((s, _))) if s.is_success())
                {
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    }

    async fn step(self: &Arc<Self>, clients: usize) -> anyhow::Result<bool> {
        self.stop.store(false, Ordering::Relaxed);
        self.take_window();
        let first = self.serial.load(Ordering::Relaxed);
        let tasks: Vec<_> = (0..clients)
            .map(|i| tokio::spawn(self.clone().client(i)))
            .collect();
        // Connecting is not part of the measurement.
        let ramp = Instant::now();
        while self.connected.load(Ordering::Relaxed) < clients
            && ramp.elapsed() < Duration::from_secs(5)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.take_window();
        let begun = Instant::now();
        let mut all = Window::default();
        for _ in 0..self.args.secs {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let w = self.take_window();
            self.publish(&w, clients);
            all.micros.extend(w.micros);
            for (k, n) in w.failed {
                *all.failed.entry(k).or_default() += n;
            }
        }
        let secs = begun.elapsed().as_secs_f64();
        let open = self.connected.load(Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        // Requests still running count as failed if they never finish.
        let end = Instant::now() + Duration::from_secs(15);
        let mut stuck = 0;
        for t in tasks {
            let abort = t.abort_handle();
            if timeout(end.saturating_duration_since(Instant::now()), t)
                .await
                .is_err()
            {
                abort.abort();
                stuck += 1;
            }
        }
        self.connected.store(0, Ordering::Relaxed);
        if stuck > 0 {
            *all.failed
                .entry("still waiting after the step")
                .or_default() += stuck;
        }
        all.micros.sort_unstable();
        let (ok, failed) = (all.micros.len() as u64, all.failed.values().sum::<u64>());
        let alive = self.answers().await;
        let ms = |q| quantile(&all.micros, q);
        let share = 100.0 * failed as f64 / (ok + failed).max(1) as f64;
        let row = json!({
            "system": self.args.system, "op": self.args.op, "size": self.args.size,
            "connections": clients, "connected": open,
            "rps": ok as f64 / secs, "mib_s": ok as f64 / secs * self.args.size as f64 / 1048576.0,
            "mean_ms": mean(&all.micros), "p50_ms": ms(50.0), "p95_ms": ms(95.0), "p99_ms": ms(99.0), "max_ms": ms(100.0),
            "ok": ok, "failed": failed, "failed_percent": share, "failures": all.failed, "alive": alive,
        });
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.args.out)?;
        writeln!(f, "{row}")?;
        println!(
            "{:<18} {:<5} {:>8} B {:>6} conn {:>9.0} req/s  mean {:>8.1}  p50 {:>8.1}  p95 {:>8.1}  p99 {:>8.1}  max {:>8.0} ms  failed {:>6.2} % {}{}",
            self.args.system,
            self.args.op,
            self.args.size,
            clients,
            ok as f64 / secs,
            mean(&all.micros),
            ms(50.0),
            ms(95.0),
            ms(99.0),
            ms(100.0),
            share,
            if failed > 0 {
                format!("{:?}", all.failed)
            } else {
                String::new()
            },
            if alive {
                ""
            } else {
                "  SERVER DOES NOT ANSWER ANY MORE"
            }
        );
        if alive && self.args.op != "get" && self.args.size >= 1 << 20 {
            self.clean(first..self.serial.load(Ordering::Relaxed)).await;
        }
        Ok(alive && share < 50.0)
    }
}

/// Milliseconds; `v` is sorted microseconds.
fn quantile(v: &[u32], q: f64) -> f64 {
    let i = ((v.len() as f64 * q / 100.0).ceil() as usize).clamp(1, v.len().max(1)) - 1;
    v.get(i).map_or(0.0, |&x| f64::from(x) / 1000.0)
}

fn mean(v: &[u32]) -> f64 {
    v.iter().map(|&x| f64::from(x)).sum::<f64>() / v.len().max(1) as f64 / 1000.0
}

async fn serve_metrics(load: Arc<Load>) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind(&load.args.metrics).await?;
    loop {
        let (mut c, _) = l.accept().await?;
        let _ = c.read(&mut [0; 4096]).await;
        let b = lock(&load.live).clone();
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain; version=0.0.4\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            b.len()
        );
        let _ = c.write_all((head + &b).as_bytes()).await;
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    // Not compressible and not all zero, in case a server looks for that.
    let mut seed = Sha256::digest(b"s3-load").to_vec();
    while seed.len() < args.size {
        let next = Sha256::digest(&seed[seed.len() - 32..]);
        seed.extend_from_slice(&next);
    }
    seed.truncate(args.size);
    let load = Arc::new(Load {
        body: seed.into(),
        serial: AtomicU64::default(),
        stop: AtomicBool::default(),
        connected: AtomicUsize::default(),
        window: (0..64).map(|_| Mutex::default()).collect(),
        live: Mutex::default(),
        totals: Mutex::default(),
        args,
    });
    tokio::spawn(serve_metrics(load.clone()));
    load.prepare().await?;
    for &clients in &load.args.steps {
        if !load.step(clients).await? {
            println!("{}: limit reached", load.args.system);
            break;
        }
    }
    Ok(())
}
