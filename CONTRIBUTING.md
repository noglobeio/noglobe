# Contributing

Thank you for helping. Reports of what went wrong are as welcome as code.

- **Something does not work:** [open an issue](https://github.com/noglobeio/noglobe/issues/new/choose)
  with the version, what you did and what happened. Leave out keys, passwords and names of
  customers.
- **A security problem:** never in an issue. See [SECURITY.md](SECURITY.md).
- **A new feature or a change of behaviour:** open an issue first, before you spend a
  weekend on it. [Limits](docs/wiki/Limits.md) and the
  [roadmap](docs/implementation/roadmap.md) say what is planned.

- **A question:** [Discussions](https://github.com/noglobeio/noglobe/discussions).
  [SUPPORT.md](SUPPORT.md) says where everything else goes.

Looking for something to do? Issues labelled
[good first issue](https://github.com/noglobeio/noglobe/issues?q=is%3Aopen+label%3A%22good+first+issue%22)
and [help wanted](https://github.com/noglobeio/noglobe/issues?q=is%3Aopen+label%3A%22help+wanted%22)
are free to take: say so in the issue. If there are none, reports from your machines and
improvements of the documentation are always welcome.

## Build and test

[DEVELOPMENT.md](docs/DEVELOPMENT.md) leads from an empty computer to a running server. In short,
with Rust 1.89, Node.js 24, a C++ compiler and CMake:

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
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

How they work together: [ARCHITECTURE.md](docs/ARCHITECTURE.md).

## What a change needs

- Tests that fail without it. For anything that touches stored data, also a test of what
  happens when the process dies in the middle.
- Data on disk stays readable: formats carry versions, new fields go to the end. An
  incompatible change needs a decision record in `docs/adr`.
- No `unsafe`, no unbounded buffers, no silent deletion, and no answer before the data is
  on stable storage.
- Documentation in the same pull request.

## Your pull request

1. Fork the repository and make a branch from `develop`, for example `fix/bug-name`
   ([names](docs/BRANCHING_STRATEGY.md#a-contribution)). Keep to one subject. Small ones are read
   sooner.
2. Open the pull request against `develop`. `main` holds what is released.
3. The title says what the change does; it becomes the commit message.
4. Fill in the description and tick the box of the [CLA](CLA.md). Without it the check
   `agreement` stays red.
5. A maintainer has to start the checks for people from outside. You get an answer within three
   days.
6. Push further commits, do not force-push during a review: all become one commit at the end.
7. The owner merges after an approval and green checks. [How it is reviewed](docs/CODE_REVIEW.md).

Your page of the pull request always shows where it stands: its label, the checks, and
"Changes requested" or "Approved". Everybody who took part is named in the release notes.

For the client libraries, open it here too: their repositories are copies of `clients/`.

The code is under the [AGPL](LICENSE), and contributors accept the [CLA](CLA.md) in their
pull request. [LICENSING.md](LICENSING.md) explains why. The
[code of conduct](CODE_OF_CONDUCT.md) applies to everyone.
