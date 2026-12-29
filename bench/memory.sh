#!/bin/bash
# mem.sh <op> <size> <conns> [docker env]
cd "$(dirname "$0")" || exit; export LIB=1 NOGLOBE_IMAGE=${IMAGE:-noglobe:dev}; # shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
. ./run.sh; set +e; start noglobe
rss(){ docker run --rm --pid=container:bench-server alpine awk '/VmRSS/{printf "%d ",$2/1024}' /proc/1/status; }
echo -n "idle: "; rss; echo
docker run --rm --name bench-ramp --network bench --cpuset-cpus 4-7 --memory 5g --ulimit nofile=65536 --sysctl net.ipv4.ip_local_port_range="1024 65000" -v "$PWD/tmp:/b:ro" -e "ACCESS_KEY=$AK" -e "SECRET_KEY=$SK" debian:trixie-slim /b/s3-load --host server:9000 --system x --op "$1" --size "$2" --steps "$3" --secs 4 --out /dev/null 2>&1 | cut -c1-170
echo -n "after 0, 3, 12 s: "; rss; sleep 3; rss; sleep 9; rss; echo; docker run --rm --privileged --pid=container:bench-server alpine grep -E 'Rss|Anon|LazyFree' /proc/1/smaps_rollup | tr '\n' ' '; echo; clean
