#!/bin/bash
# Find the limits: the same objects and resources for every system, more and
# more connections until most requests fail or the server dies.
#
#   ./ramp.sh noglobe rustfs minio seaweedfs garage
#
# Phases, each on a fresh server and an empty volume: reading and writing
# 4 KiB and 64 KiB with up to 16,000 connections; reading and writing
# 16 MiB with up to 1,024 and 256 MiB with up to 256, which puts pressure on
# memory. What a step has written is deleted before the next one.
# Choose some of them with PHASES="get-16m put-16m".
# get-many (not in the default) reads 4 KiB from 100,000 objects.
# Results: results/ramp.jsonl (get-many: many.jsonl), and live in Grafana ("Limits").
cd "$(dirname "$0")" || exit
export LIB=1
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
. ./run.sh
SMALL=${SMALL:-32,128,512,1024,2048,4096,8192,16000}
LARGE=${LARGE:-8,32,128,256,512,1024}
phase() { # system, op, size, steps
  start "$1" || { echo "$1 did not start"; return; }
  timeout 400 docker run --rm --name bench-ramp --network bench --network-alias ramp --cpuset-cpus "$LOAD_CPUS" --memory 5g \
    --ulimit nofile=65536 --sysctl net.ipv4.ip_local_port_range="1024 65000" -v "$PWD/results:/results" -v "$PWD/tmp:/b:ro" \
    -e "ACCESS_KEY=$AK" -e "SECRET_KEY=$SK" debian:trixie-slim /b/s3-load --host server:9000 --system "$1" --op "$2" --size "$3" \
    --steps "$4" --secs "${SECS:-5}" ${OBJECTS:+--objects "$OBJECTS"} --out "/results/${OUT:-ramp}.jsonl" 2>&1
  docker inspect -f "$1 $2 $3: running={{.State.Running}} out_of_memory={{.State.OOMKilled}} exit={{.State.ExitCode}}" bench-server | tee -a results/ramp-state.txt
  docker stats --no-stream --format "$1 $2 $3: memory after {{.MemUsage}}" bench-server | tee -a results/ramp-state.txt
}
HUGE=${HUGE:-1,4,16,64,256}
for system in "$@"; do
  for p in ${PHASES:-get-4k put-4k get-64k put-64k get-16m put-16m get-256m put-256m}; do
    case $p in
      get-64k) phase "$system" get 65536 "$SMALL" ;;
      put-64k) phase "$system" put 65536 "$SMALL" ;;
      get-4k) phase "$system" get 4096 "$SMALL" ;;
      put-4k) phase "$system" put 4096 "$SMALL" ;;
      get-many) OBJECTS=100000 OUT=many phase "$system" get 4096 64,512 ;;
      get-16m) phase "$system" get 16777216 "$LARGE" ;;
      put-16m) phase "$system" put 16777216 "$LARGE" ;;
      get-256m) phase "$system" get 268435456 "$HUGE" ;;
      put-256m) SECS=4 phase "$system" put 268435456 1,4,16,64 ;;
    esac
  done
done
