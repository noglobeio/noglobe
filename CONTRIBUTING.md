# Contributing

Thank you for helping. Reports of what went wrong are as welcome as code.

- **Something does not work:** [open an issue](https://github.com/noglobeio/noglobe/issues/new/choose)
  with the version, what you did and what happened. Leave out keys, passwords and names of
  customers.
- **A security problem:** never in an issue. See [SECURITY.md](SECURITY.md).
- **A new feature or a change of behaviour:** open an issue first, before you spend a
  weekend on it. [Limits](docs/wiki/Limits.md) and the
  [roadmap](docs/implementation/roadmap.md) say what is planned.

## Build and test

Rust 1.89 or newer, Node.js 24 or newer, a C++ compiler and CMake. Linux is the target;
macOS works for development.

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Where things are

| | |
|---|---|
| `crates/noglobe-core`, `noglobe-disk`, `noglobe-chunk` | names and types, disks, stored data |
| `crates/noglobe-meta` | replicated metadata, Raft |
| `crates/noglobe-s3`, `noglobe-iam` | signatures and S3 documents, users and policies |
| `crates/noglobe-server`, `noglobe-cli` | the two programs |
| `crates/noglobe-console` | the web console, React and TypeScript |
| `docs/architecture`, `docs/adr` | how it works, and why |
| `clients/`, `docs/api` | libraries and API description, partly generated |

## What a change needs

- Tests that fail without it. For anything that touches stored data, also a test of what
  happens when the process dies in the middle.
- Data on disk stays readable: formats carry versions, new fields go to the end. An
  incompatible change needs a decision record in `docs/adr`.
- No `unsafe`, no unbounded buffers, no silent deletion, and no answer before the data is
  on stable storage.
- Documentation in the same pull request.

The code is under the [AGPL](LICENSE), and contributors accept the [CLA](CLA.md) in their
pull request. [LICENSING.md](LICENSING.md) explains why. Be kind and stay with the matter;
who does not is asked to leave.
