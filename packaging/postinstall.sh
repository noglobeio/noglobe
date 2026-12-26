#!/bin/sh
# Runs after the package is installed or upgraded. Never touches data: disks
# are only formatted by `noglobe setup` or `noglobe disk format`.
set -e
getent group noglobe >/dev/null || groupadd --system noglobe
getent passwd noglobe >/dev/null || useradd --system --gid noglobe \
  --home-dir /var/lib/noglobe --no-create-home --shell /usr/sbin/nologin \
  --comment "noglobe object storage" noglobe
for d in /etc/noglobe /var/lib/noglobe; do
  [ -d "$d" ] || install -d -o noglobe -g noglobe -m 0750 "$d"
done
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload
  # Only if it is running already: this is an upgrade then.
  systemctl try-restart noglobed.service || true
fi
if [ ! -e /etc/noglobe/noglobe.toml ]; then
  cat <<'T'

noglobe is installed. Set it up once:

  sudo -u noglobe noglobe setup --disk /var/lib/noglobe/disk1
  sudo systemctl enable --now noglobed

Then open http://localhost:9000. For TLS, several disks or a cluster, see
https://noglobe.io/docs/installation.html

T
fi
