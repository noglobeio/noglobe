//! Encryption of objects on disk (SSE-S3, ADR-019).
//!
//! Every encrypted object has a random 256-bit key, stored with its metadata
//! under the master key and bound to the object id. The payload of each part
//! is encrypted under a key derived from it and from the id of the part's
//! first chunk, which is random too: replacing a part never uses a key twice.
//!
//! A payload is a sequence of frames of [`FRAME`] bytes, the last one may be
//! shorter, each followed by its tag (AES-256-GCM). The nonce is the number of
//! the frame, and marks the last one, so frames can neither be exchanged nor
//! left out unnoticed.
//!
//! What is stored, and what digests, copies and shards are made of, is the
//! ciphertext. Repair therefore needs no key.

use std::collections::{BTreeMap, VecDeque};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::hkdf;
use bytes::Bytes;
use noglobe_core::checksum::Checksum;
use noglobe_core::id::{ChunkId, ObjectId};
use noglobe_core::manifest::{
    CUSTOMER_KEY, FRAME, ObjectData, SEALED_KEY, TAG, plain_len, sealed_len,
};
use noglobe_disk::pool::Pooled;
use noglobe_iam::secret::{self, MasterKey};
use noglobe_s3::{Code, S3Error};
use zeroize::Zeroizing;

use crate::objects::internal;

const PURPOSE: &str = "object-key";
const CUSTOMER_PURPOSE: &str = "object-key-customer";
const ETAG: &str = "noglobe 2026 etag of an object with a customer key";
const INFO: &[u8] = b"noglobe object payload v1";

/// A key that the client sends with every request (SSE-C). It is used for
/// this request only and never stored.
#[derive(Clone)]
pub struct CustomerKey {
    pub key: Zeroizing<[u8; 32]>,
    /// In base64, as the client sent it.
    pub md5: String,
}

impl std::fmt::Debug for CustomerKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CustomerKey")
    }
}

impl CustomerKey {
    fn master(&self) -> MasterKey {
        MasterKey::from_bytes(0, *self.key)
    }
}

/// The key of one object.
#[derive(Clone)]
pub struct DataKey {
    key: Zeroizing<[u8; 32]>,
    /// Is it sealed with a key of the client?
    customer: bool,
}

impl std::fmt::Debug for DataKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DataKey")
    }
}

impl DataKey {
    /// A new key for `object`, recorded in its `headers`.
    pub fn create(
        keys: &[MasterKey],
        customer: Option<&CustomerKey>,
        object: ObjectId,
        headers: &mut BTreeMap<String, String>,
    ) -> Result<(), S3Error> {
        let key = Zeroizing::new(noglobe_iam::token::random_bytes::<32>());
        let sealed = if let Some(c) = customer {
            headers.insert(CUSTOMER_KEY.into(), c.md5.clone());
            secret::seal(&c.master(), CUSTOMER_PURPOSE, object.as_bytes(), &*key)
        } else {
            let master = keys.last().ok_or_else(|| internal("no master key"))?;
            secret::seal(master, PURPOSE, object.as_bytes(), &*key)
        };
        headers.insert(SEALED_KEY.into(), data_encoding::BASE64.encode(&sealed));
        Ok(())
    }

    /// The key in `headers`, if the object is encrypted.
    pub fn of(
        keys: &[MasterKey],
        customer: Option<&CustomerKey>,
        object: ObjectId,
        headers: &BTreeMap<String, String>,
    ) -> Result<Option<Self>, S3Error> {
        let refuse = |m: &str| Err(S3Error::new(Code::InvalidRequest, m));
        let own = headers.contains_key(CUSTOMER_KEY);
        if !own && customer.is_some() {
            return refuse("the object is not encrypted with a key of the client");
        }
        let Some(sealed) = headers.get(SEALED_KEY) else {
            return Ok(None);
        };
        let sealed = data_encoding::BASE64
            .decode(sealed.as_bytes())
            .map_err(internal)?;
        let key = match customer {
            Some(c) => {
                let keys = [c.master()];
                let key = secret::open(&keys, CUSTOMER_PURPOSE, object.as_bytes(), &sealed);
                key.map_err(|_| {
                    S3Error::new(Code::AccessDenied, "this is not the key of the object")
                })?
            }
            None if own => {
                return refuse(
                    "the object is encrypted with a key of the client, which must be sent along",
                );
            }
            None => secret::open(keys, PURPOSE, object.as_bytes(), &sealed)
                .map_err(|e| internal(format!("object key: {e}")))?,
        };
        let key = Zeroizing::new(key);
        let key = <[u8; 32]>::try_from(key.as_slice()).map_err(internal)?;
        Ok(Some(Self {
            key: Zeroizing::new(key),
            customer: own,
        }))
    }

