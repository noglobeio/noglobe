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

## Your pull request

1. Fork, make a branch from `develop`, open the pull request against `develop`, keep to one
   subject. `main` holds what is released. Small ones are read sooner.
2. The title says what the change does; it becomes the commit message.
3. Fill in the description and tick the box of the [CLA](CLA.md). Without it the check
   `agreement` stays red.
4. The first time, a maintainer has to start the tests. You get an answer within three days.
5. Push further commits, do not force-push during a review: all become one commit at the end.
6. A maintainer merges after one approval and green checks. How they decide is in
   [MAINTAINING.md](MAINTAINING.md).

For the client libraries, open it here too: their repositories are copies of `clients/`.

The code is under the [AGPL](LICENSE), and contributors accept the [CLA](CLA.md) in their
pull request. [LICENSING.md](LICENSING.md) explains why. Be kind and stay with the matter;
who does not is asked to leave.
