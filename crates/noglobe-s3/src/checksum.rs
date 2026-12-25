//! Payload checksums. MD5 and SHA-1 exist here because the S3 protocol
//! mandates them (ETags, `x-amz-checksum-sha1`); neither is used for security.
//! Integrity inside Noglobe relies on CRC32C and BLAKE3 (security.md §10).

use data_encoding::BASE64;
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use sha2::Digest;

use crate::md5::Md5;
use crate::{Code, S3Error};

/// The algorithms selectable through `x-amz-checksum-*`.
pub const S3_ALGORITHMS: [ChecksumAlgorithm; 5] = [
    ChecksumAlgorithm::Crc32,
    ChecksumAlgorithm::Crc32c,
    ChecksumAlgorithm::Crc64Nvme,
    ChecksumAlgorithm::Sha1,
    ChecksumAlgorithm::Sha256,
];

/// `x-amz-checksum-…` header carrying this algorithm, if S3 defines one.
#[must_use]
pub fn header_name(a: ChecksumAlgorithm) -> Option<&'static str> {
    Some(match a {
        ChecksumAlgorithm::Crc32 => "x-amz-checksum-crc32",
        ChecksumAlgorithm::Crc32c => "x-amz-checksum-crc32c",
        ChecksumAlgorithm::Crc64Nvme => "x-amz-checksum-crc64nvme",
        ChecksumAlgorithm::Sha1 => "x-amz-checksum-sha1",
        ChecksumAlgorithm::Sha256 => "x-amz-checksum-sha256",
        ChecksumAlgorithm::Md5 | ChecksumAlgorithm::Blake3 => return None,
    })
}

/// Element name in XML documents (`ChecksumCRC32`, …).
#[must_use]
pub fn xml_name(a: ChecksumAlgorithm) -> Option<&'static str> {
    Some(match a {
        ChecksumAlgorithm::Crc32 => "ChecksumCRC32",
        ChecksumAlgorithm::Crc32c => "ChecksumCRC32C",
        ChecksumAlgorithm::Crc64Nvme => "ChecksumCRC64NVME",
        ChecksumAlgorithm::Sha1 => "ChecksumSHA1",
        ChecksumAlgorithm::Sha256 => "ChecksumSHA256",
        ChecksumAlgorithm::Md5 | ChecksumAlgorithm::Blake3 => return None,
    })
}

#[must_use]
pub fn from_header_name(name: &str) -> Option<ChecksumAlgorithm> {
    S3_ALGORITHMS
        .into_iter()
        .find(|a| header_name(*a).is_some_and(|n| n.eq_ignore_ascii_case(name)))
}

/// Parse a base64 digest of the right length.
pub fn parse_base64(a: ChecksumAlgorithm, v: &str) -> Result<Checksum, S3Error> {
    BASE64
        .decode(v.trim().as_bytes())
        .ok()
        .and_then(|d| Checksum::new(a, d).ok())
        .ok_or_else(|| Code::InvalidDigest.into())
}

#[must_use]
pub fn to_base64(c: &Checksum) -> String {
    BASE64.encode(&c.digest)
}

/// An incremental hasher for one algorithm.
#[derive(Debug, Clone)]
pub struct Hasher(Inner);

#[derive(Clone)]
enum Inner {
    Crc32(crc32fast::Hasher),
    Crc32c(u32),
    Crc64(Box<crc64fast_nvme::Digest>),
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
    Md5(Md5),
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("..")
    }
}

impl Hasher {
    /// `None` for algorithms that are not part of the S3 protocol.
    #[must_use]
    pub fn new(a: ChecksumAlgorithm) -> Option<Self> {
        Some(Self(match a {
            ChecksumAlgorithm::Crc32 => Inner::Crc32(crc32fast::Hasher::new()),
            ChecksumAlgorithm::Crc32c => Inner::Crc32c(0),
            ChecksumAlgorithm::Crc64Nvme => Inner::Crc64(Box::default()),
            ChecksumAlgorithm::Sha1 => Inner::Sha1(sha1::Sha1::new()),
            ChecksumAlgorithm::Sha256 => Inner::Sha256(sha2::Sha256::new()),
            ChecksumAlgorithm::Md5 => Inner::Md5(Md5::default()),
            ChecksumAlgorithm::Blake3 => return None,
        }))
    }

