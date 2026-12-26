// Every link in the Markdown files of this repository that leads to a file, or to a heading in
// one, must lead somewhere. Links to other websites are not opened.
//   node docs/check.mjs
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, join, normalize } from "node:path";
process.chdir(new URL("..", import.meta.url).pathname);
const files = execFileSync("git", ["ls-files", "-co", "--exclude-standard", "*.md"], { encoding: "utf8" })
  .split("\n").filter((f) => f && existsSync(f));
const text = (f) => readFileSync(f, "utf8").replace(/^(```|~~~)[\s\S]*?^\1/gm, "");
// The name GitHub gives a heading.
const anchors = (f) => {
  const seen = {}, all = new Set([...text(f).matchAll(/<a (?:id|name)="([^"]+)"/g)].map((m) => m[1]));
  for (const [, title] of text(f).matchAll(/^#{1,6} +(.+?) *#*$/gm)) {
    const name = title.replace(/\[([^\]]*)\]\([^)]*\)/g, "$1").toLowerCase().replace(/[^\p{L}\p{N}\p{M}_ -]/gu, "").replace(/ /g, "-");
    all.add(seen[name] ? `${name}-${seen[name]}` : name);
    seen[name] = (seen[name] ?? 0) + 1;
  }
  return all;
};
let links = 0, bad = 0;
for (const file of files) {
  const body = text(file).replace(/`[^`\n]*`/g, "");
  const found = [...body.matchAll(/\]\(<?([^)\s>]+)>?(?: "[^"]*")?\)/g), ...body.matchAll(/(?:src|srcset|href)="([^"]+)"/g)];
  for (const [, link] of found) {
    if (/^[a-z]+:|^\/\//i.test(link)) continue;
    links++;
    const [path, anchor] = decodeURIComponent(link).split("#");
    const to = path ? normalize(join(dirname(file), path)) : file;
    // Relative to the repository on GitHub, for example ../../issues.
    if (to.startsWith("..")) continue;
    let wrong = existsSync(to) ? "" : "no such file";
    if (!wrong && anchor && to.endsWith(".md") && statSync(to).isFile() && !anchors(to).has(anchor)) wrong = "no such heading";
    if (wrong) { bad++; console.error(`${file}: ${link}: ${wrong}`); }
  }
}
console.log(`${files.length} files, ${links} links, ${bad} wrong`);
process.exit(bad ? 1 : 0);
