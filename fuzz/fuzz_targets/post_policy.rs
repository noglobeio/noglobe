//! The policy of a browser upload, with the fields of the form.
#![no_main]

use std::collections::BTreeMap;

use libfuzzer_sys::fuzz_target;
use noglobe_s3::{post_policy, sigv4};

fuzz_target!(|i: (&[u8], BTreeMap<String, String>, u64, &str)| {
    let (policy, fields, size, text) = i;
    let _ = sigv4::parse_credential(text);
    let _ = sigv4::verify_post_policy(b"secret", "20270101", "us-east-1", text, text);
    let known = post_policy::check(policy, &fields, Some(size), 0);
    let streamed = post_policy::check(policy, &fields, None, 0);
    // A size that is known can only add a reason to refuse.
    if known.is_ok() {
        assert!(streamed.is_ok());
        let (min, max) = post_policy::size_range(policy);
        assert!((min..=max).contains(&size));
    }
});
