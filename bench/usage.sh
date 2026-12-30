#!/bin/bash
# What one kind of request costs noglobe: processor time, memory and bytes
# written to the disk, read from the container's own accounting once a second.
# Results: results/usage.jsonl
cd "$(dirname "$0")" || exit
export LIB=1
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
. ./run.sh
rm -f results/usage.jsonl
for o in ${OPS:-PUT-4KiB GET-4KiB PUT-64KiB GET-64KiB PUT-1MiB GET-1MiB PUT-16MiB GET-16MiB}; do
  start noglobe
  docker exec bench-server bash -c 'cd /sys/fs/cgroup; while sleep 1; do
    read -r _ cpu < cpu.stat; anon=$(awk "/^anon /{print \$2}" memory.stat)
    out=$(awk "{for(i=2;i<=NF;i++) if(\$i ~ /^wbytes=/){sub(/wbytes=/,\"\",\$i); s+=\$i}} END{print s+0}" io.stat)
    echo "$cpu $anon $out"; done' > tmp/usage.txt 2> /dev/null &
  ONLY=$o SECS=${SECS:-10} run_k6 usage > /dev/null
  docker rm -f bench-server > /dev/null; wait
  # The busiest ten seconds in a row are the measurement, the rest is setup.
  read -r -d '' node_script <<'EOS_NODE' || true

    const s = require("fs").readFileSync("tmp/usage.txt", "utf8").trim().split("\n").map((l) => l.split(" ").map(Number));
    const r = JSON.parse(require("fs").readFileSync("results/usage.json", "utf8")).find((r) => `${r.op}-${r.size}` === process.argv[1]);
    const w = Math.min(Number(process.argv[2]) - 3, s.length - 1);
    let from = 0; for (let i = 0; i + w < s.length; i++) if (s[i + w][0] - s[i][0] > s[from + w][0] - s[from][0]) from = i;
    const d = (k) => (s[from + w][k] - s[from][k]) / w;
    console.log(JSON.stringify({ op: r.op, size: r.size, rps: r.rps, cores: d(0) / 1e6, cpu_ms: d(0) / 1e3 / r.rps, memory_mib: Math.max(...s.map((x) => x[1])) / 1048576, written_kib: d(2) / 1024 / r.rps }));

EOS_NODE
node -e "$node_script" "$o" "${SECS:-10}" | tee -a results/usage.jsonl
done
rm -f results/usage.json
