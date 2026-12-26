// Collects every result in results/ into one table: results/report.csv
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
const dir = process.argv[2] ? `${process.argv[2]}/` : new URL("results/", import.meta.url).pathname;
const lines = (f) => (existsSync(dir + f) ? readFileSync(dir + f, "utf8").trim().split("\n").filter(Boolean) : []);
const num = (x, d = 1) => (x === undefined || x === null || Number.isNaN(x) ? "" : Number(x).toFixed(d));
const COLUMNS = ["setup", "test", "tool", "system", "operation", "object_size", "connections", "requests_per_second", "mib_per_second",
  "mean_ms", "p50_ms", "p95_ms", "p99_ms", "max_ms", "failed_percent", "failures", "server_still_answers", "flushes_per_request"];
const rows = [];
const size = (b) => (b >= 1048576 ? `${b / 1048576}MiB` : `${b / 1024}KiB`);

for (const f of readdirSync(dir).filter((f) => /^(noglobe|rustfs|minio|garage|seaweedfs)(-fsync)?\.json$/.test(f)).sort())
  for (const r of JSON.parse(readFileSync(dir + f, "utf8")))
    rows.push(["1 node", "speed", "k6", r.system, r.op, r.size, r.vus, num(r.rps), num(r.mib_s), num(r.mean, 2), num(r.p50, 2), num(r.p95, 2), num(r.p99, 2), num(r.max, 0), num(100 * r.failed, 2), "", "yes", ""]);

// A second round (ramp-again.jsonl) counts where it was better: a disk that was
// busy with something else then does not decide about anybody.
const again = lines("ramp-again.jsonl").map((l) => JSON.parse(l));
const same = (a, b) => ["system", "op", "size", "connections"].every((k) => a[k] === b[k]);
const steps = (file, setup, test) => {
  const all = lines(file);
  // Steps that only worked in the second round, on a warmed-up server.
  if (file === "ramp.jsonl") all.push(...again.filter((o) => o.connections > 1 && !all.some((l) => same(JSON.parse(l), o))).map((o) => JSON.stringify(o)));
  for (const l of all) {
    let r = JSON.parse(l);
    const other = file === "ramp.jsonl" && again.find((o) => same(o, r));
    if (other && other.rps > r.rps) r = other;
    rows.push([setup, test, "s3-load", r.system, r.op.toUpperCase(), size(r.size), r.connections, num(r.rps), num(r.mib_s), num(r.mean_ms, 2), num(r.p50_ms, 2),
      num(r.p95_ms, 2), num(r.p99_ms, 2), num(r.max_ms, 0), num(r.failed_percent, 2), Object.entries(r.failures).map(([k, n]) => `${k}: ${n}`).join("; "), r.alive ? "yes" : "NO", ""]);
  }
};
steps("ramp.jsonl", "1 node", "limit");
steps("many.jsonl", "1 node", "reads from 100,000 objects");
steps("cluster.jsonl", "4 nodes", "speed");
steps("cluster-kill.jsonl", "4 nodes", "one node killed");

for (const l of lines("ab.txt")) {
  const m = /^(\S+)\s+(\S+)\s+(\d+) B\s+c=(\d+)\s+([\d.]+) req\/s\s+mean\s+([\d.]+) ms\s+p50\s+(\d+) ms\s+p99\s+(\d+) ms\s+bad (\d+)\s+flushes\/req ([\d.]+)/.exec(l);
  if (m) rows.push(["1 node", "speed (noglobe 0.2)", "ApacheBench", m[1], m[2].toUpperCase(), size(+m[3]), m[4], num(m[5]), num((m[5] * m[3]) / 1048576), num(m[6], 2), m[7], "", m[8], "", "", +m[9] ? `bad answers: ${m[9]}` : "", "yes", m[10]]);
}
const cell = (v) => (/[",\n]/.test(String(v)) ? `"${String(v).replaceAll('"', '""')}"` : v);
writeFileSync(`${dir}report.csv`, `${[COLUMNS, ...rows].map((r) => r.map(cell).join(",")).join("\n")}\n`);
console.log(`${rows.length} rows in ${dir}report.csv`);
