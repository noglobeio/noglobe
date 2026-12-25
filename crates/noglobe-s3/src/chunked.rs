//! Decoder for `aws-chunked` payloads (`STREAMING-*` modes).
//!
//! ```text
//! hex-size[;chunk-signature=…]\r\n  data  \r\n   (repeated)
//! 0[;chunk-signature=…]\r\n
//! [x-amz-checksum-…:value\r\n  [x-amz-trailer-signature:…\r\n]]
//! \r\n
//! ```
//!
//! Data is handed out as it arrives, before the signature of its chunk can be
//! checked. The caller must therefore not make anything visible until
//! [`Decoder::finish`] succeeds.

use bytes::{Buf, Bytes};
use sha2::{Digest, Sha256};

use crate::sigv4::ChunkSigner;
use crate::{Code, S3Error};

/// Longest accepted framing or trailer line.
const MAX_LINE: usize = 1024;
const MAX_TRAILERS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Size,
    Data { left: u64 },
    DataEnd,
    Trailer,
    Done,
}

#[derive(Debug)]
pub struct Decoder {
    state: State,
    line: Vec<u8>,
    signer: Option<ChunkSigner>,
    /// Signature announced for the current chunk.
    signature: String,
    hasher: Sha256,
    has_trailer: bool,
    expected: u64,
    seen: u64,
    trailers: Vec<(String, String)>,
}

impl Decoder {
    /// `signer` is present when every chunk is signed; `expected` is
    /// `x-amz-decoded-content-length`.
    #[must_use]
    pub fn new(signer: Option<ChunkSigner>, has_trailer: bool, expected: u64) -> Self {
        Self {
            state: State::Size,
            line: Vec::new(),
            signer,
            signature: String::new(),
            hasher: Sha256::new(),
            has_trailer,
            expected,
            seen: 0,
            trailers: Vec::new(),
        }
    }

