//! Erasure coding of chunks (ADR-006).
//!
//! A chunk is cut into stripes of [`STRIPE`] bytes, and each stripe into
//! `data` units, to which `parity` units are computed. Shard `i` consists of
//! unit `i` of every stripe. So a stripe can be written as soon as it was
//! received, and a small range is read from one or two shards.
//!
//! Units have an even length; the last stripe is padded with zeros. Any `data`
//! shards are enough to compute the others.

use bytes::Bytes;
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::manifest::{Shard, shard_len};
use noglobe_core::policy::{DurabilityPolicy, Redundancy};
use reed_solomon_simd::ReedSolomonEncoder;

use crate::matrix;

/// Bytes of a chunk that are coded together. Part of the on-disk format.
pub const STRIPE: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Code {
    pub data: u8,
    pub parity: u8,
}

/// Where a byte of a chunk is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub shard: usize,
    /// Offset within the shard.
    pub at: u64,
    /// Consecutive bytes of the chunk that follow there.
    pub len: u64,
}

/// One unit of every shard, as far as it applies to a stripe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stripe {
    /// Offset of its units within their shards.
    pub at: u64,
    pub unit: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ErasureError {
    #[error("stripes cannot be cut into {0} units")]
    Unsupported(u8),
    #[error("a stripe of {0} bytes")]
    Length(usize),
    #[error(transparent)]
    Code(#[from] reed_solomon_simd::Error),
}

impl Code {
    /// The code a policy asks for; `None` for whole copies.
    pub fn of(policy: DurabilityPolicy) -> Result<Option<Self>, ErasureError> {
        let Redundancy::ErasureCoded { data, parity, .. } = policy.redundancy else {
            return Ok(None);
        };
        // Otherwise full stripes would need padding as well.
        if data == 0 || !STRIPE.is_multiple_of(2 * u64::from(data)) {
            return Err(ErasureError::Unsupported(data));
        }
        Ok(Some(Self { data, parity }))
    }

    #[must_use]
    pub fn width(self) -> usize {
        usize::from(self.data) + usize::from(self.parity)
    }

    /// The stripe with byte `offset` of a chunk of `len` bytes.
    #[must_use]
    pub fn stripe(self, len: u64, offset: u64) -> Stripe {
        let n = offset / STRIPE;
        Stripe {
            at: n * shard_len(STRIPE, self.data),
            unit: shard_len((len - n * STRIPE).min(STRIPE), self.data),
        }
    }

    /// Where byte `offset` of a chunk of `len` bytes is.
    #[must_use]
    pub fn find(self, len: u64, offset: u64) -> Position {
        let Stripe { at, unit } = self.stripe(len, offset);
        let within = offset % STRIPE;
        let left = len - offset;
        Position {
            shard: usize::try_from(within / unit).unwrap_or(usize::MAX),
            at: at + within % unit,
            len: (unit - within % unit).min(left),
        }
    }
}

/// Computes the parity of one stripe after the other.
pub struct Encoder {
    pub code: Code,
    /// With the unit length it is set up for.
    rs: Option<(usize, ReedSolomonEncoder)>,
}

impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Encoder").field(&self.code).finish()
    }
}

impl Encoder {
    #[must_use]
    pub fn new(code: Code) -> Self {
        Self { code, rs: None }
    }

    /// The units of a stripe, one for each shard. Full data units share the
    /// memory of `stripe`.
    pub fn encode(&mut self, stripe: &Bytes) -> Result<Vec<Bytes>, ErasureError> {
        let wrong = || ErasureError::Length(stripe.len());
        if stripe.is_empty() || stripe.len() as u64 > STRIPE {
            return Err(wrong());
        }
        let unit = shard_len(stripe.len() as u64, self.code.data);
        let unit = usize::try_from(unit).map_err(|_| wrong())?;
        let mut units: Vec<Bytes> = (0..usize::from(self.code.data))
            .map(|i| {
                let from = (i * unit).min(stripe.len());
                let to = (from + unit).min(stripe.len());
                if to - from == unit {
                    return stripe.slice(from..to);
                }
                let mut padded = stripe[from..to].to_vec();
                padded.resize(unit, 0);
                padded.into()
            })
            .collect();
        let parity = self.parity(unit, &units)?;
        units.extend(parity);
        Ok(units)
    }

    fn parity(&mut self, unit: usize, data: &[Bytes]) -> Result<Vec<Bytes>, ErasureError> {
        let (k, m) = (usize::from(self.code.data), usize::from(self.code.parity));
        let mut rs = match self.rs.take() {
            Some((u, rs)) if u == unit => rs,
            _ => ReedSolomonEncoder::new(k, m, unit)?,
        };
        for d in data {
            rs.add_original_shard(d)?;
        }
        let done = rs.encode()?;
        let parity = done.recovery_iter().map(Bytes::copy_from_slice).collect();
        drop(done);
        self.rs = Some((unit, rs));
        Ok(parity)
    }
}

