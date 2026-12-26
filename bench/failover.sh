#!/bin/bash
# failover.sh <image> "<nodes>": kill these nodes, one after the other, while
# clients read and write; shows the longest wait. Node 1 is the first leader.
cd "$(dirname "$0")"
export NOGLOBE_IMAGE=${1:-noglobe:dev}; V=${2:-1 3}
set --
. ./cluster.sh
start_cluster noglobe > /dev/null || exit 1
set +e
for v in $V; do
  (sleep 3; docker kill "bench-n$v" > /dev/null) &
  OUT=failover measure "noglobe, node $v" mixed 65536 64 8 | cut -c1-240
  wait
  docker start "bench-n$v" > /dev/null; sleep 6
done
rm -f results/failover.jsonl
