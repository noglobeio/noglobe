#!/bin/sh
# Installs noglobe on Linux:
#
#   curl -fsSL https://noglobe.io/install.sh | sudo sh
#
# It downloads the package for this system, compares its checksum and installs
# it with the package manager. It formats nothing and starts nothing.
#
#   NOGLOBE_VERSION   a certain version instead of the newest one
#   NOGLOBE_URL       another place to download from
set -eu

say() { printf '%s\n' "$*"; }
fail() { printf 'noglobe: %s\n' "$*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

get() { # address, file
  if has curl; then
    curl -fsSL --retry 3 -o "$2" "$1"
  elif has wget; then
    wget -q -O "$2" "$1"
  else
    fail "curl or wget is needed"
  fi || fail "cannot download $1"
}

# Everything is in a function, so that nothing runs if the download of this
# script breaks off.
main() {
  url=${NOGLOBE_URL:-https://noglobe.io/download}
  [ "$(uname -s)" = Linux ] || fail "packages exist for Linux only; elsewhere use Docker: https://noglobe.io/docs/installation.html"
  [ "$(id -u)" = 0 ] || fail "run this as root, for example with sudo"
  case $(uname -m) in
    x86_64 | amd64) arch=amd64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *) fail "there is no package for $(uname -m)" ;;
  esac
  has sha256sum || fail "sha256sum is needed"

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  version=${NOGLOBE_VERSION:-}
  if [ -z "$version" ]; then
    get "$url/latest" "$tmp/latest"
    version=$(cat "$tmp/latest")
  fi
  case $version in
    '' | *[!0-9A-Za-z.-]*) fail "\"$version\" is not a version" ;;
  esac

  if has apt-get; then kind=deb
  elif has dnf || has microdnf || has yum || has zypper; then kind=rpm
  else kind=tar.gz
  fi
  file=noglobe-$version-linux-$arch.$kind
  say "Downloading noglobe $version for $arch ($kind)"
  get "$url/$version/SHA256SUMS" "$tmp/SHA256SUMS"
  get "$url/$version/$file" "$tmp/$file"
  (cd "$tmp" && grep "  $file\$" SHA256SUMS | sha256sum -c - >/dev/null 2>&1) ||
    fail "the checksum of $file is wrong; nothing was installed"

  # apt reads the file as its own user.
  chmod 755 "$tmp"
  if [ $kind = deb ]; then
    # Answers for programs that ask questions during an installation.
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "$tmp/$file" </dev/null
  elif has dnf; then dnf install -y -q "$tmp/$file"
  elif has microdnf; then rpm -U --replacepkgs "$tmp/$file"
  elif has yum; then yum install -y -q "$tmp/$file"
  elif has zypper; then zypper --non-interactive --quiet install --allow-unsigned-rpm "$tmp/$file"
  else
    tar -xzf "$tmp/$file" -C "$tmp"
    install -m 0755 "$tmp/noglobed" "$tmp/noglobe" /usr/bin/
    say "Installed /usr/bin/noglobed and /usr/bin/noglobe."
    say "For the service, see https://noglobe.io/docs/installation.html#by-hand"
  fi
  say "Installed: $(noglobe version)"
}

main "$@"
