// Tables from results/report.csv: printed, or with --write put into
// docs/wiki/Performance.md and others between <!-- table:NAME --> and <!-- end -->.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
const rows = readFileSync(new URL("results/report.csv", import.meta.url), "utf8").trim().split("\n");
const parse = (l) => [...l.matchAll(/("(?:[^"]|"")*"|[^,]*)(?:,|$)/g)].map((m) => m[1].replace(/^"|"$/g, "")).slice(0, 18);
const [head, ...data] = rows.map(parse);
const all = data.map((r) => Object.fromEntries(head.map((h, i) => [h, r[i]])));
const n = (x) => (x === undefined || x === "" ? "–" : Number(x) >= 100 ? Math.round(Number(x)).toLocaleString("en-US") : String(+Number(x).toFixed(Number(x) < 1 ? 2 : 1)));
const size = (s) => s.replace(/(\d)([KM]iB)/, "$1\u00a0$2");
const table = (h, body) => `| ${h.join(" | ")} |\n|${h.map((_, i) => (i ? "---:" : "---")).join("|")}|\n${body.map((r) => `| ${r.join(" | ")} |`).join("\n")}\n`;
const uniq = (a) => [...new Set(a)];
const best = (cells) => { const m = Math.max(...cells.filter((x) => !Number.isNaN(x))); return cells.map((c) => (c === m ? `**${n(c)}**` : n(c))); };

// The pages show noglobe only; report.csv has every system that was measured.
const ours = all.filter((r) => r.system === "noglobe");
const what = (r) => `${r.operation} ${size(r.object_size)}`;
const conn = (r) => `${what(r)}, ${r.connections}`;
const speed = (filter, label, more = {}) => table(["", "Requests/s", "MiB/s", "Mean ms", "p99 ms", ...Object.keys(more)],
  ours.filter(filter).map((r) => [label(r), `**${n(r.requests_per_second)}**`, Number(r.mib_per_second) ? n(r.mib_per_second) : "–", n(r.mean_ms), r.p99_ms === "0" ? "<1" : n(r.p99_ms), ...Object.values(more).map((k) => n(r[k]))]));
const tables = {
  k6: speed((r) => r.tool === "k6", what),
  readme: speed((r) => r.tool === "k6" && ["PUT", "GET"].includes(r.operation), what),
  ab: speed((r) => r.tool === "ApacheBench", conn, { "Flushes per request": "flushes_per_request" }),
  many: speed((r) => r.test === "reads from 100,000 objects", conn),
  cluster: speed((r) => r.setup === "4 nodes" && r.test === "speed", conn),
  killed: table(["", "Requests/s", "Mean ms", "p99 ms", "Longest ms", "Failed %"], ours.filter((r) => r.test === "one node killed").map((r) => [what(r), n(r.requests_per_second), n(r.mean_ms), n(r.p99_ms), n(r.max_ms), n(r.failed_percent)])),
};
for (const [op, s] of uniq(ours.filter((r) => r.test === "limit").map((r) => `${r.operation}|${r.object_size}`)).map((x) => x.split("|")))
  tables[`limit-${op}-${s}`.toLowerCase()] = table(["Connections", "Requests/s", "MiB/s", "Mean ms", "p99 ms", "Failed %"],
    ours.filter((r) => r.test === "limit" && r.operation === op && r.object_size === s).map((r) => [Number(r.connections).toLocaleString("en-US"),
      ...(r.server_still_answers === "NO" ? ["**crashed**", "", "", ""] : Number(r.requests_per_second) ? [n(r.requests_per_second), n(r.mib_per_second), n(r.mean_ms), n(r.p99_ms)] : ["none finished", "", "", ""]), n(r.failed_percent)]));
const USAGE = new URL("results/usage.jsonl", import.meta.url);
if (existsSync(USAGE)) tables.usage = table(["", "Requests/s", "Processors in use", "Processor ms per request", "Memory, MiB", "Written per object, KiB"],
  readFileSync(USAGE, "utf8").trim().split("\n").map((l) => JSON.parse(l)).map((r) => [`${r.op} ${size(r.size)}`, n(r.rps), n(r.cores), n(r.cpu_ms), n(r.memory_mib), r.op === "PUT" ? n(r.written_kib) : "–"]));
// Runs of filesystems.sh: the mean of all runs, and how far it is from ext4.
const FS = new URL("results/filesystems.jsonl", import.meta.url);
if (existsSync(FS)) {
  const runs = readFileSync(FS, "utf8").trim().split("\n").map((l) => JSON.parse(l));
  const bytes = (b) => (b >= 1048576 ? `${b / 1048576} MiB` : `${b / 1024} KiB`);
  const step = (r) => `${r.op.toUpperCase()} ${size(bytes(r.size))}, ${r.connections}`;
  const systems = uniq(runs.map((r) => r.system));
  const mean = (s, k) => { const v = runs.filter((r) => r.system === s && step(r) === k).map((r) => r.rps); return v.reduce((a, b) => a + b, 0) / v.length; };
  tables.filesystems = table(["Requests/s", ...systems], uniq(runs.map(step)).filter((k) => systems.every((s) => mean(s, k) > 0)).map((k) => [k, ...best(systems.map((s) => mean(s, k)))]));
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
  // What the website draws its bars from, and what readers can download.
  writeFileSync(new URL("../docs/benchmarks/results.csv", import.meta.url), `${[rows[0], ...rows.slice(1).filter((l) => parse(l)[head.indexOf("system")] === "noglobe")].join("\n")}\n`);
} else for (const [name, t] of Object.entries(tables)) console.log(`## ${name}\n\n${t}`);