    /// What becomes the ETag. The MD5 of the content would let anybody who
    /// reads the metadata check a guess of what the client wants to hide.
    pub fn etag(&self, md5: Checksum) -> Checksum {
        if !self.customer {
            return md5;
        }
        let key = Zeroizing::new(blake3::derive_key(ETAG, &*self.key));
        let hash = blake3::keyed_hash(&key, &md5.digest);
        Checksum {
            digest: hash.as_bytes()[..md5.digest.len()].to_vec(),
            ..md5
        }
    }

    /// Key of the part whose first chunk is `chunk`.
    fn derive(&self, chunk: ChunkId) -> Result<LessSafeKey, S3Error> {
        let bad = |_| internal("cannot derive a key");
        let salt = hkdf::Salt::new(hkdf::HKDF_SHA384, chunk.as_bytes());
        let secret = salt.extract(&*self.key);
        let okm = secret.expand(&[INFO], &AES_256_GCM).map_err(bad)?;
        Ok(LessSafeKey::new(UnboundKey::from(okm)))
    }
}

fn nonce(frame: u64, last: bool) -> Nonce {
    let mut n = [0; 12];
    n[0] = u8::from(last);
    n[4..].copy_from_slice(&frame.to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

/// Encrypts the payload of one part.
#[derive(Debug)]
pub struct Sealer {
    key: LessSafeKey,
    next: u64,
    frames: u64,
}

impl Sealer {
    /// For a payload of exactly `len` bytes whose first chunk is `chunk`.
    pub fn new(key: &DataKey, chunk: ChunkId, len: u64) -> Result<Self, S3Error> {
        Ok(Self {
            key: key.derive(chunk)?,
            next: 0,
            frames: len.div_ceil(FRAME),
        })
    }

    /// Encrypt the next bytes: whole frames, except at the end.
    pub fn seal(&mut self, plain: &[u8]) -> Result<Bytes, S3Error> {
        let frame = usize::try_from(FRAME).map_err(internal)?;
        let size = usize::try_from(sealed_len(plain.len() as u64)).map_err(internal)?;
        let mut out = Pooled::with_capacity(size);
        for f in plain.chunks(frame) {
            let last = self.next + 1 == self.frames;
            if self.next >= self.frames || (f.len() < frame && !last) {
                return Err(internal("the payload has not the announced length"));
            }
            let at = out.len();
            out.extend_from_slice(f);
            let tag = self.key.seal_in_place_separate_tag(
                nonce(self.next, last),
                Aad::empty(),
                &mut out[at..],
            );
            out.extend_from_slice(tag.map_err(|_| internal("encryption failed"))?.as_ref());
            self.next += 1;
        }
        Ok(out.into_bytes())
    }
}

/// Frames of one part that are to be read.
struct Span {
    key: LessSafeKey,
    next: u64,
    end: u64,
    /// In the whole part.
    frames: u64,
    /// Stored length of the last frame of the part.
    tail: usize,
}

/// Decrypts a range of an object.
pub struct Opener {
    spans: VecDeque<Span>,
    /// The beginning of a frame whose rest has not arrived.
    carry: Vec<u8>,
    /// Bytes of the first frame that were not asked for.
    skip: usize,
    remaining: u64,
}

impl std::fmt::Debug for Opener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Opener({} bytes left)", self.remaining)
    }
}

