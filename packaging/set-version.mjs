// node packaging/set-version.mjs X.Y.Z    raises the version of the server everywhere
// node packaging/set-version.mjs --check  fails if a file names another than Cargo.toml
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
process.chdir(new URL("..", import.meta.url).pathname);
const V = String.raw`\d+\.\d+\.\d+`;
const read = (f) => readFileSync(f, "utf8");
const inDir = (d, end) => readdirSync(d).filter((f) => f.endsWith(end)).map((f) => `${d}/${f}`);
const crate = new RegExp(`^(version = ")(${V})(?=")`, "m");
const api = new RegExp(`(noglobe management API", version: ")(${V})(?=")`);
const named = new RegExp(`(noglobe/noglobe:|noglobe\\.io/download/|noglobe-(?=${V}-linux)|\\| \`(?=${V}\` \\| This version))(${V})`, "g");
const chart = new RegExp(`(appVersion: ")(${V})(?=")`);
const places = [
  ["Cargo.toml", crate],
  ["docs/api/generate.mjs", api],
  ["deploy/helm/noglobe/Chart.yaml", chart],
  ...["README.md", "docs/docker-hub.md", ...inDir("docs/wiki", ".md"), ...inDir("deploy/compose", ".yaml"), ...inDir("deploy/kubernetes", ".yaml"), ...inDir("deploy/podman", ".container")].map((f) => [f, named]),
];
// The crates of the workspace are those in Cargo.lock without a source.
const locked = () => read("Cargo.lock").split("[[package]]").slice(1).filter((p) => !/^source = /m.test(p))
  .map((p) => ({ name: p.match(/^name = "(.*)"/m)[1], version: p.match(/^version = "(.*)"/m)[1] }));
const now = read("Cargo.toml").match(crate)[2];
const want = process.argv[2];
if (want === "--check") {
  const wrong = places.flatMap(([f, re]) => [...read(f).matchAll(new RegExp(re, "gm"))].filter((m) => m[2] !== now).map((m) => `${f}: ${m[0]}`));
  wrong.push(...locked().filter((p) => p.version !== now).map((p) => `Cargo.lock: ${p.name} ${p.version}`));
  if (wrong.length) {
    console.log(`::error::These do not name version ${now}; use packaging/set-version.mjs\n${wrong.join("\n")}`);
    process.exit(1);
  }
  console.log(`${now} everywhere`);
} else if (new RegExp(`^${V}$`).test(want ?? "")) {
  // Needed at the end. Without it the files would name different versions.
  try {
    execFileSync("cargo", ["--version"], { stdio: "ignore" });
  } catch {
    console.error("cargo is needed to update Cargo.lock and was not found; nothing was changed");
    process.exit(1);
  }
  for (const [f, re] of places) writeFileSync(f, read(f).replace(re, (_, before) => before + want));
  execFileSync("node", ["docs/api/generate.mjs"], { stdio: "inherit" });
  execFileSync("cargo", ["update", "--workspace", "--quiet"], { stdio: "inherit" });
  // The fuzz targets have a lock file of their own, which names the crates of the workspace.
  execFileSync("cargo", ["update", "--workspace", "--quiet", "--manifest-path", "fuzz/Cargo.toml"], { stdio: "inherit" });
  console.log(`${now} -> ${want}. Now say in CHANGELOG.md what changed.`);
} else {
  console.error("usage: set-version.mjs X.Y.Z | --check");
  process.exit(2);
}
