// Grafana k6 load test for any S3-compatible server.
//
// Every system gets the same requests: signed with SigV4, unsigned payload,
// path-style addresses, keep-alive. Phases run one after another, so each has
// the whole machine to itself.
import http from "k6/http";
import crypto from "k6/crypto";
import exec from "k6/execution";

const E = __ENV;
const HOST = E.HOST || "server:9000";
const BUCKET = E.BUCKET || "bench";
const VUS = Number(E.VUS || 32);
const SECS = Number(E.SECS || 8);
const PAUSE = 2;
const SEED = 64; // objects per size that GET reads from
const LISTED = 1000;
const SIZES = { "4KiB": 4096, "64KiB": 65536, "1MiB": 1 << 20, "16MiB": 16 << 20 };
const PHASES = [
  ...Object.keys(SIZES).flatMap((s) => [["PUT", s], ["GET", s]]),
  ["MIXED", "64KiB"],
  ["HEAD", "4KiB"],
  ["LIST", "1000 keys"],
  ["CHURN", "4KiB"],
].filter(([op, s]) => !E.ONLY || E.ONLY.split(",").includes(`${op}-${s}`));

const name = (op, size) => `${op}_${size}`.replace(/[^A-Za-z0-9]/g, "_");
const vus = (size) => (size === "16MiB" ? Math.min(VUS, 8) : VUS);
const scenarios = {};
const thresholds = {};
PHASES.forEach(([op, size], i) => {
  const n = name(op, size);
  scenarios[n] = {
    executor: "constant-vus",
    vus: vus(size),
    duration: `${SECS}s`,
    startTime: `${i * (SECS + PAUSE)}s`,
    gracefulStop: `${PAUSE}s`,
    env: { OP: op, SIZE: size },
    tags: { op, size },
  };
  // Listed so that the summary contains one line per phase.
  thresholds[`http_req_duration{scenario:${n}}`] = ["max>=0"];
  thresholds[`http_reqs{scenario:${n}}`] = ["count>=0"];
  thresholds[`http_req_failed{scenario:${n}}`] = ["rate>=0"];
});

export const options = {
  scenarios,
  thresholds,
  setupTimeout: "120s",
  discardResponseBodies: true,
  systemTags: ["status", "scenario", "error_code"],
  tags: { system: E.SYSTEM || "unknown" },
  summaryTrendStats: ["avg", "p(50)", "p(95)", "p(99)", "max"],
};

const sha = (s) => crypto.sha256(s, "hex");
const hmac = (k, s, out = "binary") => crypto.hmac("sha256", k, s, out);
let day = "";
let signingKey;
let want = "none";

// Signing in JavaScript is slow. A signature stays valid for minutes, so reads
// of the same address reuse it; otherwise k6 itself would be the bottleneck.
const reuse = new Map();

function headers(method, path, query) {
  const id = `${method} ${path}?${query}`;
  const old = reuse.get(id);
  if (old && Date.now() - old.at < 60000) return old.headers;
  const at = new Date().toISOString().replace(/[-:]|\.\d+/g, "");
  const d = at.slice(0, 8);
  if (d !== day) {
    signingKey = hmac(hmac(hmac(hmac(`AWS4${E.SECRET_KEY}`, d), "us-east-1"), "s3"), "aws4_request");
    day = d;
  }
  const signed = "host;x-amz-content-sha256;x-amz-date";
  const canonical = `${method}\n${path}\n${query}\nhost:${HOST}\nx-amz-content-sha256:UNSIGNED-PAYLOAD\nx-amz-date:${at}\n\n${signed}\nUNSIGNED-PAYLOAD`;
  const scope = `${d}/us-east-1/s3/aws4_request`;
  const signature = hmac(signingKey, `AWS4-HMAC-SHA256\n${at}\n${scope}\n${sha(canonical)}`, "hex");
  const h = {
    "x-amz-date": at,
    "x-amz-content-sha256": "UNSIGNED-PAYLOAD",
    Authorization: `AWS4-HMAC-SHA256 Credential=${E.ACCESS_KEY}/${scope}, SignedHeaders=${signed}, Signature=${signature}`,
  };
  if (method === "GET" || method === "HEAD") reuse.set(id, { at: Date.now(), headers: h });
  return h;
}

