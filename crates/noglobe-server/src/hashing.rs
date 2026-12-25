//! Shares the work of computing ETags between concurrent uploads.
//!
//! Whoever has data to hash puts it into a queue, lets others do the same, and
//! then takes as many entries as can be computed side by side
//! ([`noglobe_s3::md5`]). With one upload nothing waits; the busier the server
//! is, the fuller the vector registers.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use bytes::Bytes;
use noglobe_s3::md5::{LANES, Md5, Work, update_all};
use tokio::sync::oneshot;

/// More than this is computed on a thread for blocking work.
const INLINE: usize = 256 * 1024;

#[derive(Debug, Default)]
pub struct Md5Queue(Mutex<VecDeque<(Work, oneshot::Sender<Md5>)>>);

impl Md5Queue {
    /// Add `data` to `md5`. `None` only if a computation panicked.
    pub async fn update(&self, md5: Md5, data: Vec<Bytes>) -> Option<Md5> {
        let (tx, mut rx) = oneshot::channel();
        let queue = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        queue().push_back((Work { md5, data }, tx));
        tokio::task::yield_now().await;
        loop {
            if let Ok(done) = rx.try_recv() {
                return Some(done);
            }
            let (mut work, tell): (Vec<_>, Vec<_>) = {
                let mut q = queue();
                let n = q.len().min(LANES);
                q.drain(..n).unzip()
            };
            if work.is_empty() {
                return rx.await.ok(); // someone else is at it
            }
            let size: usize = work.iter().flat_map(|w| &w.data).map(Bytes::len).sum();
            if size <= INLINE {
                update_all(&mut work);
            } else {
                let job = tokio::task::spawn_blocking(move || {
                    update_all(&mut work);
                    work
                });
                work = job.await.ok()?;
            }
            for (w, tx) in work.into_iter().zip(tell) {
                let _ = tx.send(w.md5);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn everyone_gets_their_own_result() {
        let q = Arc::new(Md5Queue::default());
        let jobs: Vec<_> = (0..200usize)
            .map(|i| {
                let q = q.clone();
                tokio::spawn(async move {
                    let data = vec![u8::try_from(i).unwrap(); 1 + i * 997];
                    let (a, b) = data.split_at(i * 500);
                    let mut md5 = Md5::default();
                    for part in [a, b] {
                        let pieces = part.chunks(10_000).map(Bytes::copy_from_slice);
                        md5 = q.update(md5, pieces.collect()).await.unwrap();
                    }
                    let mut want = Md5::default();
                    want.update(&data);
                    assert_eq!(md5.finish(), want.finish(), "{i}");
                })
            })
            .collect();
        for j in jobs {
            j.await.unwrap();
        }
    }
}
