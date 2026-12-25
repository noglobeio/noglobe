//! MD5 of several payloads at once.
//!
//! S3 demands an MD5 of everything that is uploaded (the ETag). Each step of
//! MD5 depends on the one before it, so a single payload cannot be computed
//! faster; it used to be half of the work of an upload. Independent payloads
//! can share the registers of a CPU instead: four take little more time than
//! one. The loops below are written so that the compiler turns them into
//! vector instructions; there is no `unsafe` and nothing specific to a CPU.
//!
//! Not used for security anywhere (security.md §10).

use bytes::Bytes;

/// Payloads computed side by side; the number of `u32` in a vector register.
pub const LANES: usize = 4;
const BLOCK: usize = 64;
type Vector = [u32; LANES];

/// An MD5 computation in progress.
#[derive(Debug, Clone)]
pub struct Md5 {
    state: [u32; 4],
    len: u64,
    /// The first `len % 64` bytes are waiting for a complete block.
    tail: [u8; BLOCK],
}

impl Default for Md5 {
    fn default() -> Self {
        Self {
            state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476],
            len: 0,
            tail: [0; BLOCK],
        }
    }
}

impl Md5 {
    fn waiting(&self) -> usize {
        usize::try_from(self.len % BLOCK as u64).unwrap_or(0)
    }

    /// Complete a started block from `data`; returns whether it is complete.
    fn fill(&mut self, data: &mut &[u8]) -> bool {
        let have = self.waiting();
        let n = data.len().min(BLOCK - have);
        self.tail[have..have + n].copy_from_slice(&data[..n]);
        self.len += n as u64;
        *data = &data[n..];
        have + n == BLOCK
    }

    pub fn update(&mut self, mut data: &[u8]) {
        if self.waiting() > 0 {
            if !self.fill(&mut data) {
                return;
            }
            md5::block_api::compress(&mut self.state, &[self.tail]);
        }
        let (blocks, _) = data.as_chunks::<BLOCK>();
        md5::block_api::compress(&mut self.state, blocks);
        let whole = blocks.len() * BLOCK;
        self.len += whole as u64;
        self.fill(&mut &data[whole..]);
    }

    #[must_use]
    pub fn finish(mut self) -> [u8; 16] {
        let bits = self.len.wrapping_mul(8);
        let have = self.waiting();
        let mut end = [0; 2 * BLOCK];
        end[0] = 0x80;
        let zeros = if have < 56 { 56 - have } else { 120 - have };
        end[zeros..zeros + 8].copy_from_slice(&bits.to_le_bytes());
        self.update(&end[..zeros + 8]);
        let mut out = [0; 16];
        for (o, w) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *o = w.to_le_bytes();
        }
        out
    }
}

/// Data to be added to a computation.
#[derive(Debug)]
pub struct Work {
    pub md5: Md5,
    pub data: Vec<Bytes>,
}

/// Where a lane is in its data.
struct Lane<'a> {
    md5: &'a mut Md5,
    data: std::slice::Iter<'a, Bytes>,
    now: &'a [u8],
}

impl Lane<'_> {
    /// Go on until whole blocks are at hand; false at the end of the data.
    fn ready(&mut self) -> bool {
        loop {
            if self.md5.waiting() > 0 && !self.now.is_empty() {
                if self.md5.fill(&mut self.now) {
                    md5::block_api::compress(&mut self.md5.state, &[self.md5.tail]);
                }
            } else if self.now.len() >= BLOCK {
                return true;
            } else if !self.now.is_empty() {
                self.md5.fill(&mut self.now);
            } else if let Some(next) = self.data.next() {
                self.now = next;
            } else {
                return false;
            }
        }
    }
}

/// Add the data of every item to its computation.
pub fn update_all(work: &mut [Work]) {
    let mut waiting = work.iter_mut().map(|w| Lane {
        md5: &mut w.md5,
        data: w.data.iter(),
        now: &[],
    });
    let mut lanes: Vec<Lane> = Vec::with_capacity(LANES);
    loop {
        lanes.retain_mut(Lane::ready);
        while lanes.len() < LANES
            && let Some(mut l) = waiting.next()
        {
            if l.ready() {
                lanes.push(l);
            }
        }
        match &mut lanes[..] {
            [] => return,
            [l] => {
                let (blocks, rest) = l.now.as_chunks::<BLOCK>();
                md5::block_api::compress(&mut l.md5.state, blocks);
                l.md5.len += (blocks.len() * BLOCK) as u64;
                l.now = rest;
            }
            some => {
                let n = some.iter().map(|l| l.now.len() / BLOCK).min().unwrap_or(0);
                // Unused lanes repeat the first one; their result is dropped.
                let data = std::array::from_fn(|i| {
                    some.get(i).unwrap_or(&some[0]).now[..n * BLOCK]
                        .as_chunks()
                        .0
                });
                let mut states = std::array::from_fn(|i| some.get(i).unwrap_or(&some[0]).md5.state);
                compress(&mut states, data);
                for (l, state) in some.iter_mut().zip(states) {
                    l.md5.state = state;
                    l.md5.len += (n * BLOCK) as u64;
                    l.now = &l.now[n * BLOCK..];
                }
            }
        }
    }
}