    /// Consume `input`, passing payload bytes to `out`.
    pub fn feed(&mut self, mut input: Bytes, out: &mut Vec<Bytes>) -> Result<(), S3Error> {
        while !input.is_empty() {
            match self.state {
                State::Data { left } => {
                    let take = usize::try_from(left).unwrap_or(usize::MAX).min(input.len());
                    let data = input.split_to(take);
                    if self.signer.is_some() {
                        self.hasher.update(&data);
                    }
                    out.push(data);
                    let left = left - take as u64;
                    self.state = if left == 0 {
                        State::DataEnd
                    } else {
                        State::Data { left }
                    };
                }
                State::Done => return Err(malformed("data after the final chunk")),
                State::Size | State::DataEnd | State::Trailer => {
                    let nl = input.iter().position(|&b| b == b'\n');
                    let take = nl.map_or(input.len(), |i| i + 1);
                    if self.line.len() + take > MAX_LINE {
                        return Err(malformed("line too long"));
                    }
                    self.line.extend_from_slice(&input[..take]);
                    input.advance(take);
                    if nl.is_some() {
                        let line = std::mem::take(&mut self.line);
                        let line = std::str::from_utf8(&line)
                            .map_err(|_| malformed("framing is not text"))?
                            .trim_end_matches(['\r', '\n']);
                        self.on_line(line)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn on_line(&mut self, line: &str) -> Result<(), S3Error> {
        match self.state {
            State::Size => {
                let (size, ext) = line.split_once(';').unwrap_or((line, ""));
                if size.is_empty()
                    || size.len() > 16
                    || !size.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(malformed("invalid chunk size"));
                }
                let size =
                    u64::from_str_radix(size, 16).map_err(|_| malformed("invalid chunk size"))?;
                self.signature = ext
                    .strip_prefix("chunk-signature=")
                    .unwrap_or_default()
                    .to_string();
                if self.signer.is_some() && self.signature.is_empty() {
                    return Err(malformed("missing chunk signature"));
                }
                self.seen = self
                    .seen
                    .checked_add(size)
                    .filter(|&n| n <= self.expected)
                    .ok_or_else(|| {
                        S3Error::new(
                            Code::IncompleteBody,
                            "more data than x-amz-decoded-content-length",
                        )
                    })?;
                if size == 0 {
                    self.check_chunk()?;
                    self.state = State::Trailer;
                } else {
                    self.state = State::Data { left: size };
                }
            }
            State::DataEnd => {
                if !line.is_empty() {
                    return Err(malformed("chunk data is longer than announced"));
                }
                self.check_chunk()?;
                self.state = State::Size;
            }
            State::Trailer if line.is_empty() => self.state = State::Done,
            State::Trailer => {
                if !self.has_trailer || self.trailers.len() >= MAX_TRAILERS {
                    return Err(malformed("unexpected trailer"));
                }
                let (k, v) = line
                    .split_once(':')
                    .ok_or_else(|| malformed("invalid trailer"))?;
                self.trailers
                    .push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
            State::Data { .. } | State::Done => return Err(malformed("unexpected line")),
        }
        Ok(())
    }

    fn check_chunk(&mut self) -> Result<(), S3Error> {
        if let Some(s) = &mut self.signer {
            let digest = std::mem::take(&mut self.hasher).finalize();
            s.verify_chunk(&digest, &self.signature)?;
        }
        Ok(())
    }

    /// End of the body: everything must be complete and, in signed modes,
    /// the trailer signature must hold. Returns the trailers.
    pub fn finish(mut self) -> Result<Vec<(String, String)>, S3Error> {
        // Some clients omit the final empty line when there is no trailer.
        let complete = self.state == State::Done
            || (self.state == State::Trailer && self.line.is_empty() && !self.has_trailer);
        if !complete || self.seen != self.expected {
            return Err(Code::IncompleteBody.into());
        }
        if self.has_trailer
            && let Some(s) = &mut self.signer
        {
            let i = self
                .trailers
                .iter()
                .position(|(k, _)| k == "x-amz-trailer-signature")
                .ok_or(Code::SignatureDoesNotMatch)?;
            let (_, sig) = self.trailers.remove(i);
            let canonical: String = self
                .trailers
                .iter()
                .map(|(k, v)| format!("{k}:{v}\n"))
                .collect();
            s.verify_trailer(&canonical, &sig)?;
        }
        Ok(self.trailers)
    }
}

fn malformed(m: &str) -> S3Error {
    S3Error::new(
        Code::InvalidRequest,
        format!("malformed aws-chunked body: {m}"),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::sigv4::{Auth, Request};
    use crate::uri::Query;

    type Decoded = (Vec<u8>, Vec<(String, String)>);

    fn run(mut d: Decoder, body: &[u8], step: usize) -> Result<Decoded, S3Error> {
        let mut out = Vec::new();
        for part in body.chunks(step) {
            d.feed(Bytes::copy_from_slice(part), &mut out)?;
        }
        Ok((out.concat(), d.finish()?))
    }

    /// The chunked upload example of the S3 API Reference.
    fn aws_example() -> (ChunkSigner, Vec<u8>) {
        let headers: Vec<(String, String)> = [
            ("host", "s3.amazonaws.com"),
            ("x-amz-date", "20130524T000000Z"),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ("x-amz-content-sha256", "STREAMING-AWS4-HMAC-SHA256-PAYLOAD"),
            ("content-encoding", "aws-chunked"),
            ("x-amz-decoded-content-length", "66560"),
            ("content-length", "66824"),
            ("authorization", "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,SignedHeaders=content-encoding;content-length;host;x-amz-content-sha256;x-amz-date;x-amz-decoded-content-length;x-amz-storage-class,Signature=4f232c4386841ef735655705268965c44a0e4690baa4adea153f7db9fa80a0a9"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let query = Query::default();
        let req = Request {
            method: "PUT",
            raw_path: "/examplebucket/chunkObject.txt",
            query: &query,
            headers: &headers,
        };
        let auth = Auth::parse(&req, "us-east-1", 1_369_353_600)
            .unwrap()
            .unwrap();
        let signer = auth
            .verify(&req, b"wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY")
            .unwrap();
        let mut body = Vec::new();
        for (n, sig) in [
            (
                65536,
                "ad80c730a21e5b8d04586a2213dd63b9a0e99e0e2307b0ade35a65485a288648",
            ),
            (
                1024,
                "0055627c9e194cb4542bae2aa5492e3c1575bbb81b612b7d234b86a503ef5497",
            ),
            (
                0,
                "b6c6ea8a5354eaf15b3cb7646744f4275b71ea724fed81ceb9323e279d449df9",
            ),
        ] {
            body.extend(format!("{n:x};chunk-signature={sig}\r\n").bytes());
            body.extend(std::iter::repeat_n(b'a', n));
            body.extend(b"\r\n");
        }
        (signer, body)
    }

    #[test]
    fn aws_signed_example() {
        let (signer, body) = aws_example();
        assert_eq!(body.len(), 66_824);
        for step in [1, 7, 4096, body.len()] {
            let d = Decoder::new(Some(signer.clone()), false, 66_560);
            let (data, trailers) = run(d, &body, step).unwrap();
            assert_eq!(data, vec![b'a'; 66_560]);
            assert!(trailers.is_empty());
        }
    }

    #[test]
    fn tampering_is_detected() {
        let (signer, body) = aws_example();
        let new = || Decoder::new(Some(signer.clone()), false, 66_560);
        let mut changed = body.clone();
        changed[200] = b'b';
        assert_eq!(
            run(new(), &changed, 999).unwrap_err().code,
            Code::SignatureDoesNotMatch
        );
        // Dropping the last data chunk breaks the signature chain.
        let second = 65_536 + 87 + 2;
        let last = body.len() - 88;
        let cut = [&body[..second], &body[last..]].concat();
        assert_eq!(
            run(new(), &cut, 999).unwrap_err().code,
            Code::SignatureDoesNotMatch
        );
        // A truncated body is incomplete.
        assert_eq!(
            run(new(), &body[..second], 999).unwrap_err().code,
            Code::IncompleteBody
        );
    }

    #[test]
    fn unsigned_with_trailer() {
        let body = b"5\r\nhello\r\n3\r\n wo\r\n0\r\nx-amz-checksum-crc32:AAAAAA==\r\n\r\n";
        for step in [1, 3, 100] {
            let (data, t) = run(Decoder::new(None, true, 8), body, step).unwrap();
            assert_eq!(data, b"hello wo");
            assert_eq!(t, [("x-amz-checksum-crc32".into(), "AAAAAA==".into())]);
        }
        let code = |b: &[u8], n| run(Decoder::new(None, true, n), b, 3).unwrap_err().code;
        assert_eq!(code(body, 9), Code::IncompleteBody);
        assert_eq!(code(body, 7), Code::IncompleteBody);
        assert_eq!(code(&body[..body.len() - 2], 8), Code::IncompleteBody);
        assert_eq!(code(b"5\r\nhelloX\r\n", 5), Code::InvalidRequest);
        assert_eq!(code(b"+5\r\nhello\r\n", 5), Code::InvalidRequest);
        assert_eq!(code(b"ffffffffffffffff\r\n", 5), Code::IncompleteBody);
        assert_eq!(code(&[b'1'; 3000], 5), Code::InvalidRequest);
        assert_eq!(code(&[&body[..], b"x"].concat(), 8), Code::InvalidRequest);
    }
}
