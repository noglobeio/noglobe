//! Value and record encodings.
//!
//! * Stored values: `u16 LE schema version ‖ postcard(value)`. Readers reject
//!   unknown schema versions.
//! * Framed records (log segments, snapshots): `u32 LE len ‖ u32 LE crc32c(payload) ‖ payload`.

use std::io;

use serde::Serialize;
use serde::de::DeserializeOwned;

pub const VALUE_SCHEMA_VERSION: u16 = 1;
pub const RECORD_HEADER_LEN: usize = 8;
/// Upper bound on one framed record; protects against corrupt length fields.
pub const MAX_RECORD_LEN: u32 = 64 * 1024 * 1024;

pub fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

pub fn encode_value<T: Serialize>(v: &T) -> io::Result<Vec<u8>> {
    let mut out = VALUE_SCHEMA_VERSION.to_le_bytes().to_vec();
    out.extend(postcard::to_stdvec(v).map_err(|e| invalid(format!("encode: {e}")))?);
    Ok(out)
}

pub fn decode_value<T: DeserializeOwned>(b: &[u8]) -> io::Result<T> {
    if b.len() < 2 {
        return Err(invalid("value too short"));
    }
    let version = u16::from_le_bytes([b[0], b[1]]);
    if version != VALUE_SCHEMA_VERSION {
        return Err(invalid(format!(
            "unsupported value schema version {version}"
        )));
    }
    postcard::from_bytes(&b[2..]).map_err(|e| invalid(format!("decode: {e}")))
}

pub fn encode(v: &impl Serialize) -> io::Result<Vec<u8>> {
    postcard::to_stdvec(v).map_err(|e| invalid(format!("encode: {e}")))
}

pub fn decode<T: DeserializeOwned>(b: &[u8]) -> io::Result<T> {
    postcard::from_bytes(b).map_err(|e| invalid(format!("decode: {e}")))
}

/// Frame `payload` as a record.
pub fn frame(payload: &[u8]) -> io::Result<Vec<u8>> {
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|&l| l <= MAX_RECORD_LEN)
        .ok_or_else(|| invalid("record too large"))?;
    let mut out = Vec::with_capacity(RECORD_HEADER_LEN + payload.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc32c::crc32c(payload).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Parse a record header: `(payload_len, crc)`.
#[must_use]
pub fn parse_header(h: &[u8; RECORD_HEADER_LEN]) -> (u32, u32) {
    (
        u32::from_le_bytes([h[0], h[1], h[2], h[3]]),
        u32::from_le_bytes([h[4], h[5], h[6], h[7]]),
    )
}

/// `value ‖ crc32c(value)` for small standalone files (vote, purge marker).
pub fn with_crc(payload: &[u8]) -> Vec<u8> {
    let mut out = payload.to_vec();
    out.extend_from_slice(&crc32c::crc32c(payload).to_le_bytes());
    out
}

pub fn check_crc(buf: &[u8]) -> io::Result<&[u8]> {
    if buf.len() < 4 {
        return Err(invalid("file too short"));
    }
    let (payload, crc) = buf.split_at(buf.len() - 4);
    if crc32c::crc32c(payload).to_le_bytes() != crc {
        return Err(invalid("checksum mismatch"));
    }
    Ok(payload)
}
