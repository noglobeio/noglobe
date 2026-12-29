#!/bin/bash
# filesystems.sh NAME=DIR ...: noglobe on several file systems, the same
# requests on each. DIR is a mounted directory on the Docker host; what the
# test writes goes into DIR/noglobe-bench and is deleted afterwards.
#
#   ./filesystems.sh ext4=/mnt/ext4 xfs=/mnt/xfs
#
# Results: results/filesystems.jsonl
cd "$(dirname "$0")" || exit
export LIB=1
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
. ./run.sh
set +e
empty() { docker run --rm -v "$DIR:/m" alpine sh -c 'rm -rf /m/noglobe-bench'; }
clean() { # instead of the one in run.sh: a volume in the directory to measure
  docker rm -f bench-server > /dev/null 2>&1
  docker volume rm bench-data > /dev/null 2>&1
  [ -n "${DIR:-}" ] || return 0
  empty
  [ "${1:-}" = last ] && return 0
  docker run --rm -v "$DIR:/m" alpine mkdir /m/noglobe-bench
  docker volume create -o type=none -o o=bind -o "device=$DIR/noglobe-bench" bench-data > /dev/null
}
trap 'clean last' EXIT
for pair in "$@"; do
  DIR=${pair#*=}
  start noglobe
  for step in "put 4096 128" "get 4096 128" "put 65536 64" "put 16777216 16" "get 16777216 16"; do
    read -r op size conns <<< "$step"
    docker run --rm --network bench --cpuset-cpus "$LOAD_CPUS" --memory 5g --ulimit nofile=65536 \
      -v "$PWD/results:/results" -v "$PWD/tmp:/b:ro" -e "ACCESS_KEY=$AK" -e "SECRET_KEY=$SK" debian:trixie-slim \
      /b/s3-load --host server:9000 --system "${pair%%=*}" --op "$op" --size "$size" --steps "$conns" \
      --secs "${SECS:-6}" --out /results/filesystems.jsonl 2>&1
  done
  clean last
done
