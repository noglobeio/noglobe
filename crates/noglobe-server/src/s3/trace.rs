//! What is known about one S3 request, for metrics
//! and the log.

use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use hyper::body::{Frame, SizeHint};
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
}

impl Trace {
    pub fn new(state: &AppState, req: &Request) -> Arc<Self> {
        Arc::new(Self {
            id: Uuid::now_v7().simple().to_string(),
            ip: crate::auth::client_ip(state, req),
            received: state.metrics.s3_received.clone(),
            sent: state.metrics.s3_sent.clone(),
        })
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
        if sent {
            self.sent.inc_by(bytes);
        } else {
            self.received.inc_by(bytes);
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
