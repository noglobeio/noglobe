#!/bin/bash
# build.sh [amd64|arm64 ...]: everything of a release for Linux, in dist/VERSION.
# Needs only Docker. The programs run with glibc 2.31 or newer: Debian 11,
# Ubuntu 20.04, RHEL 9 and everything after them.
set -euo pipefail
cd "$(dirname "$0")/.."
archs=("${@:-amd64 arm64}"); read -ra archs <<< "${archs[*]}"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=dist/$version
rm -rf "$out"; mkdir -p "$out"
# Made here, or on Linux they would belong to the root of the container.
for arch in "${archs[@]}"; do mkdir "$out/linux-$arch"; done

if [ -z "${SKIP_CONSOLE:-}" ]; then
  docker run --rm -v "$PWD/crates/noglobe-console/web:/web" -v /web/node_modules -w /web \
    node:24-alpine sh -c 'npm ci --no-audit --no-fund --silent && npm run -s build'
fi

# Compilers for both architectures, kept for the next time. The system is old on
# purpose, for its glibc; its security updates are no longer published, and only
# the compilers come from it.
builder=noglobe-builder:1
docker image inspect "$builder" > /dev/null 2>&1 || docker build -t "$builder" - <<'D'
FROM rust:1-slim-bullseye
RUN sed -i "/security\|updates/d" /etc/apt/sources.list && apt-get update -qq \
 && apt-get install -y -qq make g++ > /dev/null \
 && case $(dpkg --print-architecture) in \
      amd64) apt-get install -y -qq g++-aarch64-linux-gnu > /dev/null ;; \
      arm64) apt-get install -y -qq g++-x86-64-linux-gnu > /dev/null ;; \
    esac && apt-get clean
RUN rustup -q target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
D

docker run --rm -v "$PWD:/src:ro" -v "$PWD/$out:/out" -v noglobe-release:/target \
  -v noglobe-release-cargo:/usr/local/cargo/registry -w /src --entrypoint bash \
  -e CARGO_TARGET_DIR=/target -e CARGO_HTTP_MULTIPLEXING=false "$builder" -euc '
    # The compiler of the image, not a download of the newest one.
    export RUSTUP_TOOLCHAIN=$(ls /usr/local/rustup/toolchains | head -1)
    own=$(dpkg --print-architecture)
    for arch in "$@"; do
      case $arch in
        amd64) t=x86_64-unknown-linux-gnu g=x86_64-linux-gnu ;;
        arm64) t=aarch64-unknown-linux-gnu g=aarch64-linux-gnu ;;
        *) echo "unknown architecture $arch" >&2; exit 1 ;;
      esac
      if [ "$arch" != "$own" ]; then
        u=${t//-/_}
        export "CC_$u=$g-gcc" "CXX_$u=$g-g++" "AR_$u=$g-ar" "CARGO_TARGET_${u^^}_LINKER=$g-gcc"
      fi
      cargo build --release --locked --target "$t" -p noglobe-server -p noglobe-cli
      cargo metadata --format-version 1 --locked --filter-platform "$t" > "/target/$arch.json"
      install -Dt "/out/linux-$arch" "/target/$t/release/noglobed" "/target/$t/release/noglobe"
    done
    # The manual pages, made by the program itself: the one this machine can run.
    case $own in amd64) t=x86_64-unknown-linux-gnu ;; *) t=aarch64-unknown-linux-gnu ;; esac
    cargo build --release --locked --target "$t" -p noglobe-cli
    rm -rf /out/man
    "/target/$t/release/noglobe" man /out/man
    gzip -9n /out/man/*.1
    # noglobe makes files for itself only; what follows does not run as root.
    chmod -R a+rX /out/man' build "${archs[@]}"

# The licences of everything inside.
docker run --rm -v "$PWD:/src:ro" -v "$PWD/$out:/out" -v noglobe-release:/target:ro \
  -v noglobe-release-cargo:/usr/local/cargo/registry:ro -w /web node:24-alpine sh -euc '
    cp /src/crates/noglobe-console/web/package*.json .
    npm ci --omit=dev --ignore-scripts --no-audit --no-fund --silent
    for arch in "$@"; do
      node /src/packaging/licences.mjs "/target/$arch.json" /web/node_modules "/out/linux-$arch/THIRD-PARTY-LICENSES.txt"
    done' licences "${archs[@]}"

for arch in "${archs[@]}"; do
  bin=$out/linux-$arch
  cp packaging/noglobed.service LICENSE "$bin/"
  # The tar of macOS would add its own attributes as extra files.
  plain=(); [[ $(tar --version) == *bsdtar* ]] && plain=(--no-xattrs --no-mac-metadata)
  tar -C "$bin" "${plain[@]}" --owner=0 --group=0 -czf "$out/noglobe-$version-linux-$arch.tar.gz" noglobed noglobe noglobed.service \
    LICENSE THIRD-PARTY-LICENSES.txt
  for kind in deb rpm; do
    docker run --rm -v "$PWD:/src" -w /src -e ARCH="$arch" -e VERSION="$version" -e BIN="$bin" -e MAN="$out/man" \
      goreleaser/nfpm:latest package -f packaging/nfpm.yaml -p "$kind" \
      -t "$out/noglobe-$version-linux-$arch.$kind" >/dev/null
  done
done
cp packaging/install.sh "$out/"
sums=sha256sum; command -v sha256sum >/dev/null || sums="shasum -a 256"
(cd "$out" && $sums noglobe-* > SHA256SUMS && cat SHA256SUMS)