impl Opener {
    /// For bytes `start..start + len` of the object. Also returns the range of
    /// stored bytes to feed to [`Self::open`].
    pub fn new(
        key: &DataKey,
        data: &ObjectData,
        start: u64,
        len: u64,
    ) -> Result<(Self, u64, u64), S3Error> {
        let end = start + len;
        let mut spans = VecDeque::new();
        // Where the current part begins, in the object and as stored.
        let (mut base, mut stored) = (0, 0);
        let (mut skip, mut from, mut to) = (0, None, 0);
        for p in &data.manifest.parts {
            let plain = plain_len(p.size);
            let (a, b) = (start.max(base), end.min(base + plain));
            if a < b {
                let first = p
                    .chunks
                    .first()
                    .ok_or_else(|| internal("a part is empty"))?;
                let (next, stop) = ((a - base) / FRAME, (b - base).div_ceil(FRAME));
                if from.is_none() {
                    from = Some(stored + next * (FRAME + TAG));
                    skip = usize::try_from((a - base) % FRAME).map_err(internal)?;
                }
                to = stored + p.size.min(stop * (FRAME + TAG));
                let frames = plain.div_ceil(FRAME);
                let tail = p.size - (frames - 1) * (FRAME + TAG);
                spans.push_back(Span {
                    key: key.derive(first.chunk_id)?,
                    next,
                    end: stop,
                    frames,
                    tail: usize::try_from(tail).map_err(internal)?,
                });
            }
            base += plain;
            stored += p.size;
        }
        let from = from.unwrap_or(to);
        let me = Self {
            spans,
            carry: Vec::new(),
            skip,
            remaining: len,
        };
        Ok((me, from, to - from))
    }

