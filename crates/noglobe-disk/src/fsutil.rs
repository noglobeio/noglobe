//! Crash-safe filesystem primitives.
//!
//! Durability notes:
//! * On Linux, `fsync` on a file flushes data and metadata to stable storage
//!   (subject to the device honouring flushes); `fsync` on the parent
//!   directory makes a rename/creation durable.
//! * On macOS, `fsync` does not force the drive cache (`F_FULLFSYNC` would be
//!   required). macOS is a development platform only; Noglobe makes no
//!   durability claims there.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::DiskError;

/// fsync a directory so that entries created/renamed in it are durable.
pub fn sync_dir(dir: &Path) -> Result<(), DiskError> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| DiskError::io(dir, e))
}

/// Name of the temporary file used by [`write_atomic`] for `name`.
#[must_use]
pub fn temp_name(name: &str) -> String {
    format!(".{name}.tmp")
}

/// Atomically create or replace `dir/name` with `bytes`:
/// write to a temporary file in the same directory, fsync it, rename over the
/// target, fsync the directory. After a crash, readers observe either the old
/// content or the new content, never a mix. A leftover temporary file may
/// remain and is safe to delete.
pub fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), DiskError> {
    let tmp = dir.join(temp_name(name));
    let target = dir.join(name);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| DiskError::io(&tmp, e))?;
        f.write_all(bytes).map_err(|e| DiskError::io(&tmp, e))?;
        f.sync_all().map_err(|e| DiskError::io(&tmp, e))?;
    }
    fs::rename(&tmp, &target).map_err(|e| DiskError::io(&target, e))?;
    sync_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        write_atomic(dir.path(), "f", b"one").unwrap();
        write_atomic(dir.path(), "f", b"two").unwrap();
        assert_eq!(fs::read(dir.path().join("f")).unwrap(), b"two");
        assert!(!dir.path().join(temp_name("f")).exists());
    }
}
