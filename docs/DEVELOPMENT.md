# Development

From an empty computer to a running server and a tested change.

## What you need

Rust 1.89 or newer with `rustfmt` and `clippy`, Node.js 24 or newer, a C++ compiler and CMake.
Linux is the target; macOS works too. Windows is not tested.

## Get the code

```sh
gh repo fork noglobeio/noglobe --clone     # or fork on the website and clone your fork
cd noglobe
git remote -v                              # upstream is noglobeio/noglobe
git switch -c fix/bug-name upstream/develop
```

## Build and test

The console is built first, because the server contains it. Without this step the server works,
but shows a "console not built" page.

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build
cargo build --workspace
```

These are the checks of the pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
node clients/generate.mjs --check          # the libraries match docs/api/openapi.json
node docs/check.mjs                        # links in the documentation
```

One crate or one test is faster while you work:

```sh
cargo test -p noglobe-chunk
cargo test -p noglobe-server --test s3
```

## Run it

```sh
cargo run -p noglobe-cli -- setup --disk dev/disk1 --config dev/noglobe.toml   # prints the password
NOGLOBE_CONFIG=dev/noglobe.toml cargo run -p noglobe-server
```

Open <http://localhost:9000> and sign in as `root`. Everything is in `dev/`, which Git ignores;
delete the directory to start again. The ports 9000 and 9001 must be free; `[s3]` and `[admin]` in
`dev/noglobe.toml` can name others. To work on the console with immediate reload, leave the
server running and start `npm --prefix crates/noglobe-console/web run dev`. `NOGLOBE_URL` names
another server.

Three nodes on one computer: [deploy/compose](../deploy/compose).

## Tests that you start by hand

They are not part of the pull request checks. Run them when you change what they test, only
against a server of your own that holds nothing of value.

| Tests | When |
|---|---|
| [tests/chaos/failover.py](../tests/chaos/failover.py): kills nodes while clients write | Raft, cluster, repair |
| [tests/chaos/power-loss.sh](../tests/chaos/power-loss.sh): cuts the power of the disk | disk, chunk, log |
| [tests/security](../tests/security/README.md): attacks on the S3 API and the console | sign-in, policies, signatures |
| [bench](../bench/README.md): speed and memory | the path of reads and writes |

## Generated files

`docs/api/openapi.json` and parts of `clients/` are made by scripts. Change the source, then run
`node docs/api/generate.mjs` and `node clients/generate.mjs`.

## Next

[Architecture](ARCHITECTURE.md) · [what a change needs](../CONTRIBUTING.md#what-a-change-needs) ·
[how it is reviewed](CODE_REVIEW.md)
