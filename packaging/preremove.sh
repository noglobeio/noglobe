#!/bin/sh
# Stops the server when the package is removed, not when it is upgraded.
# deb calls this with "remove" or "upgrade", rpm with 0 or 1.
set -e
case "$1" in
  remove | 0)
    if [ -d /run/systemd/system ]; then
      systemctl disable --now noglobed.service || true
    fi
    ;;
esac
