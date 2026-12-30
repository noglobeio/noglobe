#!/bin/bash
# writes.sh <image> <size> <connections>
# Which files one node of noglobe writes, in KiB per uploaded object. Slows the
# server down (every system call is traced), so only the proportions count.
cd "$(dirname "$0")" || exit; export LIB=1 NOGLOBE_IMAGE=$1
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
. ./run.sh; set +e
start noglobe
docker run -d --rm --name ng-strace --privileged --pid=host -v "$PWD/tmp/prof:/out" ng-perf sh -c '
  P=$(pgrep -o -x noglobed); timeout 20 strace -f -q -y -s 0 -e trace=write,writev,pwrite64,pwritev,pwritev2,fsync,fdatasync,sync_file_range,ftruncate -p $P -o /out/strace.txt' > /dev/null
sleep 1.5
docker run --rm --name bench-ramp --network bench --cpuset-cpus 4-7 --memory 5g --ulimit nofile=65536 -v "$PWD/tmp:/b:ro" -e "ACCESS_KEY=$AK" -e "SECRET_KEY=$SK" debian:trixie-slim \
  /b/s3-load --host server:9000 --system noglobe --op put --size "$2" --steps "$3" --secs "${SECS:-8}" --out /dev/null | tee tmp/prof/load.txt | cut -c1-120
docker kill ng-strace > /dev/null 2>&1
N=$(awk '{for(i=1;i<=NF;i++)if($i=="req/s")s=$(i-1)}END{print s*'"${SECS:-8}"'}' tmp/prof/load.txt)
awk -v n="$N" '
  match($0, /[a-z_0-9]+\([0-9]+<[^>]*>/) {
    call = substr($0, RSTART, RLENGTH); path = call; sub(/\(.*/, "", call); sub(/^[^<]*</, "", path); sub(/>$/, "", path)
    if (path !~ /^\//) next
    sub(/.*\/disk\//, "", path); gsub(/[0-9]{8,}/, "N", path); gsub(/[0-9a-f]{12,}[-0-9a-f]*/, "X", path)
    r = $NF; if (r !~ /^[0-9]+$/) r = 0
    k = path " " call; c[k]++; b[k] += r
  }
  END { for (k in c) printf "%-62s %7.3f calls  %8.2f KiB\n", k, c[k] / n, b[k] / 1024 / n }' tmp/prof/strace.txt | sort -k5 -rn | head -20
clean
