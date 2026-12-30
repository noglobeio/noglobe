//! What is known about one S3 request, for metrics
//! and the log.

use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, ready};
use std::time::Instant;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use hyper::body::{Frame, SizeHint};
use noglobe_s3::uri::Target;
use prometheus_client::metrics::counter::Counter;
use uuid::Uuid;

use crate::state::AppState;

#[derive(Debug)]
pub(super) struct Trace {
    pub id: String,
    /// Of the client, also behind a proxy of `s3.trusted_proxies`. For the log
    /// only: policies look at the other end of the connection.
    pub ip: Option<IpAddr>,
    received: Counter,
    sent: Counter,
    /// Only if `log.access` is on.
    access: Option<Access>,
}

/// One line of the access log. It is written when the request and the answer
/// are gone, so it also comes if the client goes away in the middle.
///
/// The query is left out on purpose: it can hold the signature of a presigned
/// address or the token of a link, which open the object for whoever reads them.
#[derive(Debug)]
struct Access {
    begun: Instant,
    method: Method,
    bucket: Option<String>,
    key: Option<String>,
    /// Name and access key ID of whoever signed the request.
    signer: OnceLock<(String, String)>,
    /// 0 until there is an answer.
    status: AtomicU16,
    received: AtomicU64,
    sent: AtomicU64,
}

impl Access {
    fn new(req: &Request) -> Self {
        let (bucket, key) = match Target::parse(req.uri().path()) {
            Ok(Target::Bucket(b)) => (Some(b.to_string()), None),
            Ok(Target::Object(b, k)) => (Some(b.to_string()), Some(k.as_str().to_string())),
            _ => (None, None),
        };
        Self {
            begun: Instant::now(),
            method: req.method().clone(),
            bucket,
            key,
            signer: OnceLock::new(),
            status: AtomicU16::new(0),
            received: AtomicU64::new(0),
            sent: AtomicU64::new(0),
        }
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        let Some(a) = &self.access else { return };
        let status = Some(a.status.load(Ordering::Relaxed)).filter(|s| *s != 0);
        let signer = a.signer.get();
        // Text is given as text, not with `%`: a key can contain line breaks,
        // which must not look like further entries.
        tracing::info!(
            target: "access",
            request_id = self.id.as_str(),
            method = a.method.as_str(),
            bucket = a.bucket.as_deref(),
            key = a.key.as_deref(),
            status,
            duration_ms = u64::try_from(a.begun.elapsed().as_millis()).unwrap_or(u64::MAX),
            received = a.received.load(Ordering::Relaxed),
            sent = a.sent.load(Ordering::Relaxed),
            user = signer.map(|(user, _)| user.as_str()),
            access_key = signer.map(|(_, id)| id.as_str()),
            ip = self.ip.map(tracing::field::display),
        );
    }
}

impl Trace {
    pub fn new(state: &AppState, req: &Request) -> Arc<Self> {
        Arc::new(Self {
            id: Uuid::now_v7().simple().to_string(),
            ip: crate::auth::client_ip(state, req),
            received: state.metrics.s3_received.clone(),
            sent: state.metrics.s3_sent.clone(),
            access: state.config.log.access.then(|| Access::new(req)),
        })
    }

    /// The signature of the request is right.
    pub fn signed_by(&self, user: &str, access_key: &str) {
        if let Some(a) = &self.access {
            let _ = a.signer.set((user.to_string(), access_key.to_string()));
        }
    }

    pub fn answered(&self, status: StatusCode) {
        if let Some(a) = &self.access {
            a.status.store(status.as_u16(), Ordering::Relaxed);
        }
    }

    /// The body of the request, counted while it is read.
    pub fn request(self: &Arc<Self>, body: Body) -> Body {
        self.counted(body, false)
    }

    /// The body of the answer, counted while it is sent. If the client goes
    /// away, what it did not take is not counted.
    pub fn response(self: &Arc<Self>, body: Body) -> Body {
        self.counted(body, true)
    }

    fn counted(self: &Arc<Self>, body: Body, sent: bool) -> Body {
        Body::new(Counted {
            body,
            sent,
            trace: self.clone(),
        })
    }

    fn count(&self, sent: bool, bytes: usize) {
        let bytes = bytes as u64;
        let (metric, line) = if sent {
            (&self.sent, self.access.as_ref().map(|a| &a.sent))
        } else {
            (&self.received, self.access.as_ref().map(|a| &a.received))
        };
        metric.inc_by(bytes);
        if let Some(line) = line {
            line.fetch_add(bytes, Ordering::Relaxed);
        }
    }
}

/// Passes everything on as it comes, and keeps nothing.
#[derive(Debug)]
struct Counted {
    body: Body,
    sent: bool,
    trace: Arc<Trace>,
}

impl HttpBody for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let frame = ready!(Pin::new(&mut self.body).poll_frame(cx));
        if let Some(Ok(f)) = &frame
            && let Some(data) = f.data_ref()
        {
            self.trace.count(self.sent, data.len());
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
