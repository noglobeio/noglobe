// Writes the licences of all libraries in the programs and the console:
//   node licences.mjs <output of cargo metadata> <node_modules> <result>
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
const [, , meta, modules, result] = process.argv;
const cargo = JSON.parse(readFileSync(meta, "utf8"));

// Only what ends up in the programs, not tools for building and testing.
const nodes = new Map(cargo.resolve.nodes.map((n) => [n.id, n]));
const used = new Set();
const visit = (id) => {
  if (used.has(id)) return;
  used.add(id);
  for (const d of nodes.get(id).deps) if (d.dep_kinds.some((k) => k.kind === null)) visit(d.pkg);
};
cargo.packages.filter((p) => ["noglobe-server", "noglobe-cli"].includes(p.name)).forEach((p) => visit(p.id));
const all = cargo.packages.filter((p) => p.source && used.has(p.id))
  .map((p) => ({ name: p.name, version: p.version, licence: p.license, url: p.repository, dir: dirname(p.manifest_path) }));
const lock = JSON.parse(readFileSync(`${modules}/../package-lock.json`, "utf8")).packages;
for (const [path, p] of Object.entries(lock)) {
  const dir = `${modules}/../${path}`;
  if (path && !p.dev && existsSync(dir)) all.push({ name: path.replace(/^.*node_modules\//, ""), version: p.version, licence: p.license, url: "", dir });
}

const texts = new Map();
for (const p of all.sort((a, b) => a.name.localeCompare(b.name))) {
  if (!p.licence) throw new Error(`${p.name} names no licence`);
  for (const f of readdirSync(p.dir).filter((f) => /^(licen[cs]e|copying|notice|copyright|ofl)/i.test(f))) {
    let text;
    try { text = readFileSync(`${p.dir}/${f}`, "utf8").trim(); } catch { continue; }
    texts.set(text, [...(texts.get(text) ?? []), `${p.name} ${p.version}`]);
  }
}
const line = "-".repeat(78);
writeFileSync(result, `noglobe contains these libraries. Their licence texts follow the list.\n\n${all.map((p) => `${p.name} ${p.version}: ${p.licence}${p.url ? ` (${p.url})` : ""}`).join("\n")}\n${[...texts].map(([t, who]) => `\n${line}\n${who.join(", ")}\n${line}\n\n${t}\n`).join("")}`);
console.log(`${all.length} libraries, ${texts.size} licence texts`);
