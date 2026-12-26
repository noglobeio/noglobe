// node clients/test-server.mjs -- COMMAND [ARGUMENTS]
// Starts an empty server in a temporary folder, makes an access key that may do
// everything, runs the command with it and removes all again. The server comes
// from NOGLOBE_BIN, or target/debug, or target/release.
import { spawn, spawnSync } from "node:child_process";
import { createHmac } from "node:crypto";
import { appendFileSync, existsSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

const command = process.argv.slice(process.argv.indexOf("--") + 1);
if (!process.argv.includes("--") || !command.length) throw new Error("usage: test-server.mjs -- COMMAND");
const top = new URL("..", import.meta.url).pathname;
const bin = [process.env.NOGLOBE_BIN, `${top}target/debug`, `${top}target/release`].find((d) => d && existsSync(join(d, "noglobed")));
if (!bin) throw new Error("no server: cargo build, or set NOGLOBE_BIN to the folder of noglobe and noglobed");

const freePort = () => new Promise((done) => {
  const s = createServer().listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => done(port)); });
});
const totp = (secret, at) => {
  const bits = [...secret].map((c) => "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".indexOf(c).toString(2).padStart(5, "0")).join("");
  const key = Buffer.from(bits.match(/.{8}/g).map((b) => parseInt(b, 2)));
  const n = Buffer.alloc(8);
  n.writeBigUInt64BE(BigInt(Math.floor(at / 30_000)));
  const h = createHmac("sha1", key).update(n).digest();
  return String((h.readUInt32BE(h[19] & 15) & 0x7fffffff) % 1e6).padStart(6, "0");
};

const dir = mkdtempSync(join(tmpdir(), "noglobe-test-"));
const password = "only for this test 1!";
const [port, health] = [await freePort(), await freePort()];
let server, status = 1;
try {
  const init = spawnSync(join(bin, "noglobe"), ["setup", "--config", join(dir, "noglobe.toml"), "--disk", join(dir, "disk"), "--listen", `127.0.0.1:${port}`, "--password-stdin"], { input: `${password}\n`, encoding: "utf8" });
  if (init.status !== 0) throw new Error(`noglobe setup: ${init.stdout}${init.stderr}`);
  appendFileSync(join(dir, "noglobe.toml"), `\n[admin]\nlisten = "127.0.0.1:${health}"\n`);
  server = spawn(join(bin, "noglobed"), ["--config", join(dir, "noglobe.toml")], { stdio: ["ignore", "ignore", process.env.NOGLOBE_LOG ? "inherit" : "ignore"] });
  const endpoint = `http://127.0.0.1:${port}`;
  for (let i = 0; ; i++) {
    try { await fetch(`${endpoint}/_noglobe/v1/auth/providers`); break; } catch (e) { if (i > 300 || server.exitCode !== null) throw new Error("the server did not start; NOGLOBE_LOG=1 shows why", { cause: e }); }
    await new Promise((r) => setTimeout(r, 100));
  }
  let cookie = "", csrf = "";
  const call = async (path, body) => {
    const r = await fetch(`${endpoint}/_noglobe/v1${path}`, {
      method: "POST", body: JSON.stringify(body),
      headers: { "content-type": "application/json", origin: endpoint, ...(cookie && { cookie, "x-csrf-token": csrf }) },
    });
    const answer = await r.json();
    if (!r.ok) throw new Error(`${path}: ${JSON.stringify(answer)}`);
    cookie = r.headers.get("set-cookie")?.split(";")[0] ?? cookie;
    csrf = answer.csrf_token ?? csrf;
    return answer;
  };
  await call("/auth/login", { user: "root", password });
  const e = await call("/auth/mfa/enroll/start", {});
  await call("/auth/mfa/enroll/finish", { enrollment_token: e.enrollment_token, code: totp(e.secret, Date.now()) });
  const policy = JSON.stringify({ Version: "2012-10-17", Statement: [{ Effect: "Allow", Action: ["s3:*", "iam:*", "admin:*"], Resource: "*" }] });
  const key = await call("/iam/users/root/keys", { description: "tests", policy });
  const env = { ...process.env, NOGLOBE_ENDPOINT: endpoint, NOGLOBE_ACCESS_KEY: key.access_key_id, NOGLOBE_SECRET_KEY: key.secret_key };
  status = await new Promise((done) => spawn(command[0], command.slice(1), { env, stdio: "inherit" }).on("error", (x) => { console.error(x.message); done(1); }).on("close", (c) => done(c ?? 1)));
} catch (e) {
  console.error(e.message);
} finally {
  if (server && server.exitCode === null) { server.kill(); await new Promise((r) => server.on("close", r)); }
  rmSync(dir, { recursive: true, force: true });
}
process.exit(status);
