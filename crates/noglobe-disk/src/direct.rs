//! Writing past the page cache (`O_DIRECT`).
//!
//! New data is flushed right after it is written, so a copy of it in the page
//! cache costs processor time and memory and gains nothing. Direct writes need
//! memory, file offset and length aligned to pages. Where the system or the
//! file system cannot do it, the same bytes are written the ordinary way.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

use crate::pool::Pooled;

pub const PAGE: usize = 4096;

/// Decides whether space for appends is filled with zeros in advance.
///
/// Appending to a file means a commit of the file system's journal with every
/// flush. Zeros written ahead avoid it, which makes small batches 1.5 to 1.8
/// times as fast, but everything is written twice. For large batches the
/// commit hardly counts, and the disk is better left alone.
#[derive(Debug)]
pub struct Ahead {
    /// Bytes for each flush, averaged over the last ones.
    mean: usize,
    limit: usize,
}

impl Ahead {
    /// Zeros are written while batches are smaller than `limit` on average.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self { mean: 0, limit }
    }

    /// Take note of a batch; tells whether to prepare space for the next ones.
    pub fn worthwhile(&mut self, bytes: usize) -> bool {
        self.mean = (self.mean * 7 + bytes.min(self.limit * 8)) / 8;
        self.mean < self.limit
    }
}

/// A buffer of a fixed capacity that begins at a page boundary.
#[derive(Debug)]
pub struct Buffer {
    bytes: Pooled,
    start: usize,
    capacity: usize,
}

impl Buffer {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let mut bytes = Pooled::with_capacity(capacity + PAGE);
        // Allocated once and never grown, so the boundary stays where it is.
        let start = bytes.as_ptr().align_offset(PAGE).min(PAGE);
        bytes.resize(start, 0);
        Self {
            bytes,
            start,
            capacity,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len() - self.start
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn room(&self) -> usize {
        self.capacity - self.len()
    }

    /// Append the part of `data` that fits; returns its length.
    pub fn push(&mut self, data: &[u8]) -> usize {
        let n = data.len().min(self.room());
        self.bytes.extend_from_slice(&data[..n]);
        n
    }

    /// Append zeros up to the next page boundary.
    pub fn pad(&mut self) {
        let len = self.len().next_multiple_of(PAGE).min(self.capacity);
        self.bytes.resize(self.start + len, 0);
    }

    pub fn clear(&mut self) {
        self.bytes.truncate(self.start);
    }
}

impl std::ops::Deref for Buffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[self.start..]
    }
}

impl std::ops::DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes[self.start..]
    }
}

/// A second handle of the file at `path` for direct writes, if possible.
#[cfg(target_os = "linux")]
#[must_use]
pub fn open(path: &Path) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let flag = i32::try_from(rustix::fs::OFlags::DIRECT.bits()).ok()?;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).custom_flags(flag).open(path).ok()
}

#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn open(_: &Path) -> Option<File> {
    None
}

/// Write `parts` one after the other to `offset`. `direct` is used if the
/// arguments allow it.
pub fn write(
    file: &File,
    direct: Option<&File>,
    parts: &[&[u8]],
    mut offset: u64,
) -> io::Result<()> {
    // The kernel accepts 1024 pieces for a call.
    for group in parts.chunks(1024) {
        let mut done = match direct {
            Some(d) => write_direct(d, group, offset)?,
            None => 0,
        };
        for part in group {
            let skip = done.min(part.len());
            file.write_all_at(&part[skip..], offset + skip as u64)?;
            done -= skip;
            offset += part.len() as u64;
        }
    }
    Ok(())
}

/// Returns how many bytes were written; the rest needs the ordinary way.
#[cfg(target_os = "linux")]
fn write_direct(file: &File, parts: &[&[u8]], offset: u64) -> io::Result<usize> {
    use rustix::io::Errno;
    let aligned =
        |p: &&[u8]| p.len().is_multiple_of(PAGE) && p.as_ptr().addr().is_multiple_of(PAGE);
    if !offset.is_multiple_of(PAGE as u64) || !parts.iter().all(aligned) {
        return Ok(0);
    }
    let parts: Vec<_> = parts.iter().map(|p| io::IoSlice::new(p)).collect();
    match rustix::io::pwritev(file, &parts, offset) {
        Ok(n) => Ok(n),
        Err(Errno::INVAL | Errno::OPNOTSUPP | Errno::INTR | Errno::AGAIN) => Ok(0),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn write_direct(_: &File, _: &[&[u8]], _: u64) -> io::Result<usize> {
    Ok(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn space_is_prepared_only_for_small_batches() {
        let mut a = Ahead::new(100);
        assert!((0..50).all(|_| a.worthwhile(60)));
        assert!(a.worthwhile(200), "one large batch changes nothing");
        (0..50).for_each(|_| _ = a.worthwhile(150));
        assert!(!a.worthwhile(150));
        assert!(!a.worthwhile(1), "nor does one small batch");
        (0..50).for_each(|_| _ = a.worthwhile(60));
        assert!(a.worthwhile(60));
    }

    #[test]
    fn direct_or_not_the_bytes_are_the_same() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("f");
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let direct = open(&path);
        let mut want = vec![0; PAGE];
        let buffers: Vec<Buffer> = (1..1500usize)
            .map(|i| {
                let mut b = Buffer::new(3 * PAGE);
                assert_eq!(b.as_ptr().addr() % PAGE, 0);
                let data = vec![u8::try_from(i % 251).unwrap(); i * 7];
                assert_eq!(b.push(&data), data.len().min(3 * PAGE));
                b.pad();
                want.extend_from_slice(&b);
                b
            })
            .collect();
        let parts: Vec<&[u8]> = buffers.iter().map(|b| &b[..]).collect();
        write(&file, direct.as_ref(), &parts, PAGE as u64).unwrap();
        // Not aligned at all.
        let at = want.len() as u64;
        write(&file, direct.as_ref(), &[b"odd", b"bytes"], at).unwrap();
        want.extend_from_slice(b"oddbytes");
        assert!(std::fs::read(&path).unwrap() == want);
    }
}
