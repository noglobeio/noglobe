#!/bin/bash
# Cut the power of the disk while clients write, again and again, and check that
# every confirmed object survives.
#
#   IMAGE=noglobe:dev tests/chaos/power-loss.sh [rounds]
#
# The disk is a loop device behind the device mapper. "Power off" makes every
# write fail from one moment to the next; then the server is killed and the file
# system unmounted, so whatever was only in memory is gone. Needs Docker on a
# Linux kernel with dm-flakey, and node. Creates and removes only its own
# container (noglobe-power) and devices.
set -eo pipefail
cd "$(dirname "$0")"
ROUNDS=${1:-5} NAME=noglobe-power PORT=${PORT:-9600}
docker image inspect noglobe-power > /dev/null 2>&1 || docker build -q -t noglobe-power - > /dev/null <<'D'
FROM debian:trixie-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends dmsetup e2fsprogs kmod python3-boto3 procps > /dev/null
D
inside() { docker exec -i -e ACCESS_KEY -e SECRET_KEY "$NAME" bash -ec "$1"; }
clean() {
  docker exec "$NAME" bash -c 'pkill -9 noglobed; sleep 0.3; umount -l /mnt; dmsetup remove --retry ngpower; losetup -d $(cat /loop)' > /dev/null 2>&1 || true
  docker rm -f "$NAME" > /dev/null 2>&1 || true
}
trap clean EXIT
clean
T=$(mktemp -d)
C=$(docker create "${IMAGE:-noglobe:dev}"); docker cp -q "$C:/usr/local/bin/noglobed" "$T"; docker cp -q "$C:/usr/local/bin/noglobe" "$T"; docker rm "$C" > /dev/null
docker run -d --name "$NAME" --privileged -v /dev:/dev -v /lib/modules:/lib/modules:ro -p "127.0.0.1:$PORT:9000" noglobe-power sleep infinity > /dev/null
docker cp -q "$T/noglobed" "$NAME:/usr/local/bin/"; docker cp -q "$T/noglobe" "$NAME:/usr/local/bin/"; docker cp -q power-loss.py "$NAME:/"
rm -r "$T"
read -r -d '' setup_script <<'EOS_SETUP' || true
modprobe dm-flakey; truncate -s 6G /disk.img; losetup -f --show /disk.img > /loop
  echo "0 $(blockdev --getsz $(cat /loop)) linear $(cat /loop) 0" > /on
  echo "0 $(blockdev --getsz $(cat /loop)) flakey $(cat /loop) 0 0 1 1 error_writes" > /off
  dmsetup create ngpower --table "$(cat /on)"; dmsetup mknodes; mkfs.ext4 -q /dev/mapper/ngpower; mount /dev/mapper/ngpower /mnt; mkdir /mnt/disk
  printf "[s3]\nlisten = \"0.0.0.0:9000\"\nregion = \"us-east-1\"\n[[disk]]\npath = \"/mnt/disk\"\n[security]\nmaster_key_file = \"/master.key\"\n[auth]\nconsole_without_tls = true\n" > /noglobe.toml
  noglobe disk format /mnt/disk --confirm /mnt/disk > /dev/null
  echo benchmark-passphrase-42 | noglobe admin bootstrap --config /noglobe.toml --password-stdin > /dev/null 2>&1
EOS_SETUP
inside "$setup_script"
serve() {
  docker exec -d "$NAME" bash -c 'exec noglobed --config /noglobe.toml >> /log 2>&1'
  for _ in $(seq 60); do curl -s -o /dev/null "http://127.0.0.1:$PORT/" && return; sleep 0.25; done
  echo "the server does not start:"; docker exec "$NAME" tail -5 /log; exit 1
}
serve
read -r ACCESS_KEY SECRET_KEY < <(node ../../bench/make-key.mjs "http://localhost:$PORT" benchmark-passphrase-42)
export ACCESS_KEY SECRET_KEY
for r in $(seq "$ROUNDS"); do
  inside 'python3 /power-loss.py write /confirmed' & W=$!
  sleep "$((RANDOM % 3 + 2)).$((RANDOM % 10))"
read -r -d '' suspend_script <<'EOS_SUSPEND' || true
dmsetup suspend --noflush --nolockfs ngpower; dmsetup load ngpower --table "$(cat /off)"; dmsetup resume ngpower
    sleep 0.5; pkill -9 noglobed; sleep 0.3; umount /mnt || umount -l /mnt; sleep 0.3
    dmsetup suspend --noflush --nolockfs ngpower; dmsetup load ngpower --table "$(cat /on)"; dmsetup resume ngpower
    mount /dev/mapper/ngpower /mnt
EOS_SUSPEND
inside "$suspend_script"
  wait $W || true
  serve
  echo -n "round $r: "; inside 'python3 /power-loss.py check /confirmed'
done
docker exec "$NAME" sh -c 'grep -ohE "truncating torn tail|incomplete pack|read packs after[^,]*|\"damaged\":[0-9]+|damaged=[0-9]+" /log | sort | uniq -c' || true
