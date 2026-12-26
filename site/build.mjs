// Builds noglobe.io into dist/: the landing page, the documentation from
// docs/wiki and the API reference from docs/api/openapi.json. Plain files,
// no scripts or fonts from other sites.
import { cpSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { Marked } from "marked";

const root = new URL("..", import.meta.url).pathname;
const here = new URL(".", import.meta.url).pathname;
const out = `${here}dist/`;
const read = (p) => readFileSync(p, "utf8");
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
const REPO = "https://github.com/noglobeio/noglobe";

rmSync(out, { recursive: true, force: true });
mkdirSync(`${out}docs`, { recursive: true });
cpSync(`${here}static`, out, { recursive: true });
for (const f of ["style.css", "site.js"]) cpSync(`${here}src/${f}`, `${out}${f}`);

const NAV = [
  ["Start", ["Home", "Quick-start", "Installation", "Configuration", "Cluster"]],
  ["Use", ["Console", "Clients", "Buckets-and-objects", "Users-and-policies", "Single-sign-on"]],
  ["Reference", ["S3-API", "Console-API", "API-reference", "Command-line"]],
  ["Operate", ["Monitoring", "Backup-and-recovery", "Security", "Performance", "Limits", "Troubleshooting", "Comparison"]],
];
const slug = (n) => (n === "Home" ? "index" : n.toLowerCase());
const anchor = (t) => t.toLowerCase().replace(/<[^>]+>|&\w+;|[`*]/g, "").replace(/[^\p{L}\p{N}\s-]/gu, "").trim().replace(/\s/g, "-");

const MARK = `<svg viewBox="0 0 32 32" aria-hidden="true"><path d="M6 6H12V23.5H6Z"/><path d="M15 6H20L26 12V23.5H20V14L15 9Z"/><path d="M6 25.5H26V27.5H6Z"/></svg>`;

function page({ title, description, body, depth = 0, active = "" }) {
  const up = "../".repeat(depth) || "./";
  const link = (href, text) => `<a href="${up}${href}"${active === text ? ' aria-current="page"' : ""}>${text}</a>`;
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${esc(title)}</title>
<meta name="description" content="${esc(description)}">
<meta property="og:title" content="${esc(title)}">
<meta property="og:description" content="${esc(description)}">
<meta property="og:type" content="website">
<meta name="color-scheme" content="dark light">
<link rel="icon" href="${up}favicon.svg">
<link rel="stylesheet" href="${up}style.css">
<script src="${up}site.js" defer></script>
</head>
<body>
<a class="skip" href="#main">Skip to content</a>
<header class="top"><div class="wrap top__in">
<a class="brand" href="${up}index.html">${MARK}noglobe</a>
<nav aria-label="Main">${link("docs/index.html", "Docs")}${link("docs/performance.html", "Performance")}${link("docs/comparison.html", "Compare")}<a href="${REPO}">GitHub</a></nav>
<button class="theme" type="button" aria-label="Switch between dark and light"></button>
</div></header>
${body}
<footer class="foot"><div class="wrap foot__in">
<div><a class="brand" href="${up}index.html">${MARK}noglobe</a><p>Self-hosted object storage.</p></div>
<div><b>Product</b>${link("docs/quick-start.html", "Quick start")}${link("docs/cluster.html", "Cluster")}${link("docs/console.html", "Console")}${link("docs/limits.html", "Limits")}</div>
<div><b>Reference</b>${link("docs/s3-api.html", "S3 API")}${link("docs/console-api.html", "Console API")}${link("docs/configuration.html", "Configuration")}</div>
<div><b>Project</b><a href="${REPO}">Source code</a>${link("docs/security.html", "Security")}${link("docs/performance.html", "Benchmarks")}</div>
</div></footer>
</body>
</html>
`;
}

// ---------------------------------------------------------- documentation

const index = [];
function render(name, markdown) {
  const headings = [];
  const md = new Marked({
    renderer: {
      heading({ tokens, depth }) {
        const html = this.parser.parseInline(tokens);
        const id = anchor(html);
        if (depth === 2 || depth === 3) headings.push({ depth, id, html });
        return `<h${depth} id="${id}">${html}${depth > 1 ? `<a class="anchor" href="#${id}" aria-label="Link to this section">#</a>` : ""}</h${depth}>\n`;
      },
      link({ href, tokens }) {
        let h = href;
        const local = /^([A-Za-z0-9-]+)\.md(#.*)?$/.exec(h);
        if (local) h = `${slug(local[1])}.html${local[2] ?? ""}`;
        else if (h.startsWith("../")) h = `${REPO}/blob/main/docs/${h.slice(3)}`;
        return `<a href="${esc(h)}">${this.parser.parseInline(tokens)}</a>`;
      },
      table(t) {
        const cell = (c, tag) => `<${tag}${c.align ? ` style="text-align:${c.align}"` : ""}>${this.parser.parseInline(c.tokens)}</${tag}>`;
        const head = t.header.some((c) => c.text) ? `<thead><tr>${t.header.map((c) => cell(c, "th")).join("")}</tr></thead>` : "";
        return `<div class="table"><table>${head}<tbody>${t.rows.map((r) => `<tr>${r.map((c) => cell(c, "td")).join("")}</tr>`).join("")}</tbody></table></div>\n`;
      },
      code({ text, lang }) {
        return `<div class="code"><button class="copy" type="button">Copy</button><pre><code${lang ? ` data-lang="${esc(lang)}"` : ""}>${esc(text)}</code></pre></div>\n`;
      },
    },
  });
  const html = md.parse(markdown);
  const title = /^# (.+)$/m.exec(markdown)?.[1] ?? name;
  const text = html.replace(/<div class="code">[\s\S]*?<\/div>/g, " ").replace(/<[^>]+>/g, " ").replace(/&\w+;/g, " ").replace(/\s+/g, " ");
  index.push({ t: title, u: `${slug(name)}.html`, h: headings.map((x) => [x.html.replace(/<[^>]+>/g, ""), x.id]), b: text.slice(0, 6000) });
  return { html, headings, title, text };
}

const label = (n) => ({ Home: "Introduction", "S3-API": "S3 API", "Console-API": "Console API", "API-reference": "Console API: all calls", "Single-sign-on": "Single sign-on" })[n] ?? n.replaceAll("-", " ");
const order = NAV.flatMap(([, p]) => p);

function docPage(name, { html, headings, title, text }) {
  const i = order.indexOf(name);
  const near = (n, word) => (n ? `<a href="${slug(n)}.html"><small>${word}</small>${label(n)}</a>` : "<span></span>");
  const nav = NAV.map(([s, pages]) => `<b>${s}</b>${pages.map((p) => `<a href="${slug(p)}.html"${p === name ? ' aria-current="page"' : ""}>${label(p)}</a>`).join("")}`).join("");
  const toc = headings.length > 2 ? `<aside class="toc" aria-label="On this page"><b>On this page</b>${headings.filter((h) => h.depth === 2).map((h) => `<a href="#${h.id}">${h.html.replace(/<\/?a[^>]*>/g, "")}</a>`).join("")}</aside>` : "";
  const body = `<div class="wrap docs">
<details class="side" open><summary>Contents</summary><div class="search"><input type="search" placeholder="Search" aria-label="Search the documentation"><div class="hits" hidden></div></div><nav aria-label="Documentation">${nav}</nav></details>
<main id="main" class="prose">${html}<div class="near">${near(order[i - 1], "Previous")}${near(order[i + 1], "Next")}</div></main>${toc}</div>`;
  writeFileSync(`${out}docs/${slug(name)}.html`, page({ title: name === "Home" ? "noglobe documentation" : `${title} – noglobe`, description: text.replace(title, "").trim().slice(0, 155), body, depth: 1, active: name === "Performance" ? "Performance" : name === "Comparison" ? "Compare" : "Docs" }));
}

const wiki = `${root}docs/wiki/`;
const files = readdirSync(wiki).filter((f) => f.endsWith(".md")).map((f) => f.slice(0, -3));
for (const f of files) if (!order.includes(f)) throw new Error(`docs/wiki/${f}.md is not in the navigation`);
for (const f of files) docPage(f, render(f, read(`${wiki}${f}.md`)));

// ---------------------------------------------------------- API reference

const api = JSON.parse(read(`${root}docs/api/openapi.json`));
const type = (s) => {
  if (!s) return "";
  if (s.$ref) return `<a href="#schema-${s.$ref.split("/").pop().toLowerCase()}">${s.$ref.split("/").pop()}</a>`;
  if (s.enum) return s.enum.map((e) => `<code>${esc(e)}</code>`).join(" or ");
  if (s.type === "array") return `list of ${type(s.items)}`;
  if (s.additionalProperties) return `map to ${type(s.additionalProperties)}`;
  if (s.properties) return `{ ${Object.keys(s.properties).join(", ")} }`;
  return Array.isArray(s.type) ? s.type.join(" or ") : s.format === "binary" ? "raw content" : (s.type ?? "any");
};
const fields = (s) => {
  if (!s) return "";
  if (s.allOf) return s.allOf.map(fields).join("");
  if (!s.properties) return `<p>${type(s)}</p>`;
  return `<div class="table"><table><tbody>${Object.entries(s.properties).map(([k, v]) => `<tr><td><code>${k}</code>${s.required?.includes(k) ? "" : " <small>optional</small>"}</td><td>${type(v)}</td><td>${esc(v.description ?? "")}</td></tr>`).join("")}</tbody></table></div>`;
};
let ref = `<h1>Console API: all calls</h1><p>Base address <code>/_noglobe/v1</code>. How to sign in, and what the errors mean, is explained in <a href="console-api.html">Console API</a>. The same information for programs: <a href="openapi.json">openapi.json</a>.</p>`;
const refHeads = [];
for (const { name } of api.tags) {
  refHeads.push({ depth: 2, id: anchor(name), html: name });
  ref += `<h2 id="${anchor(name)}">${name}</h2>`;
  for (const [path, ops] of Object.entries(api.paths))
    for (const [method, op] of Object.entries(ops)) {
      if (op.tags[0] !== name) continue;
      const body = op.requestBody && Object.values(op.requestBody.content)[0].schema;
      const answer = op.responses["2XX"].content && Object.values(op.responses["2XX"].content)[0].schema;
      const query = (op.parameters ?? []).filter((p) => p.in === "query");
      ref += `<details class="op" id="${op.operationId}"><summary><b class="verb verb--${method}">${method.toUpperCase()}</b><code>${esc(path)}</code><span>${esc(op.summary)}</span></summary>${query.length ? `<h4>Query</h4><div class="table"><table><tbody>${query.map((q) => `<tr><td><code>${q.name}</code>${q.required ? "" : " <small>optional</small>"}</td><td>${esc(q.description)}</td></tr>`).join("")}</tbody></table></div>` : ""}${body ? `<h4>Body</h4>${fields(body)}` : ""}${answer ? `<h4>Answer</h4>${fields(answer)}` : ""}${!query.length && !body && !answer ? "<p>No parameters.</p>" : ""}${op.security?.length === 0 ? "<p>Works without signing in.</p>" : ""}</details>`;
    }
}
refHeads.push({ depth: 2, id: "schemas", html: "Schemas" });
ref += `<h2 id="schemas">Schemas</h2>${Object.entries(api.components.schemas).map(([n, s]) => `<h3 id="schema-${n.toLowerCase()}">${n}</h3>${fields(s)}`).join("")}`;
const refText = ref.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ");
index.push({ t: "Console API: all calls", u: "api-reference.html", h: Object.entries(api.paths).flatMap(([p, ops]) => Object.entries(ops).map(([m, o]) => [`${m.toUpperCase()} ${p}: ${o.summary}`, o.operationId])), b: "" });
docPage("API-reference", { html: ref, headings: refHeads, title: "Console API: all calls", text: refText });
cpSync(`${root}docs/api/openapi.json`, `${out}docs/openapi.json`);
writeFileSync(`${out}docs/search.json`, JSON.stringify(index));

// ---------------------------------------------------------- landing page

// Bars come from the published measurements, never typed in by hand.
const csv = read(`${root}docs/benchmarks/results.csv`).trim().split("\n").map((l) => l.match(/("([^"]|"")*"|[^,]*)(,|$)/g).map((c) => c.replace(/,$/, "").replace(/^"|"$/g, "")));
const col = (r, n) => r[csv[0].indexOf(n)];
const NAMES = { noglobe: "noglobe", rustfs: "RustFS", minio: "MinIO", garage: "Garage", seaweedfs: "SeaweedFS" };
const chart = (title, op, size) => {
  const rows = csv.slice(1).filter((r) => col(r, "setup") === "1 node" && col(r, "tool") === "k6" && col(r, "operation") === op && col(r, "object_size") === size && NAMES[col(r, "system")])
    .map((r) => [col(r, "system"), +col(r, "requests_per_second")]).sort((a, b) => b[1] - a[1]);
  if (!rows.length) throw new Error(`no measurements for ${op} ${size}`);
  return `<div><h3>${title}</h3>${rows.map(([s, v]) => `<div class="bar${s === "noglobe" ? " bar--us" : ""}"><span>${NAMES[s]}</span><i style="--v:${((100 * v) / rows[0][1]).toFixed(1)}"></i><em>${Math.round(v).toLocaleString("en")}</em></div>`).join("")}</div>`;
};
const bars = `<div class="bars">${chart("Uploads per second, 4 KiB", "PUT", "4KiB")}${chart("Downloads per second, 4 KiB", "GET", "4KiB")}${chart("Uploads per second, 1 MiB", "PUT", "1MiB")}${chart("Downloads per second, 1 MiB", "GET", "1MiB")}</div>`;
const benchDate = read(`${root}docs/benchmarks/date.txt`).trim();

writeFileSync(`${out}index.html`, page({ title: "noglobe – self-hosted S3 object storage", description: "Object storage for your own servers: S3-compatible, replicated, consistent, with a console built in. One program, written in Rust.", body: read(`${here}src/index.html`).replace("{{BARS}}", bars).replace("{{BENCH_DATE}}", benchDate) }));
writeFileSync(`${out}404.html`, page({ title: "Not found – noglobe", description: "This page does not exist.", body: `<main id="main" class="wrap lost"><h1>This page does not exist</h1><p>The address may have changed.</p><a class="btn" href="/docs/index.html">Open the documentation</a></main>` }));
console.log(`${files.length + 3} pages`);