function send(method, path, query = "", body = null) {
  return http.request(method, `http://${HOST}${path}${query ? `?${query}` : ""}`, body, {
    timeout: "30s",
    responseType: want,
    headers: headers(method, path, query),
  });
}

const bodies = {};
const body = (size) => (bodies[size] = bodies[size] || crypto.randomBytes(SIZES[size]));
const must = (r, what) => {
  if (r.status >= 300 || r.status === 0) exec.test.abort(`${what}: HTTP ${r.status} ${r.error} ${r.body || ""}`);
};

export function setup() {
  want = "text"; // to show why a request failed
  const r = send("PUT", `/${BUCKET}`);
  if (r.status !== 409) must(r, "create bucket");
  for (const s of new Set(PHASES.map(([, s]) => s).filter((s) => SIZES[s])))
    for (let i = 0; i < (s === "16MiB" ? 8 : SEED); i++) must(send("PUT", `/${BUCKET}/seed/${s}/${i}`, "", body(s)), "seed");
  if (PHASES.some(([op]) => op === "LIST"))
    for (let i = 0; i < LISTED; i++) must(send("PUT", `/${BUCKET}/list/${i}`, "", "x"), "seed");
}

export default function () {
  const { OP, SIZE } = __ENV; // set per scenario
  const me = `${exec.vu.idInTest}-${exec.vu.iterationInScenario}`;
  const seed = `/${BUCKET}/seed/${SIZE}/${Math.floor(Math.random() * (SIZE === "16MiB" ? 8 : SEED))}`;
  switch (OP) {
    case "PUT":
      return void send("PUT", `/${BUCKET}/put/${SIZE}/${me}`, "", body(SIZE));
    case "GET":
      return void send("GET", seed);
    case "HEAD":
      return void send("HEAD", seed);
    case "MIXED": // 70 % reads, 30 % writes
      return void (Math.random() < 0.7 ? send("GET", seed) : send("PUT", `/${BUCKET}/mixed/${me}`, "", body(SIZE)));
    case "LIST":
      return void send("GET", `/${BUCKET}`, "list-type=2&prefix=list%2F");
    case "CHURN": // write an object and delete it again; two requests
      send("PUT", `/${BUCKET}/churn/${me}`, "", body(SIZE));
      return void send("DELETE", `/${BUCKET}/churn/${me}`);
  }
}

export function handleSummary(data) {
  const m = data.metrics;
  const rows = PHASES.map(([op, size]) => {
    const n = name(op, size);
    const t = (m[`http_req_duration{scenario:${n}}`] || { values: {} }).values;
    const count = (m[`http_reqs{scenario:${n}}`] || { values: { count: 0 } }).values.count;
    const failed = (m[`http_req_failed{scenario:${n}}`] || { values: { rate: 0 } }).values.rate;
    const rps = count / SECS;
    const bytes = ["PUT", "GET", "MIXED"].includes(op) ? SIZES[size] : 0;
    return { system: E.SYSTEM, op, size, vus: vus(size), rps, mib_s: (rps * bytes) / (1 << 20), mean: t.avg, p50: t["p(50)"], p95: t["p(95)"], p99: t["p(99)"], max: t.max, failed };
  });
  const f = (x, w, d = 0) => (x === undefined ? "–" : x.toFixed(d)).padStart(w);
  const text = rows.map((r) => `${(r.system || "").padEnd(18)} ${(r.op + " " + r.size).padEnd(15)} ${f(r.rps, 8)} req/s ${f(r.mib_s, 7)} MiB/s  mean ${f(r.mean, 7, 1)}  p50 ${f(r.p50, 7, 1)}  p95 ${f(r.p95, 7, 1)}  p99 ${f(r.p99, 7, 1)} ms  failed ${f(r.failed * 100, 5, 2)} %`).join("\n");
  return { stdout: `${text}\n`, [E.OUT || "/results/last.json"]: JSON.stringify(rows) };
}
