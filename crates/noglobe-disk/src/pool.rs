//! Reuse of large buffers.
//!
//! Data moves in pieces of about 1 MiB that one thread allocates and another
//! frees. Memory allocators keep such blocks for the thread they came from; with
//! dozens of threads that adds up to many times what is in use. These buffers
//! therefore go back to a list that all threads share.

use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, PoisonError};

use bytes::Bytes;

/// Capacities of reused buffers: 1 MiB and its halves, which are the units of
/// erasure coding, with room for a page, checksums or a block that is cut off
/// later.
const SIZES: [usize; 3] = [(256 + 80) << 10, (512 + 160) << 10, (1024 + 160) << 10];
/// Requests below this are left to the allocator.
const SMALLEST: usize = 128 << 10;
/// Unused bytes beyond this number are freed.
const KEEP: usize = 128 * SIZES[2];

static FREE: Mutex<[Vec<Vec<u8>>; 3]> = Mutex::new([const { Vec::new() }; 3]);

fn free() -> std::sync::MutexGuard<'static, [Vec<Vec<u8>>; 3]> {
    FREE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A byte vector whose memory is used again after it is dropped.
#[derive(Debug, Default)]
pub struct Pooled(Vec<u8>);

impl Pooled {
    /// An empty vector with room for at least `capacity` bytes.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let class = SIZES.iter().position(|s| capacity <= *s);
        let Some(class) = class.filter(|_| capacity >= SMALLEST) else {
            return Self(Vec::with_capacity(capacity));
        };
        let used = free()[class].pop();
        Self(used.unwrap_or_else(|| Vec::with_capacity(SIZES[class])))
    }

    /// Share the contents without copying them.
    #[must_use]
    pub fn into_bytes(mut self) -> Bytes {
        if SIZES.contains(&self.0.capacity()) {
            Bytes::from_owner(self)
        } else {
            std::mem::take(&mut self.0).into()
        }
    }
}

impl Drop for Pooled {
    fn drop(&mut self) {
        let Some(class) = SIZES.iter().position(|s| self.0.capacity() == *s) else {
            return;
        };
        self.0.clear();
        let mut free = free();
        let unused: usize = free.iter().zip(SIZES).map(|(f, s)| f.len() * s).sum();
        if unused < KEEP {
            free[class].push(std::mem::take(&mut self.0));
        }
    }
}

impl Deref for Pooled {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl DerefMut for Pooled {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}

impl AsRef<[u8]> for Pooled {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Free half of the unused buffers. Called now and then, so that the memory of
/// a busy hour is returned.
pub fn trim() {
    let mut free = free();
    let gone: Vec<_> = free.iter_mut().map(|f| f.split_off(f.len() / 2)).collect();
    drop(free);
    drop(gone);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_buffers_come_back_empty() {
        let mut a = Pooled::with_capacity(1 << 20);
        a.extend_from_slice(b"secret");
        let at = a.as_ptr();
        let shared = a.into_bytes();
        let part = shared.slice(1..3);
        drop(shared);
        assert_eq!(&part[..], b"ec");
        drop(part);
        // Other tests do not use large buffers, so the same memory returns.
        let b = Pooled::with_capacity(SIZES[2]);
        assert_eq!((b.as_ptr(), b.len()), (at, 0));
        drop(b);
        trim();
        trim();
        assert!(free().iter().all(Vec::is_empty));

        let small = Pooled::with_capacity(100);
        assert!(small.capacity() < SMALLEST);
        drop(small);
        assert!(free().iter().all(Vec::is_empty));
    }
}
