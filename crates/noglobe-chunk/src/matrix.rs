//! Erasure coding by plain matrix multiplication.
//!
//! The library's algorithm is made for many shards. For a few, multiplying each
//! source by a constant and adding the products takes a fraction of the time when
//! something is missing. (Computing all parity at once is faster with the library.)
//! The constants are derived from the library's own results, so both compute the
//! same bytes.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

use reed_solomon_simd::ReedSolomonEncoder;
use reed_solomon_simd::engine::{DefaultEngine, Engine, GF_MODULUS, tables};

use crate::erasure::{Code, ErasureError};

/// Bytes of a unit that are computed at a time, to stay in the fastest cache.
const BLOCK: usize = 8 * 1024;

/// An element of GF(2^16), as the library represents it.
type Element = u16;

fn log(a: Element) -> u32 {
    u32::from(tables::get_exp_log().log[usize::from(a)])
}

fn exp(l: u32) -> Element {
    tables::get_exp_log().exp[(l % u32::from(GF_MODULUS)) as usize]
}

fn mul(a: Element, b: Element) -> Element {
    if a == 0 || b == 0 {
        0
    } else {
        exp(log(a) + log(b))
    }
}

fn inverse(a: Element) -> Element {
    exp(u32::from(GF_MODULUS) - log(a) % u32::from(GF_MODULUS))
}

/// How every shard follows from the data: `rows[shard][data unit]`.
type Rows = Arc<Vec<Vec<Element>>>;

fn rows(code: Code) -> Result<Rows, ErasureError> {
    static KNOWN: LazyLock<RwLock<HashMap<Code, Rows>>> = LazyLock::new(RwLock::default);
    if let Some(r) = KNOWN.read().ok().and_then(|k| k.get(&code).cloned()) {
        return Ok(r);
    }
    let (k, m) = (usize::from(code.data), usize::from(code.parity));
    let one = exp(0);
    let mut rows = vec![vec![0; k]; k + m];
    let mut rs = ReedSolomonEncoder::new(k, m, 64)?;
    for i in 0..k {
        rows[i][i] = one;
        for j in 0..k {
            // An element is in bytes n and n + 32 of a group of 64.
            let mut unit = [0u8; 64];
            if i == j {
                [unit[0], unit[32]] = one.to_le_bytes();
            }
            rs.add_original_shard(unit)?;
        }
        for (p, unit) in rs.encode()?.recovery_iter().enumerate() {
            rows[k + p][i] = Element::from_le_bytes([unit[0], unit[32]]);
        }
    }
    let rows = Arc::new(rows);
    if let Ok(mut known) = KNOWN.write() {
        known.insert(code, rows.clone());
    }
    Ok(rows)
}

/// How the data follows from the shards `have`: `[data unit][position in have]`.
fn solve(rows: &[Vec<Element>], have: &[usize]) -> Option<Vec<Vec<Element>>> {
    let k = have.len();
    let mut left: Vec<Vec<Element>> = have
        .iter()
        .map(|s| rows.get(*s).cloned())
        .collect::<Option<_>>()?;
    let mut right: Vec<Vec<Element>> = (0..k)
        .map(|i| (0..k).map(|j| if i == j { exp(0) } else { 0 }).collect())
        .collect();
    for c in 0..k {
        let pivot = (c..k).find(|r| left[*r][c] != 0)?;
        left.swap(c, pivot);
        right.swap(c, pivot);
        let by = inverse(left[c][c]);
        for m in [&mut left, &mut right] {
            m[c].iter_mut().for_each(|e| *e = mul(*e, by));
        }
        for r in (0..k).filter(|r| *r != c) {
            let by = left[r][c];
            for m in [&mut left, &mut right] {
                for j in 0..k {
                    let add = mul(m[c][j], by);
                    m[r][j] ^= add;
                }
            }
        }
    }
    Some(right)
}

/// The sum of `sources`, each multiplied by its factor.
fn combine(factors: &[Element], sources: &[&[u8]], unit: usize) -> Vec<u8> {
    let engine = DefaultEngine::new();
    let used: Vec<_> = factors
        .iter()
        .zip(sources)
        .filter(|(f, _)| **f != 0)
        .collect();
    let mut out = Vec::with_capacity(unit);
    let mut product = [[0u8; 64]; BLOCK / 64];
    let whole = unit - unit % 64;
    let mut at = 0;
    while at < whole {
        let len = BLOCK.min(whole - at);
        for (i, (f, s)) in used.iter().enumerate() {
            let product = &mut product[..len / 64];
            product.as_flattened_mut().copy_from_slice(&s[at..at + len]);
            if **f != exp(0) {
                engine.mul(product, tables::get_exp_log().log[usize::from(**f)]);
            }
            add(&mut out, at, i == 0, product.as_flattened());
        }
        at += len;
    }
    // The rest has its halves next to each other.
    let half = (unit - whole) / 2;
    if half > 0 {
        for (i, (f, s)) in used.iter().enumerate() {
            let mut last = [[0u8; 64]];
            last[0][..half].copy_from_slice(&s[whole..whole + half]);
            last[0][32..32 + half].copy_from_slice(&s[whole + half..]);
            engine.mul(&mut last, tables::get_exp_log().log[usize::from(**f)]);
            last[0].copy_within(32..32 + half, half);
            add(&mut out, whole, i == 0, &last[0][..2 * half]);
        }
    }
    out.resize(unit, 0);
    out
}

fn add(out: &mut Vec<u8>, at: usize, first: bool, product: &[u8]) {
    if first {
        out.extend_from_slice(product);
    } else {
        out[at..].iter_mut().zip(product).for_each(|(o, p)| *o ^= p);
    }
}

/// Parity unit `wanted` for the data units `data`.
pub fn parity(
    code: Code,
    data: &[&[u8]],
    wanted: usize,
    unit: usize,
) -> Result<Vec<u8>, ErasureError> {
    let rows = rows(code)?;
    let row = rows.get(usize::from(code.data) + wanted);
    row.map(|f| combine(f, data, unit))
        .ok_or(ErasureError::Length(unit))
}

/// The data units `wanted`, from as many `have` as there are data units.
pub fn data(
    code: Code,
    have: &[(usize, &[u8])],
    wanted: &[usize],
    unit: usize,
) -> Result<Vec<Vec<u8>>, ErasureError> {
    let shards: Vec<usize> = have.iter().map(|(i, _)| *i).collect();
    let sources: Vec<&[u8]> = have.iter().map(|(_, b)| *b).collect();
    let rows = rows(code)?;
    let factors = solve(&rows, &shards).ok_or(ErasureError::Length(unit))?;
    let of = |w: &usize| factors.get(*w).map(|f| combine(f, &sources, unit));
    let units: Option<Vec<_>> = wanted.iter().map(of).collect();
    units.ok_or(ErasureError::Length(unit))
}
