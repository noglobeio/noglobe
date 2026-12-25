//! Shares the work of computing ETags between concurrent uploads.
//!
//! Data to be hashed goes into a queue. A few tasks take as many entries from it
//! as can be computed side by side ([`noglobe_s3::md5`]). They are fewer than
//! there are processors, so that entries gather while all of them are busy: the
//! more there is to do, the fuller the vector registers. With a single upload
//! nothing waits.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use noglobe_s3::md5::{LANES, Md5, Work, update_all};
use tokio::sync::oneshot;

/// Up to this size, sharing costs more than it saves.
const ALONE: usize = 8 * 1024;
/// More than this is computed on a thread for blocking work.
const INLINE: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Md5Queue(Arc<Mutex<Queue>>);

#[derive(Debug)]
struct Queue {
    waiting: VecDeque<(Work, oneshot::Sender<Md5>)>,
    running: usize,
    max_running: usize,
}

impl Default for Md5Queue {
    fn default() -> Self {
        let processors = std::thread::available_parallelism().map_or(1, usize::from);
        Self(Arc::new(Mutex::new(Queue {
            waiting: VecDeque::new(),
            running: 0,
            max_running: processors.div_ceil(2),
        })))
    }
}

impl Md5Queue {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add `data` to `md5`. `None` only if a computation panicked.
    pub async fn update(&self, mut md5: Md5, data: Bytes) -> Option<Md5> {
        if data.len() <= ALONE {
            md5.update(&data);
            return Some(md5);
        }
        let (tx, rx) = oneshot::channel();
        let data = vec![data];
        let start = {
            let mut q = self.lock();
            q.waiting.push_back((Work { md5, data }, tx));
            let start = q.running < q.max_running;
            q.running += usize::from(start);
            start
        };
        if start {
            tokio::spawn(
                Runner {
                    queue: self.clone(),
                    counted: true,
                }
                .run(),
            );
        }
        rx.await.ok()
    }
}

/// Counts as running until it is dropped, even by a panic.
struct Runner {
    queue: Md5Queue,
    counted: bool,
}

impl Runner {
    async fn run(mut self) {
        loop {
            // Others may be about to add something.
            tokio::task::yield_now().await;
            let (mut work, tell): (Vec<_>, Vec<_>) = {
                let mut q = self.queue.lock();
                if q.waiting.is_empty() {
                    // Under the same lock, so that no entry is left behind.
                    q.running -= 1;
                    self.counted = false;
                    return;
                }
                let n = q.waiting.len().min(LANES);
                q.waiting.drain(..n).unzip()
            };
            let size: usize = work.iter().flat_map(|w| &w.data).map(Bytes::len).sum();
            if size <= INLINE {
                update_all(&mut work);
            } else {
                let job = tokio::task::spawn_blocking(move || {
                    update_all(&mut work);
                    work
                });
                // The senders are dropped with `tell` if it panicked.
                let Ok(done) = job.await else { continue };
                work = done;
            }
            for (w, tx) in work.into_iter().zip(tell) {
                let _ = tx.send(w.md5);
            }
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        if self.counted {
            self.queue.lock().running -= 1;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn everyone_gets_their_own_result() {
        let q = Md5Queue::default();
        let jobs: Vec<_> = (0..200usize)
            .map(|i| {
                let q = q.clone();
                tokio::spawn(async move {
                    let data = vec![u8::try_from(i).unwrap(); 1 + i * 997];
                    let (a, b) = data.split_at(i * 500);
                    let mut md5 = Md5::default();
                    for part in [a, b] {
                        md5 = q.update(md5, Bytes::copy_from_slice(part)).await.unwrap();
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
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(q.lock().running, 0);
    }
}
