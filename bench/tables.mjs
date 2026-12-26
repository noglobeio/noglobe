// Tables from results/report.csv: printed, or with --write put into
// docs/wiki/Performance.md and others between <!-- table:NAME --> and <!-- end -->.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
const rows = readFileSync(new URL("results/report.csv", import.meta.url), "utf8").trim().split("\n");
const parse = (l) => [...l.matchAll(/("(?:[^"]|"")*"|[^,]*)(?:,|$)/g)].map((m) => m[1].replace(/^"|"$/g, "")).slice(0, 18);
const [head, ...data] = rows.map(parse);
const all = data.map((r) => Object.fromEntries(head.map((h, i) => [h, r[i]])));
const NAMES = { noglobe: "noglobe", rustfs: "RustFS", minio: "MinIO", garage: "Garage", "garage-fsync": "Garage, flushing", seaweedfs: "SeaweedFS", "seaweedfs-fsync": "SeaweedFS, flushing" };
const n = (x) => (x === undefined || x === "" ? "–" : Number(x) >= 100 ? Math.round(Number(x)).toLocaleString("en-US") : String(+Number(x).toFixed(1)));
const size = (s) => s.replace(/(\d)([KM]iB)/, "$1\u00a0$2");
const table = (h, body) => `| ${h.join(" | ")} |\n|${h.map((_, i) => (i ? "---:" : "---")).join("|")}|\n${body.map((r) => `| ${r.join(" | ")} |`).join("\n")}\n`;
const uniq = (a) => [...new Set(a)];
const best = (cells) => { const v = cells.map((c) => Number(c)); const m = Math.max(...v.filter((x) => !Number.isNaN(x))); return cells.map((c, i) => (v[i] === m ? `**${n(c)}**` : n(c))); };

function matrix(filter, systems, value = "requests_per_second", label = (r) => `${r.operation} ${size(r.object_size)}`) {
  const some = all.filter(filter);
  const keys = uniq(some.map(label));
  return table(["", ...systems.map((s) => NAMES[s])], keys.map((k) => {
    const cells = systems.map((s) => some.find((r) => r.system === s && label(r) === k)?.[value] ?? "");
    return [k, ...(value === "requests_per_second" ? best(cells.map((c) => (c === "" ? NaN : c))).map((c) => (c === "NaN" ? "–" : c)) : cells.map(n))];
  }));
}
const ALL = Object.keys(NAMES);
const FIVE = ["noglobe", "rustfs", "minio", "garage", "seaweedfs"];
const conn = (r) => `${r.operation} ${size(r.object_size)}, ${r.connections}`;
const tables = {
  k6: matrix((r) => r.tool === "k6", ALL),
  "k6-p99": matrix((r) => r.tool === "k6", ALL, "p99_ms"),
  readme: matrix((r) => r.tool === "k6" && ["PUT", "GET"].includes(r.operation), FIVE),
  ab: matrix((r) => r.tool === "ApacheBench", ALL, "requests_per_second", conn),
  flushes: matrix((r) => r.tool === "ApacheBench" && r.operation === "PUT", ALL, "flushes_per_request", conn),
  many: matrix((r) => r.test === "reads from 100,000 objects", FIVE, "requests_per_second", conn),
  cluster: matrix((r) => r.setup === "4 nodes" && r.test === "speed", FIVE.slice(0, 4), "requests_per_second", conn),
  killed: table(["", "Requests/s", "Mean ms", "p99 ms", "Longest ms", "Failed %"], FIVE.flatMap((s) => all.filter((r) => r.test === "one node killed" && r.system === s)).map((r) => [NAMES[r.system], n(r.requests_per_second), n(r.mean_ms), n(r.p99_ms), n(r.max_ms), r.failed_percent])),
};
for (const [op, s] of uniq(all.filter((r) => r.test === "limit").map((r) => `${r.operation}|${r.object_size}`)).map((x) => x.split("|"))) {
  const some = all.filter((r) => r.test === "limit" && r.operation === op && r.object_size === s);
  const steps = uniq(some.map((r) => Number(r.connections))).sort((a, b) => a - b);
  tables[`limit-${op}-${s}`.toLowerCase()] = table(["Connections", ...FIVE.map((x) => NAMES[x])], steps.map((c) => [c.toLocaleString("en-US"), ...FIVE.map((x) => {
    const r = some.find((r) => r.system === x && Number(r.connections) === c);
    if (!r) return some.some((r) => r.system === x) ? "ended" : "–";
    if (r.server_still_answers === "NO") return "**crashed**";
    if (!Number(r.requests_per_second)) return "none finished";
    const failed = Number(r.failed_percent);
    return `${n(r.requests_per_second)}<br>${n(r.mean_ms)} ms${failed >= 0.05 ? `<br>${n(failed)} % failed` : ""}`.replaceAll(" ", "\u00a0");
  })]));
}
// Runs of filesystems.sh: the mean of all runs, and how far it is from ext4.
const FS = new URL("results/filesystems.jsonl", import.meta.url);
if (existsSync(FS)) {
  const runs = readFileSync(FS, "utf8").trim().split("\n").map((l) => JSON.parse(l));
  const bytes = (b) => (b >= 1048576 ? `${b / 1048576} MiB` : `${b / 1024} KiB`);
  const step = (r) => `${r.op.toUpperCase()} ${size(bytes(r.size))}, ${r.connections}`;
  const systems = uniq(runs.map((r) => r.system));
  const mean = (s, k) => { const v = runs.filter((r) => r.system === s && step(r) === k).map((r) => r.rps); return v.reduce((a, b) => a + b, 0) / v.length; };
  tables.filesystems = table(["Requests/s", ...systems], uniq(runs.map(step)).map((k) => [k, ...best(systems.map((s) => mean(s, k)))]));
}
if (process.argv.includes("--write")) {
  const used = new Set();
  for (const name of ["../docs/wiki/Performance.md", "../docs/wiki/Disks-and-file-systems.md", "../README.md"]) {
  const file = new URL(name, import.meta.url);
  const text = readFileSync(file, "utf8").replace(/<!-- table:(\S+) -->[^]*?<!-- end -->/g, (_, name) => {
    if (!tables[name]) throw new Error(`no table ${name}`);
    used.add(name);
    return `<!-- table:${name} -->\n\n${tables[name]}\n<!-- end -->`;
  });
  writeFileSync(file, text);
  }
  for (const name of Object.keys(tables)) if (!used.has(name)) console.log(`not in the page: ${name}`);
} else for (const [name, t] of Object.entries(tables)) console.log(`## ${name}\n\n${t}`);
