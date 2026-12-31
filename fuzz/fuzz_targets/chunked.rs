//! The body of an `aws-chunked` upload. How the network cuts it into pieces
//! makes no difference.
#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use noglobe_s3::chunked::Decoder;

type Decoded = Option<(Vec<u8>, Vec<(String, String)>)>;

fn decode(pieces: &[&[u8]], trailer: bool, expected: u64) -> Decoded {
    let mut d = Decoder::new(None, trailer, expected);
    let mut out = Vec::new();
    for p in pieces {
        d.feed(Bytes::copy_from_slice(p), &mut out).ok()?;
    }
    let body = out.concat();
    let trailers = d.finish().ok()?;
    assert_eq!(body.len() as u64, expected);
    Some((body, trailers))
}

fuzz_target!(|i: (bool, u16, u16, &[u8])| {
    let (trailer, expected, cut, body) = i;
    let expected = u64::from(expected % 512);
    let whole = decode(&[body], trailer, expected);
    let (a, b) = body.split_at(usize::from(cut) % (body.len() + 1));
    assert_eq!(whole, decode(&[a, b], trailer, expected));
    let bytes: Vec<&[u8]> = body.chunks(1).collect();
    assert_eq!(whole, decode(&bytes, trailer, expected));
});
