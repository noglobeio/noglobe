#!/bin/bash
# Find the limits: the same objects and resources for every system, more and
# more connections until most requests fail or the server dies.
#
#   ./ramp.sh noglobe rustfs minio seaweedfs garage
#
# Four phases, each on a fresh server: reading and writing 64 KiB with up to
# 16,000 connections, reading 4 KiB, and writing 16 MiB with up to 1,024
# connections, which puts pressure on memory.
# Results: results/ramp.jsonl, and live in Grafana ("Limits").
cd "$(dirname "$0")"
export LIB=1
. ./run.sh
SMALL=${SMALL:-32,128,512,1024,2048,4096,8192,16000}
LARGE=${LARGE:-8,32,128,256,512,1024}
phase() { # system, op, size, steps
  start "$1" || { echo "$1 did not start"; return; }
  timeout 400 docker run --rm --name bench-ramp --network bench --network-alias ramp --cpuset-cpus "$LOAD_CPUS" --memory 5g \
    --ulimit nofile=65536 --sysctl net.ipv4.ip_local_port_range="1024 65000" -v "$PWD/results:/results" -v "$PWD/tmp:/b:ro" \
    -e "ACCESS_KEY=$AK" -e "SECRET_KEY=$SK" debian:trixie-slim /b/s3-load --host server:9000 --system "$1" --op "$2" --size "$3" \
    --steps "$4" --secs "${SECS:-5}" --out /results/ramp.jsonl 2>&1
  docker inspect -f "$1 $2 $3: running={{.State.Running}} out_of_memory={{.State.OOMKilled}} exit={{.State.ExitCode}}" bench-server | tee -a results/ramp-state.txt
  docker stats --no-stream --format "$1 $2 $3: memory after {{.MemUsage}}" bench-server | tee -a results/ramp-state.txt
}
for system in "$@"; do
  phase "$system" get 65536 $SMALL
  phase "$system" put 65536 $SMALL
  phase "$system" get 4096 $SMALL
  phase "$system" put 16777216 $LARGE
done
