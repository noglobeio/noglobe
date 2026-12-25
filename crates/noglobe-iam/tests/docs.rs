//! The policies printed in the documentation have to be valid.
#![allow(clippy::unwrap_used)]

use noglobe_iam::policy::{Policy, PolicyKind};

#[test]
fn documented_policies_are_valid() {
    let page = include_str!("../../../docs/wiki/Users-and-policies.md");
    let examples: Vec<_> = page
        .split("```json\n")
        .skip(1)
        .map(|s| s.split("```").next().unwrap())
        .collect();
    assert!(!examples.is_empty());
    for e in examples {
        Policy::parse(e, PolicyKind::Identity).unwrap();
    }
}