/// Fill in the data units of a stripe that are not in `have`, which holds at
/// least `data` units with their shard numbers. Returns all data units in order.
pub fn data_units(code: Code, have: &[(usize, Bytes)]) -> Result<Vec<Bytes>, ErasureError> {
    let k = usize::from(code.data);
    let unit = have.first().map_or(0, |(_, b)| b.len());
    let wrong = || ErasureError::Length(unit);
    if have.len() < k || unit % 2 != 0 || have.iter().any(|(_, b)| b.len() != unit) {
        return Err(wrong());
    }
    let mut units: Vec<Option<Bytes>> = vec![None; k];
    for (i, b) in have {
        if let Some(u) = units.get_mut(*i) {
            *u = Some(b.clone());
        }
    }
    let missing: Vec<usize> = (0..k).filter(|i| units[*i].is_none()).collect();
    if !missing.is_empty() {
        // Data first, since it needs no computing.
        let mut have: Vec<(usize, &[u8])> = have.iter().map(|(i, b)| (*i, &b[..])).collect();
        have.sort_unstable_by_key(|(i, _)| *i);
        have.truncate(k);
        let found = matrix::data(code, &have, &missing, unit)?;
        for (i, b) in missing.into_iter().zip(found) {
            units[i] = Some(b.into());
        }
    }
    let all: Option<Vec<Bytes>> = units.into_iter().collect();
    all.ok_or_else(wrong)
}

/// Compute unit `wanted` of a stripe from `have`, which holds at least `data`
/// other units with their shard numbers.
pub fn restore(code: Code, have: &[(usize, Bytes)], wanted: usize) -> Result<Bytes, ErasureError> {
    let k = usize::from(code.data);
    let unit = have.first().map_or(0, |(_, b)| b.len());
    let mut data = data_units(code, have)?;
    if wanted < k {
        return Ok(data.swap_remove(wanted));
    }
    let data: Vec<&[u8]> = data.iter().map(|b| &b[..]).collect();
    matrix::parity(code, &data, wanted - k, unit).map(Bytes::from)
}

/// Digest of an erasure-coded chunk: BLAKE3 over number and digest of every
/// shard that was durable when the chunk was published. The bytes themselves
/// are covered by the digests of the shards, so they are not hashed twice.
#[must_use]
pub fn shards_digest(shards: &[Option<Shard>]) -> Checksum {
    let mut h = blake3::Hasher::new();
    for (i, s) in shards.iter().enumerate() {
        if let Some(s) = s {
            h.update(&(i as u64).to_le_bytes());
            h.update(&s.digest.digest);
        }
    }
    Checksum {
        algorithm: ChecksumAlgorithm::Blake3,
        digest: h.finalize().as_bytes().to_vec(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn shards(code: Code, chunk: &Bytes) -> Vec<Vec<u8>> {
        let mut e = Encoder::new(code);
        let mut out = vec![Vec::new(); code.width()];
        for from in (0..chunk.len()).step_by(STRIPE as usize) {
            let to = (from + STRIPE as usize).min(chunk.len());
            for (s, u) in out
                .iter_mut()
                .zip(e.encode(&chunk.slice(from..to)).unwrap())
            {
                s.extend_from_slice(&u);
            }
        }
        out
    }

    fn sample(len: usize) -> Bytes {
        let mut b = vec![0; len];
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        for c in b.chunks_mut(8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
        }
        b.into()
    }

    const CODES: [Code; 3] = [
        Code { data: 2, parity: 1 },
        Code { data: 2, parity: 2 },
        Code { data: 4, parity: 2 },
    ];

    #[test]
    fn every_byte_is_where_it_should_be() {
        let mib = STRIPE as usize;
        for code in CODES {
            for len in [1, 2, 3, 5, 4097, mib - 1, mib, mib + 1, 2 * mib + 77_777] {
                let chunk = sample(len);
                let s = shards(code, &chunk);
                let want = shard_len(len as u64, code.data) as usize;
                assert!(s.iter().all(|s| s.len() == want), "{code:?} {len}");
                let mut read = Vec::new();
                while read.len() < len {
                    let p = code.find(len as u64, read.len() as u64);
                    assert!(p.len > 0 && p.shard < usize::from(code.data));
                    read.extend_from_slice(&s[p.shard][p.at as usize..(p.at + p.len) as usize]);
                }
                assert!(read == chunk, "{code:?} {len}");
            }
        }
    }

    /// The parity on the disks is that of the library.
    #[test]
    fn both_ways_to_compute_parity_agree() {
        for code in CODES {
            for unit in [2, 30, 64, 66, 8192, 8194, 100_000] {
                let k = usize::from(code.data);
                let all = sample(unit * k);
                let data: Vec<Bytes> = (0..k)
                    .map(|i| all.slice(i * unit..(i + 1) * unit))
                    .collect();
                let theirs = Encoder::new(code).parity(unit, &data).unwrap();
                let data: Vec<&[u8]> = data.iter().map(|b| &b[..]).collect();
                for (i, p) in theirs.iter().enumerate() {
                    let ours = matrix::parity(code, &data, i, unit).unwrap();
                    assert!(ours[..] == p[..], "{code:?} {unit} {i}");
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        /// Any `data` shards give back every other one.
        #[test]
        fn losses_are_restored(c in 0usize..3, len in 1usize..2_500_000, order in any::<u64>()) {
            let code = CODES[c];
            let chunk = sample(len);
            let s = shards(code, &chunk);
            let mut ids: Vec<usize> = (0..code.width()).collect();
            ids.sort_by_key(|i| (order.rotate_left(*i as u32 * 9)).wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let (keep, lost) = ids.split_at(usize::from(code.data));
            for offset in (0..len as u64).step_by(STRIPE as usize) {
                let st = code.stripe(len as u64, offset);
                let range = st.at as usize..(st.at + st.unit) as usize;
                let have: Vec<_> = keep
                    .iter()
                    .map(|i| (*i, Bytes::copy_from_slice(&s[*i][range.clone()])))
                    .collect();
                for l in lost {
                    let got = restore(code, &have, *l).unwrap();
                    prop_assert!(got == s[*l][range.clone()]);
                }
            }
        }
    }
}
