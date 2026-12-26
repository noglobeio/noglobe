// Turns docs/wiki into the pages of the GitHub wiki:
//   node docs/wiki.mjs <empty directory or clone of noglobe.wiki.git>
// Change the documentation in docs/wiki only; the wiki is a copy of it.
import { readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
const from = new URL("wiki/", import.meta.url).pathname, to = process.argv[2];
if (!to) throw new Error("where to?");
const REPO = "https://github.com/noglobeio/noglobe";
const pages = readdirSync(from).filter((f) => f.endsWith(".md"));
for (const f of readdirSync(to)) if (f.endsWith(".md")) rmSync(`${to}/${f}`);
const links = (text) => text
  .replace(/\]\(([A-Za-z0-9-]+)\.md(#[^)]*)?\)/g, (_, p, h = "") => `](${p}${h})`)
  .replace(/\]\(\.\.\/\.\.\/([^)]+)\)/g, `](${REPO}/blob/main/$1)`)
  .replace(/\]\(\.\.\/([^)]+)\)/g, `](${REPO}/blob/main/docs/$1)`);
// The wiki shows the name of the page as its title already.
for (const f of pages) writeFileSync(`${to}/${f}`, links(readFileSync(from + f, "utf8")).replace(/^# .*\n+/, ""));
const NAV = [
  ["Start", ["Home", "Quick-start", "Installation", "Disks-and-file-systems", "Configuration", "Cluster"]],
  ["Use", ["Console", "Clients", "Buckets-and-objects", "Notifications-and-replication", "Users-and-policies", "Single-sign-on"]],
  ["Reference", ["S3-API", "Console-API", "Command-line"]],
  ["Operate", ["Monitoring", "Backup-and-recovery", "Security", "Performance", "Limits", "Troubleshooting", "Comparison"]],
];
const listed = NAV.flatMap(([, p]) => p);
for (const f of pages) if (!listed.includes(f.slice(0, -3))) throw new Error(`${f} is not in the side bar`);
writeFileSync(`${to}/_Sidebar.md`, `**[noglobe](${REPO})**\n\n${NAV.map(([s, p]) => `**${s}**\n\n${p.map((x) => `- [${x.replaceAll("-", " ")}](${x})`).join("\n")}`).join("\n\n")}\n`);
writeFileSync(`${to}/_Footer.md`, `Also at [noglobe.io/docs](https://noglobe.io/docs/), with search. To correct something, change [docs/wiki](${REPO}/tree/main/docs/wiki) in the repository.\n`);
console.log(`${pages.length} pages`);
