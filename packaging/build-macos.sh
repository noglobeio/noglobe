#!/bin/bash
# build-macos.sh [arm64|amd64 ...]: the programs for macOS, into dist/VERSION
# next to those of build.sh, which has to run first. Needs a Mac with Rust,
# CMake and the command line tools.
set -euo pipefail
cd "$(dirname "$0")/.."
archs=("${@:-arm64 amd64}"); read -ra archs <<< "${archs[*]}"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=dist/$version
export MACOSX_DEPLOYMENT_TARGET=12.0
for arch in "${archs[@]}"; do
  case $arch in
    arm64) t=aarch64-apple-darwin ;;
    amd64) t=x86_64-apple-darwin ;;
    *) echo "unknown architecture $arch" >&2; exit 1 ;;
  esac
  rustup -q target add "$t"
  cargo build --release --locked --target "$t" -p noglobe-server -p noglobe-cli
  bin=$out/darwin-$arch
  rm -rf "$bin"; mkdir -p "$bin"
  cp "target/$t/release/noglobed" "target/$t/release/noglobe" LICENSE "$bin/"
  # The same libraries as on Linux, except for a few of the operating system.
  cargo metadata --format-version 1 --locked --filter-platform "$t" > "target/licences-$arch.json"
  node packaging/licences.mjs "target/licences-$arch.json" crates/noglobe-console/web/node_modules "$bin/THIRD-PARTY-LICENSES.txt"
  COPYFILE_DISABLE=1 tar -C "$bin" --no-xattrs --no-mac-metadata -czf "$out/noglobe-$version-darwin-$arch.tar.gz" \
    noglobed noglobe LICENSE THIRD-PARTY-LICENSES.txt
done
(cd "$out" && shasum -a 256 noglobe-* > SHA256SUMS && cat SHA256SUMS)
