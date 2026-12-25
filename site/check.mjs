// Every link inside the site has to lead somewhere, anchors included.
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { dirname, join, normalize } from "node:path";
const dist = new URL("dist/", import.meta.url).pathname;
const pages = readdirSync(dist, { recursive: true }).filter((f) => f.endsWith(".html"));
const text = Object.fromEntries(pages.map((p) => [p, readFileSync(dist + p, "utf8")]));
let bad = 0;
for (const [p, html] of Object.entries(text))
  for (const [, url] of html.matchAll(/(?:href|src)="([^"]+)"/g)) {
    if (/^(https?:|mailto:|data:)/.test(url)) continue;
    const [path, hash] = url.split("#");
    const target = path === "" ? p : path.startsWith("/") ? path.slice(1) : normalize(join(dirname(p), path));
    const ok = existsSync(dist + target) && (!hash || !text[target] || text[target].includes(`id="${hash}"`));
    if (!ok) { bad++; console.log(`${p}: ${url}`); }
  }
console.log(bad ? `${bad} broken links` : `${pages.length} pages, all links work`);
process.exit(bad ? 1 : 0);