    /// Decrypt the next stored bytes. The result may be empty, when a frame is
    /// still incomplete.
    pub fn open(&mut self, mut input: &[u8]) -> Result<Bytes, S3Error> {
        let full = usize::try_from(FRAME + TAG).map_err(internal)?;
        let tag = usize::try_from(TAG).map_err(internal)?;
        let mut out = Pooled::with_capacity(self.carry.len() + input.len());
        while !input.is_empty() {
            let s = self
                .spans
                .front_mut()
                .ok_or_else(|| internal("more was stored than expected"))?;
            let last = s.next + 1 == s.frames;
            let need = if last { s.tail } else { full };
            let missing = need - self.carry.len();
            if input.len() < missing {
                self.carry.extend_from_slice(input);
                break;
            }
            let (now, rest) = input.split_at(missing);
            input = rest;
            let frame = if self.carry.is_empty() {
                now
            } else {
                self.carry.extend_from_slice(now);
                &self.carry
            };
            let (text, seal) = frame.split_at(need - tag);
            let at = out.len();
            out.resize(at + text.len(), 0);
            let n = nonce(s.next, last);
            s.key
                .open_separate_gather(n, Aad::empty(), text, seal, &mut out[at..])
                .map_err(|_| internal("an encrypted object is damaged"))?;
            self.carry.clear();
            s.next += 1;
            if s.next == s.end {
                self.spans.pop_front();
            }
        }
        let skip = self.skip.min(out.len());
        self.skip -= skip;
        let most = usize::try_from(self.remaining).unwrap_or(usize::MAX);
        let end = out.len().min(skip.saturating_add(most));
        self.remaining -= (end - skip) as u64;
        Ok(out.into_bytes().slice(skip..end))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
    use noglobe_core::manifest::{
        ChunkLayout, ChunkRef, MANIFEST_FORMAT_VERSION, ObjectManifest, PartManifest,
    };
    use noglobe_core::policy::DurabilityPolicy;
    use proptest::prelude::*;

    /// An object of parts with these lengths: its data, and what is stored.
    fn object(lens: &[usize]) -> (DataKey, ObjectData, Vec<u8>, Vec<u8>) {
        let keys = [MasterKey::generate(1)];
        let object_id = ObjectId::generate();
        let mut headers = BTreeMap::new();
        DataKey::create(&keys, None, object_id, &mut headers).unwrap();
        let key = DataKey::of(&keys, None, object_id, &headers)
            .unwrap()
            .unwrap();
        let (mut plain, mut stored, mut parts) = (Vec::new(), Vec::new(), Vec::new());
        let sum = |a, n| Checksum::new(a, vec![0; n]).unwrap();
        for (i, len) in lens.iter().enumerate() {
            let data: Vec<u8> = (0..*len).map(|n| (n * 31 + i) as u8).collect();
            let chunk_id = ChunkId::generate();
            let mut sealer = Sealer::new(&key, chunk_id, *len as u64).unwrap();
            let mut size = 0;
            for batch in data.chunks(1 << 20) {
                let s = sealer.seal(batch).unwrap();
                size += s.len() as u64;
                stored.extend_from_slice(&s);
            }
            assert_eq!(size, sealed_len(*len as u64));
            assert_eq!(plain_len(size), *len as u64);
            plain.extend(data);
            parts.push(PartManifest {
                part_number: u32::try_from(i).unwrap() + 1,
                size,
                md5: sum(ChecksumAlgorithm::Md5, 16),
                chunks: vec![ChunkRef {
                    chunk_id,
                    offset: 0,
                    len: size,
                    digest: sum(ChecksumAlgorithm::Blake3, 32),
                    layout: ChunkLayout::Replicated { replicas: vec![] },
                }],
            });
        }
        let data = ObjectData {
            etag: String::new(),
            content_type: None,
            user_metadata: BTreeMap::new(),
            headers,
            checksums: Vec::new(),
            manifest: ObjectManifest {
                format_version: MANIFEST_FORMAT_VERSION,
                object_id,
                size: stored.len() as u64,
                policy: DurabilityPolicy::SINGLE_COPY,
                parts,
            },
        };
        assert_eq!(data.size(), plain.len() as u64);
        (key, data, plain, stored)
    }

    fn read(
        (key, data, _, stored): &(DataKey, ObjectData, Vec<u8>, Vec<u8>),
        range: std::ops::Range<usize>,
        step: usize,
    ) -> Result<Vec<u8>, S3Error> {
        let (start, len) = (range.start as u64, range.len() as u64);
        let (mut o, from, n) = Opener::new(key, data, start, len)?;
        let from = usize::try_from(from).unwrap();
        let stored = &stored[from..from + usize::try_from(n).unwrap()];
        let mut out = Vec::new();
        for piece in stored.chunks(step) {
            out.extend_from_slice(&o.open(piece)?);
        }
        assert_eq!(o.remaining, 0);
        Ok(out)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        #[test]
        fn any_range_can_be_read(
            lens in prop::collection::vec(prop_oneof![1..200_000usize, Just(65_536), Just(131_072), Just(1_100_000)], 1..4),
            a in 0.0..1.0f64, b in 0.0..1.0f64,
            step in prop_oneof![1_000..70_000usize, Just(1usize << 20)],
        ) {
            let o = object(&lens);
            let at = |f: f64| (f * o.2.len() as f64) as usize;
            let (a, b) = (at(a).min(at(b)), at(a).max(at(b)));
            prop_assert!(read(&o, a..b, step).unwrap() == o.2[a..b]);
            prop_assert!(read(&o, 0..o.2.len(), step).unwrap() == o.2);
        }
    }

    #[test]
    fn changes_are_noticed() {
        let full = usize::try_from(FRAME + TAG).unwrap();
        let ok = object(&[200_000]);
        let all = 0..200_000;
        let with = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut o = object(&[200_000]);
            f(&mut o.3);
            read(&o, all.clone(), 1 << 20)
        };
        assert!(with(&|_| ()).is_ok());
        assert!(with(&|s| s[70_000] ^= 1).is_err());
        assert!(with(&|s| s[full - 1] ^= 1).is_err(), "a tag");
        // Two frames exchanged.
        let swap = |s: &mut Vec<u8>| {
            let (a, b) = s.split_at_mut(full);
            a.swap_with_slice(&mut b[..full]);
        };
        assert!(with(&swap).is_err());
        // An object that claims to end after its second frame.
        let mut cut = object(&[200_000]);
        cut.3.truncate(2 * full);
        cut.1.manifest.parts[0].size = 2 * full as u64;
        let len = usize::try_from(2 * FRAME).unwrap();
        assert!(read(&cut, 0..len, 1 << 20).is_err());
        // The key of another object.
        let mut other = object(&[200_000]);
        other.3 = ok.3.clone();
        assert!(read(&other, all, 1 << 20).is_err());
        let keys = [MasterKey::generate(1)];
        let mut h = BTreeMap::new();
        DataKey::create(&keys, None, ObjectId::generate(), &mut h).unwrap();
        assert!(DataKey::of(&keys, None, ObjectId::generate(), &h).is_err());
    }

    #[test]
    fn the_length_is_fixed() {
        let keys = [MasterKey::generate(1)];
        let id = ObjectId::generate();
        let mut h = BTreeMap::new();
        DataKey::create(&keys, None, id, &mut h).unwrap();
        let key = DataKey::of(&keys, None, id, &h).unwrap().unwrap();
        let mut s = Sealer::new(&key, ChunkId::generate(), 100_000).unwrap();
        assert!(s.seal(&[0; 1000]).is_err(), "a short frame in the middle");
        let mut s = Sealer::new(&key, ChunkId::generate(), 10).unwrap();
        s.seal(&[0; 10]).unwrap();
        assert!(s.seal(&[0; 10]).is_err(), "more than announced");
    }
}