/// `floor(2^32 * abs(sin(i + 1)))` (RFC 1321).
#[rustfmt::skip]
const K: [u32; 64] = [
    0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee, 0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
    0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be, 0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
    0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa, 0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
    0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed, 0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
    0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c, 0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
    0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05, 0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
    0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039, 0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
    0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1, 0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
];

#[inline(always)]
fn step<const S: u32>(
    f: impl Fn(u32, u32, u32) -> u32,
    a: &mut Vector,
    [b, c, d]: [&Vector; 3],
    m: &Vector,
    k: u32,
) {
    for l in 0..LANES {
        a[l] = a[l]
            .wrapping_add(f(b[l], c[l], d[l]))
            .wrapping_add(m[l])
            .wrapping_add(k);
    }
    for l in 0..LANES {
        a[l] = a[l].rotate_left(S).wrapping_add(b[l]);
    }
}

#[allow(clippy::needless_range_loop)] // plain loops are what gets vectorized
fn compress(states: &mut [[u32; 4]; LANES], data: [&[[u8; BLOCK]]; LANES]) {
    let column = |i: usize| -> Vector { std::array::from_fn(|l| states[l][i]) };
    let (mut a, mut b, mut c, mut d) = (column(0), column(1), column(2), column(3));
    let blocks = data.iter().map(|d| d.len()).min().unwrap_or(0);
    for block in 0..blocks {
        let mut m = [[0; LANES]; 16];
        for l in 0..LANES {
            let words = data[l][block].as_chunks::<4>().0;
            for i in 0..16 {
                m[i][l] = u32::from_le_bytes(words[i]);
            }
        }
        let before = (a, b, c, d);
        macro_rules! round {
            ($from:literal, $f:expr, $word:expr, $s1:literal $s2:literal $s3:literal $s4:literal) => {
                for i in ($from..$from + 16).step_by(4) {
                    let word = $word;
                    step::<$s1>($f, &mut a, [&b, &c, &d], &m[word(i)], K[i]);
                    step::<$s2>($f, &mut d, [&a, &b, &c], &m[word(i + 1)], K[i + 1]);
                    step::<$s3>($f, &mut c, [&d, &a, &b], &m[word(i + 2)], K[i + 2]);
                    step::<$s4>($f, &mut b, [&c, &d, &a], &m[word(i + 3)], K[i + 3]);
                }
            };
        }
        round!(0, |x, y, z| z ^ (x & (y ^ z)), |i: usize| i, 7 12 17 22);
        round!(16, |x, y, z| y ^ (z & (x ^ y)), |i: usize| (5 * i + 1) % 16, 5 9 14 20);
        round!(32, |x, y, z| x ^ y ^ z, |i: usize| (3 * i + 5) % 16, 4 11 16 23);
        round!(48, |x, y, z| y ^ (x | !z), |i: usize| (7 * i) % 16, 6 10 15 21);
        for l in 0..LANES {
            a[l] = a[l].wrapping_add(before.0[l]);
            b[l] = b[l].wrapping_add(before.1[l]);
            c[l] = c[l].wrapping_add(before.2[l]);
            d[l] = d[l].wrapping_add(before.3[l]);
        }
    }
    for l in 0..LANES {
        states[l] = [a[l], b[l], c[l], d[l]];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use md5::Digest;
    use proptest::prelude::*;

    fn reference(d: &[u8]) -> [u8; 16] {
        md5::Md5::digest(d).into()
    }

    #[test]
    fn every_length_around_the_block_size() {
        let data: Vec<u8> = (0..300u32).map(|i| (i * 7 % 251) as u8).collect();
        for n in 0..data.len() {
            let mut h = Md5::default();
            h.update(&data[..n / 3]);
            h.update(&data[n / 3..n]);
            assert_eq!(h.finish(), reference(&data[..n]), "{n}");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(400))]

        /// Any number of payloads, cut into pieces anywhere, added in rounds.
        #[test]
        fn same_as_the_reference(
            payloads in prop::collection::vec(
                prop::collection::vec(prop::collection::vec(any::<u8>(), 0..700), 0..6),
                0..11,
            ),
        ) {
            let mut work: Vec<Work> = payloads
                .iter()
                .map(|_| Work { md5: Md5::default(), data: Vec::new() })
                .collect();
            for half in 0..2 {
                for (w, p) in work.iter_mut().zip(&payloads) {
                    let (a, b) = p.split_at(p.len() / 2);
                    let part = if half == 0 { a } else { b };
                    w.data = part.iter().cloned().map(Bytes::from).collect();
                }
                update_all(&mut work);
            }
            for (w, p) in work.into_iter().zip(&payloads) {
                prop_assert_eq!(w.md5.finish(), reference(&p.concat()));
            }
        }
    }
}
