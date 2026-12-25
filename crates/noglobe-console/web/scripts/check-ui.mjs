// Fails the build if a page styles controls itself instead of using the
// shared components in src/ui.tsx, so every button and field stays uniform.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const root = new URL("../src", import.meta.url).pathname;
const allowed = new Set(["ui.tsx", "icons.tsx"]);
const rules = [
  [/<button[\s>]/, "raw <button>: use <Button> from ui.tsx"],
  [/<input[\s>]/, "raw <input>: use <Field>/<CodeField>/<Checkbox> from ui.tsx"],
  [/<select[\s>]|<textarea[\s>]/, "raw form control: add a component to ui.tsx"],
  [/className=["'{`][^"'`}]*\b(btn|input|badge|alert|card|stat)(--[\w-]+)?\b/, "component class used directly: use the component from ui.tsx"],
  [/style=\{\{/, "inline style: add a class to the design system"],
];

const files = [];
(function walk(d) {
  for (const f of readdirSync(d)) {
    const p = join(d, f);
    if (statSync(p).isDirectory()) walk(p);
    else if (p.endsWith(".tsx")) files.push(p);
  }
})(root);

const problems = [];
for (const f of files) {
  const rel = relative(root, f);
  const lines = readFileSync(f, "utf8").split("\n");
  lines.forEach((line, i) => {
    for (const [re, msg] of rules) {
      if (allowed.has(rel) && !msg.startsWith("inline style")) continue;
      if (re.test(line)) problems.push(`src/${rel}:${i + 1}: ${msg}`);
    }
  });
}
if (problems.length) {
  console.error("UI consistency check failed:\n" + problems.join("\n"));
  process.exit(1);
}
console.log(`UI consistency check passed (${files.length} files).`);
