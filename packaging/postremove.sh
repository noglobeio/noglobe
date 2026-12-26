#!/bin/sh
# Configuration, master key, data and the user stay: they are not ours to
# delete. How to remove them: https://noglobe.io/docs/installation.html#uninstall
set -e
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload || true
fi
