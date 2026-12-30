#!/bin/bash
# pressure-cluster.sh: many large and very many small uploads to four nodes of
# noglobe with 1 GiB each; shows memory, restarts and warnings.
cd "$(dirname "$0")" || exit
set --
# shellcheck source-path=SCRIPTDIR
# shellcheck source=cluster.sh
. ./cluster.sh
start_cluster noglobe || exit 1
set +e
state() {
  for i in 1 2 3 4; do
    docker inspect -f "n$i running {{.State.Running}} exit {{.State.ExitCode}} out of memory {{.State.OOMKilled}}" "bench-n$i"
    docker logs "bench-n$i" 2>&1 | grep -E "panicked|memory allocation" | head -3; docker logs "bench-n$i" 2>&1 | grep HEAP | sort -t" " -k3 -n -r | head -2
  done
  echo "highest memory in MiB (anonymous, file cache, kernel and sockets):"
  sort -k2 -n -r tmp/memory.txt | awk '!seen[$1]++'
}
# Samples of what each control group uses.
docker run -d --rm --name bench-watch --cgroupns=host --privileged --pid=host -v /sys/fs/cgroup:/cg:ro alpine sh -c 'while :; do for p in $(pgrep -x noglobed); do
  g=/cg$(cut -d: -f3 /proc/$p/cgroup); n=$(tr "\0" " " < /proc/$p/cmdline | grep -o "node-[0-9]"); awk -v n=$n "/^anon /{a=\$2}/^file /{f=\$2}/^kernel /{k=\$2}/^sock /{s=\$2}END{printf \"%s %d %d %d %d\\n\", n, a/1048576, f/1048576, k/1048576, s/1048576}" $g/memory.stat; done; sleep 0.2; done' > /dev/null
trap 'docker rm -f bench-watch > /dev/null 2>&1; clean_all' EXIT
(docker logs -f bench-watch > tmp/memory.txt 2>&1 &)
OUT=profile measure noglobe put 16777216 "${STEPS:-64,256}" 5 | cut -c1-230; state
[ -n "$LARGE_ONLY" ] || { OUT=profile measure noglobe put 65536 2048,8000 5 | cut -c1-230; state; }
rm -f results/profile.jsonl
for i in 1 2 3 4; do docker logs "bench-n$i" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | grep -E "WARN|ERROR" | cut -c29-110 | sort | uniq -c | sort -rn | head -3; done
