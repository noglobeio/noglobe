# Fuzzing

Random input for the code that reads bytes anybody can send, with
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz).

| Target | Reads | Also checks |
|---|---|---|
| `signature` | path, query and headers of a request | a guessed signature is refused, our own is accepted |
| `chunked` | the body of an `aws-chunked` upload | the result does not depend on how the network cuts it |
| `documents` | XML bodies | what was accepted and written again is accepted again |
| `post_policy` | the policy of a browser upload, and the form | without a known size, nothing more is refused |

It needs a nightly compiler and a C++ compiler:

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
cargo +nightly fuzz run signature -- -max_total_time=600
cargo +nightly fuzz run documents -- -max_total_time=600 -dict=fuzz/documents.dict
```

`corpus/` keeps what it has learned, for the next run. When a target fails, the input is in
`artifacts/`, and `cargo +nightly fuzz run TARGET FILE` repeats it. Add a unit test for it next to
the fix.

**A crash or a wrong answer that others could abuse is not for a public issue.** Report it as
[SECURITY.md](../SECURITY.md) describes.

The form around a browser upload is taken apart by the crate `multer` and is not covered here.
