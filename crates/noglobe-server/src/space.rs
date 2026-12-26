//! Free space on the disks.
//!
//! A disk that is filled to the last byte cannot even record a deletion, so
//! nobody could make room again. New data therefore stops while some space is
//! left: first chunks on that disk ([`Space::tight`]), and when the disk with
//! the metadata has used up half of the rest, every upload
//! ([`Space::full`]). Reading and deleting go on.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use noglobe_chunk::ChunkStore;
use serde::{Deserialize, Serialize};

const GIB: u64 = 1 << 30;
/// How long a measurement counts, in milliseconds.
const FRESH: u64 = 100;

/// What a node says about one of its disks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    /// Bytes this process may still write, and size of the file system. Both
    /// are 0 if unknown.
    pub free: u64,
    pub size: u64,
    /// Takes no new chunks.
    pub tight: bool,
    /// Takes nothing new if the metadata is on it.
    pub full: bool,
}

impl Space {
    /// `keep` is what stays free; by default 2 % of the disk, but 1 to 5 GiB,
    /// and at most a tenth of a small disk.
    fn judge(free: u64, size: u64, keep: Option<u64>) -> Self {
        let keep = keep.unwrap_or_else(|| (size / 50).clamp(GIB, 5 * GIB).min(size / 10));
        Self {
            free,
            size,
            tight: free < keep,
            full: free < keep / 2,
        }
    }
}

/// The last measurement of each disk of this node.
#[derive(Debug)]
pub struct Meter {
    begun: Instant,
    keep: Option<u64>,
    disks: Vec<Reading>,
}

#[derive(Debug, Default)]
struct Reading {
    /// Milliseconds after `begun`, plus one; 0 before the first measurement.
    at: AtomicU64,
    free: AtomicU64,
    size: AtomicU64,
}

impl Meter {
    #[must_use]
    pub fn new(disks: usize, keep_free_gib: Option<u32>) -> Self {
        Self {
            begun: Instant::now(),
            keep: keep_free_gib.map(|g| u64::from(g) * GIB),
            disks: (0..disks).map(|_| Reading::default()).collect(),
        }
    }

    /// Space on disk `i` of `stores`, measured a moment ago.
    pub fn read(&self, stores: &[ChunkStore], i: usize) -> Space {
        let (Some(r), Some(store)) = (self.disks.get(i), stores.get(i)) else {
            return Space::default();
        };
        let now = u64::try_from(self.begun.elapsed().as_millis()).unwrap_or(u64::MAX - 1) + 1;
        let at = r.at.load(Relaxed);
        // Of many requests at the same time, one measures.
        if (at == 0 || now.saturating_sub(at) > FRESH)
            && r.at.compare_exchange(at, now, Relaxed, Relaxed).is_ok()
        {
            match rustix::fs::statvfs(store.disk().layout().root()) {
                Ok(s) => {
                    r.free.store(s.f_bavail.saturating_mul(s.f_frsize), Relaxed);
                    r.size.store(s.f_blocks.saturating_mul(s.f_frsize), Relaxed);
                }
                Err(e) => tracing::warn!(error = %e, "cannot read the free space of a disk"),
            }
        }
        match (r.free.load(Relaxed), r.size.load(Relaxed)) {
            (_, 0) => Space::default(),
            (free, size) => Space::judge(free, size, self.keep),
        }
    }

    pub fn all(&self, stores: &[ChunkStore]) -> Vec<Space> {
        (0..stores.len()).map(|i| self.read(stores, i)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_is_kept_for_deletions() {
        let state = |free, size, keep| {
            let s = Space::judge(free, size, keep);
            (s.tight, s.full)
        };
        // A tenth of a small disk, 2 % of a larger one, 5 GiB at most.
        assert_eq!(state(3 * GIB, 20 * GIB, None), (false, false));
        assert_eq!(state(GIB * 3 / 4, 20 * GIB, None), (true, false));
        assert_eq!(state(GIB / 4, 4 * GIB, None), (true, false));
        assert_eq!(state(GIB / 8, 4 * GIB, None), (true, true));
        assert_eq!(state(3 * GIB, 100 * GIB, None), (false, false));
        assert_eq!(state(GIB * 3 / 2, 100 * GIB, None), (true, false));
        assert_eq!(state(GIB / 2, 100 * GIB, None), (true, true));
        assert_eq!(state(6 * GIB, 10_000 * GIB, None), (false, false));
        assert_eq!(state(4 * GIB, 10_000 * GIB, None), (true, false));
        assert_eq!(state(2 * GIB, 10_000 * GIB, None), (true, true));
        // Set by hand; 0 switches it off.
        assert_eq!(state(8 * GIB, 100 * GIB, Some(10 * GIB)), (true, false));
        assert_eq!(state(0, 100 * GIB, Some(0)), (false, false));
    }
}
