//! State-machine snapshot files.
//!
//! ```text
//! magic b"NOGLOBSN" (8) ‖ version u16 ‖ reserved (6)
//! record: postcard(SnapshotMeta)
//! record*: u32 LE key_len ‖ key ‖ value          (one per KV pair, key order)
//! footer: magic b"VSFOOTER" (8) ‖ record count u64 ‖ crc32c of all preceding bytes u32
//! ```
//! Records are framed (`u32 len ‖ u32 crc32c ‖ payload`). A file without a
//! valid footer is incomplete and is never selected or installed.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};

use crate::codec::{self, MAX_RECORD_LEN, RECORD_HEADER_LEN, invalid};
use crate::types::SnapshotMeta;

const MAGIC: &[u8; 8] = b"NOGLOBSN";
const FOOTER_MAGIC: &[u8; 8] = b"VSFOOTER";
const VERSION: u16 = 1;
const HEADER_LEN: usize = 16;
const FOOTER_LEN: usize = 20;

/// Streams a snapshot to a file, computing the running checksum.
pub struct SnapshotWriter {
    out: BufWriter<File>,
    crc: u32,
    count: u64,
}

impl std::fmt::Debug for SnapshotWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotWriter")
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

impl SnapshotWriter {
    pub fn new(file: File, meta: &SnapshotMeta) -> io::Result<Self> {
        let mut w = Self {
            out: BufWriter::new(file),
            crc: 0,
            count: 0,
        };
        let mut header = [0u8; HEADER_LEN];
        header[..8].copy_from_slice(MAGIC);
        header[8..10].copy_from_slice(&VERSION.to_le_bytes());
        w.raw(&header)?;
        w.raw(&codec::frame(&codec::encode(meta)?)?)?;
        Ok(w)
    }

    fn raw(&mut self, b: &[u8]) -> io::Result<()> {
        self.crc = crc32c::crc32c_append(self.crc, b);
        self.out.write_all(b)
    }

    pub fn pair(&mut self, key: &[u8], value: &[u8]) -> io::Result<()> {
        let klen = u32::try_from(key.len()).map_err(|_| invalid("key too long"))?;
        let mut payload = Vec::with_capacity(4 + key.len() + value.len());
        payload.extend_from_slice(&klen.to_le_bytes());
        payload.extend_from_slice(key);
        payload.extend_from_slice(value);
        self.raw(&codec::frame(&payload)?)?;
        self.count += 1;
        Ok(())
    }

    /// Write the footer and fsync. Returns the file, positioned at the end.
    pub fn finish(mut self) -> io::Result<File> {
        let mut footer = [0u8; FOOTER_LEN];
        footer[..8].copy_from_slice(FOOTER_MAGIC);
        footer[8..16].copy_from_slice(&self.count.to_le_bytes());
        footer[16..20].copy_from_slice(&self.crc.to_le_bytes());
        self.out.write_all(&footer)?;
        let file = self.out.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        Ok(file)
    }
}

/// Reads and verifies a snapshot file. Pairs are yielded in order; the
/// footer is checked when the reader reaches it, so callers must consume
/// the iterator to the end (and treat an error at any point as failure).
#[derive(Debug)]
pub struct SnapshotReader {
    input: BufReader<File>,
    crc: u32,
    count: u64,
    pub meta: SnapshotMeta,
    done: bool,
}

impl SnapshotReader {
    pub fn open(file: File) -> io::Result<Self> {
        let mut r = Self {
            input: BufReader::new(file),
            crc: 0,
            count: 0,
            meta: placeholder_meta(),
            done: false,
        };
        let mut header = [0u8; HEADER_LEN];
        r.raw(&mut header)?;
        if &header[..8] != MAGIC {
            return Err(invalid("not a Noglobe snapshot"));
        }
        let version = u16::from_le_bytes([header[8], header[9]]);
        if version != VERSION {
            return Err(invalid(format!("unsupported snapshot version {version}")));
        }
        let meta_bytes = r
            .record()?
            .ok_or_else(|| invalid("snapshot has no metadata"))?;
        r.meta = codec::decode(&meta_bytes)?;
        Ok(r)
    }

    fn raw(&mut self, buf: &mut [u8]) -> io::Result<()> {
        self.input
            .read_exact(buf)
            .map_err(|e| invalid(format!("truncated snapshot: {e}")))?;
        self.crc = crc32c::crc32c_append(self.crc, buf);
        Ok(())
    }

    /// Next framed record, or `None` at a verified footer.
    fn record(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut h = [0u8; RECORD_HEADER_LEN];
        let crc_before = self.crc;
        self.raw(&mut h[..8])?;
        if &h[..8] == FOOTER_MAGIC {
            let mut rest = [0u8; FOOTER_LEN - 8];
            self.input
                .read_exact(&mut rest)
                .map_err(|e| invalid(format!("truncated footer: {e}")))?;
            let count = u64::from_le_bytes(rest[..8].try_into().map_err(|_| invalid("footer"))?);
            let crc = u32::from_le_bytes(rest[8..12].try_into().map_err(|_| invalid("footer"))?);
            if crc != crc_before || count != self.count {
                return Err(invalid("snapshot footer does not match its contents"));
            }
            let mut extra = [0u8; 1];
            if self.input.read(&mut extra)? != 0 {
                return Err(invalid("trailing bytes after snapshot footer"));
            }
            self.done = true;
            return Ok(None);
        }
        let (len, crc) = codec::parse_header(&h);
        if len > MAX_RECORD_LEN {
            return Err(invalid("snapshot record too large"));
        }
        let mut payload = vec![0u8; len as usize];
        self.raw(&mut payload)?;
        if crc32c::crc32c(&payload) != crc {
            return Err(invalid("snapshot record checksum mismatch"));
        }
        Ok(Some(payload))
    }

    /// Next key/value pair, or `None` after the verified footer.
    pub fn next_pair(&mut self) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
        if self.done {
            return Ok(None);
        }
        let Some(p) = self.record()? else {
            return Ok(None);
        };
        if p.len() < 4 {
            return Err(invalid("short snapshot pair"));
        }
        let klen = u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as usize;
        if 4 + klen > p.len() {
            return Err(invalid("snapshot key length out of bounds"));
        }
        self.count += 1;
        Ok(Some((p[4..4 + klen].to_vec(), p[4 + klen..].to_vec())))
    }

    /// Consume everything and verify the footer.
    pub fn verify_to_end(mut self) -> io::Result<SnapshotMeta> {
        while self.next_pair()?.is_some() {}
        Ok(self.meta)
    }
}

fn placeholder_meta() -> SnapshotMeta {
    SnapshotMeta {
        last_log_id: None,
        last_membership: Default::default(),
    }
}