    #[must_use]
    pub fn md5() -> Self {
        Self(Inner::Md5(Md5::default()))
    }

    #[must_use]
    pub fn sha256() -> Self {
        Self(Inner::Sha256(sha2::Sha256::new()))
    }

    pub fn update(&mut self, data: &[u8]) {
        match &mut self.0 {
            Inner::Crc32(h) => h.update(data),
            Inner::Crc32c(c) => *c = crc32c::crc32c_append(*c, data),
            Inner::Crc64(h) => h.write(data),
            Inner::Sha1(h) => h.update(data),
            Inner::Sha256(h) => h.update(data),
            Inner::Md5(h) => h.update(data),
        }
    }

    #[must_use]
    pub fn finish(self) -> Checksum {
        use ChecksumAlgorithm as A;
        let (algorithm, digest) = match self.0 {
            Inner::Crc32(h) => (A::Crc32, h.finalize().to_be_bytes().to_vec()),
            Inner::Crc32c(c) => (A::Crc32c, c.to_be_bytes().to_vec()),
            Inner::Crc64(h) => (A::Crc64Nvme, h.sum64().to_be_bytes().to_vec()),
            Inner::Sha1(h) => (A::Sha1, h.finalize().to_vec()),
            Inner::Sha256(h) => (A::Sha256, h.finalize().to_vec()),
            Inner::Md5(h) => return md5_checksum(h),
        };
        Checksum { algorithm, digest }
    }
}

/// The finished MD5 as a checksum.
#[must_use]
pub fn md5_checksum(h: Md5) -> Checksum {
    Checksum {
        algorithm: ChecksumAlgorithm::Md5,
        digest: h.finish().to_vec(),
    }
}

/// ETag of a multipart object: MD5 over the parts' MD5 digests, `-count`.
#[must_use]
pub fn multipart_etag<'a>(parts: impl IntoIterator<Item = &'a Checksum>) -> String {
    let (mut h, mut n) = (Hasher::md5(), 0usize);
    for p in parts {
        h.update(&p.digest);
        n += 1;
    }
    format!(
        "\"{}-{n}\"",
        data_encoding::HEXLOWER.encode(&h.finish().digest)
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Published check values for the input "123456789".
    #[test]
    fn known_answers() {
        for (a, hex) in [
            (ChecksumAlgorithm::Crc32, "cbf43926"),
            (ChecksumAlgorithm::Crc32c, "e3069283"),
            (ChecksumAlgorithm::Crc64Nvme, "ae8b14860a799888"),
            (ChecksumAlgorithm::Md5, "25f9e794323b453885f5181f1b624d0b"),
            (
                ChecksumAlgorithm::Sha1,
                "f7c3bc1d808e04732adf679965ccc34ca7ae3441",
            ),
            (
                ChecksumAlgorithm::Sha256,
                "15e2b0d3c33891ebb0f1ef609ec419420c20e320ce94c65fbc8c3312448eb225",
            ),
        ] {
            let mut h = Hasher::new(a).unwrap();
            h.update(b"12345");
            h.update(b"6789");
            let c = h.finish();
            assert_eq!(data_encoding::HEXLOWER.encode(&c.digest), hex, "{a:?}");
            if header_name(a).is_some() {
                assert_eq!(parse_base64(a, &to_base64(&c)).unwrap(), c);
            }
        }
    }

    #[test]
    fn bad_values_are_refused() {
        for v in ["", "!!!!", "AAAA", "AAAAAAAAAAA="] {
            let e = parse_base64(ChecksumAlgorithm::Crc32, v).unwrap_err();
            assert_eq!(e.code, Code::InvalidDigest);
        }
        assert_eq!(
            from_header_name("X-Amz-Checksum-Sha256"),
            Some(ChecksumAlgorithm::Sha256)
        );
        assert_eq!(from_header_name("x-amz-checksum-type"), None);
    }
}
