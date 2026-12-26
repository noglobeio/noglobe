// Writes the calls of the client libraries from docs/api/openapi.json.
//   node clients/generate.mjs          write
//   node clients/generate.mjs --check  fail if something would change
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { typed } from "./typed.mjs";
const root = new URL("..", import.meta.url).pathname;
const api = JSON.parse(readFileSync(`${root}docs/api/openapi.json`, "utf8"));

// The console's own sign-in, and object data, which goes through the S3 API.
const SKIP = (id) => / \/auth\//.test(id) || [
  "GET /buckets/{bucket}/preview", "GET /buckets/{bucket}/objects", "GET /buckets/{bucket}/object", "PUT /buckets/{bucket}/object", "GET /buckets/{bucket}/download",
  "POST /buckets/{bucket}/uploads", "PUT /buckets/{bucket}/uploads/part", "POST /buckets/{bucket}/uploads/complete",
].includes(id);
// Verbs: list, get, create, update, delete for things with a name; set for a
// setting that is replaced as a whole; add/remove for members; attach/detach
// for policies.
const NAMES = {
  "GET /buckets": "listBuckets", "POST /buckets": "createBucket", "GET /buckets/{bucket}": "getBucket", "DELETE /buckets/{bucket}": "deleteBucket",
  "GET /buckets/{bucket}/policy": "getBucketPolicy", "PUT /buckets/{bucket}/policy": "setBucketPolicy", "DELETE /buckets/{bucket}/policy": "deleteBucketPolicy",
  "POST /buckets/{bucket}/delete": "deleteObjects",
  "GET /buckets/{bucket}/sharing": "getSharing", "PUT /buckets/{bucket}/sharing/public": "setPublicAccess", "POST /buckets/{bucket}/sharing/links": "createShareLink", "DELETE /buckets/{bucket}/sharing/links": "deleteShareLink",
  "GET /buckets/{bucket}/uploads": "listUnfinishedUploads", "DELETE /buckets/{bucket}/uploads": "abortUpload",
  "PUT /buckets/{bucket}/versioning": "setBucketVersioning", "PUT /buckets/{bucket}/encryption": "setBucketEncryption", "PUT /buckets/{bucket}/object-lock": "setBucketObjectLock",
  "GET /buckets/{bucket}/lifecycle": "getBucketLifecycle", "PUT /buckets/{bucket}/lifecycle": "setBucketLifecycle",
  "PUT /buckets/{bucket}/tags": "setBucketTags", "PUT /buckets/{bucket}/cors": "setBucketCors", "PUT /buckets/{bucket}/object/tags": "setObjectTags",
  "GET /buckets/{bucket}/notifications": "getBucketNotifications", "PUT /buckets/{bucket}/notifications": "setBucketNotifications",
  "GET /buckets/{bucket}/replication": "getBucketReplication", "PUT /buckets/{bucket}/replication": "setBucketReplication", "POST /buckets/{bucket}/replication/sync": "syncBucketReplication",
  "GET /admin/targets": "listTargets", "POST /admin/targets": "createTarget", "PUT /admin/targets/{name}": "updateTarget", "DELETE /admin/targets/{name}": "deleteTarget", "POST /admin/targets/{name}/test": "testTarget",
  "GET /buckets/{bucket}/versions": "listObjectVersions", "POST /buckets/{bucket}/versions": "changeObjectVersion",
  "GET /buckets/{bucket}/deleted": "listDeletedObjects", "POST /buckets/{bucket}/undelete": "restoreDeletedObject",
  "GET /iam/users": "listUsers", "POST /iam/users": "createUser", "GET /iam/users/{name}": "getUser", "DELETE /iam/users/{name}": "deleteUser",
  "POST /iam/users/{name}/status": "setUserStatus", "POST /iam/users/{name}/password": "setUserPassword", "POST /iam/users/{name}/mfa/reset": "resetUserMfa",
  "POST /iam/users/{name}/policies": "attachUserPolicy", "DELETE /iam/users/{name}/policies/{policy}": "detachUserPolicy",
  "GET /iam/users/{name}/sessions": "listUserSessions", "GET /security/sessions": "listSessions", "DELETE /iam/sessions/{id}": "deleteSession",
  "GET /iam/users/{name}/keys": "listUserAccessKeys", "GET /security/keys": "listAccessKeys", "POST /iam/users/{name}/keys": "createAccessKey",
  "POST /iam/keys/{id}/status": "setAccessKeyStatus", "DELETE /iam/keys/{id}": "deleteAccessKey",
  "GET /iam/groups": "listGroups", "POST /iam/groups": "createGroup", "GET /iam/groups/{name}": "getGroup", "DELETE /iam/groups/{name}": "deleteGroup",
  "POST /iam/groups/{name}/members": "addGroupMember", "DELETE /iam/groups/{name}/members/{user}": "removeGroupMember",
  "POST /iam/groups/{name}/policies": "attachGroupPolicy", "DELETE /iam/groups/{name}/policies/{policy}": "detachGroupPolicy",
  "GET /iam/policies": "listPolicies", "POST /iam/policies": "setPolicy", "GET /iam/policies/{name}": "getPolicy", "DELETE /iam/policies/{name}": "deletePolicy",
  "POST /iam/policy-check": "validatePolicy", "GET /iam/policy-catalogue": "getPolicyCatalogue", "POST /iam/simulate": "simulatePolicy",
  "GET /iam/identity-providers": "listIdentityProviders", "POST /iam/identity-providers": "createIdentityProvider", "GET /iam/identity-providers/{id}": "getIdentityProvider",
  "PUT /iam/identity-providers/{id}": "updateIdentityProvider", "DELETE /iam/identity-providers/{id}": "deleteIdentityProvider", "POST /iam/identity-provider-test": "testIdentityProvider",
  "GET /security/overview": "getSecurityOverview",
  "GET /system/info": "getSystemInfo", "GET /cluster": "getCluster", "POST /cluster/lost-disks": "declareDiskLost", "DELETE /cluster/nodes/{id}": "removeNode",
  "POST /cluster/scrub": "startDiskCheck", "POST /cluster/rebalance": "setRebalancing",
};
// Types that only the skipped calls use.
const UNUSED = ["Session", "SessionInfo"];
for (const n of UNUSED) delete api.components.schemas[n];

const ref = (s) => s.$ref.split("/").pop();
const deref = (s) => (s?.$ref ? api.components.schemas[ref(s)] : s);
const calls = [];
// Object data goes through the S3 API; none of these calls carries any.
const binary = "application/octet-stream";
for (const [path, methods] of Object.entries(api.paths))
  for (const [m, op] of Object.entries(methods)) {
    const id = `${m.toUpperCase()} ${path}`;
    if (SKIP(id)) continue;
    if (!NAMES[id]) throw new Error(`no name for ${id}`);
    // "/iam/users/{name}" takes a user, not a "name".
    const KINDS = { users: "user", groups: "group", policies: "policy", keys: "key_id", sessions: "session_id", "identity-providers": "provider", nodes: "node", targets: "target" };
    const inPath = [...path.matchAll(/([\w-]+)\/\{(\w+)\}/g)].map((x) => KINDS[x[1]] ?? x[2]);
    const query = (op.parameters ?? []).filter((p) => p.in === "query");
    const content = op.requestBody?.content ?? {};
    const body = content["application/json"]?.schema;
    const props = deref(body)?.properties ?? {};
    const required = deref(body)?.required ?? [];
    const args = [
      ...query.map((p) => ({ name: p.name, schema: p.schema, required: p.required, in: "query" })),
      ...Object.entries(props).map(([name, schema]) => ({ name, schema, required: required.includes(name), in: "body" })),
    ].sort((a, b) => (b.required ? 1 : 0) - (a.required ? 1 : 0));
    const ok = op.responses["2XX"]?.content ?? {};
    if (content[binary] || ok[binary]) throw new Error(`${id} carries object data`);
    calls.push({
      name: NAMES[id], method: m.toUpperCase(), path, inPath, args, summary: op.summary, hasBody: !!body,
      result: ok["application/json"]?.schema,
    });
  }

// ------------------------------------------------------------ TypeScript types
const ts = (s) => {
  if (!s) return "unknown";
  if (s.$ref) return ref(s);
  if (s.allOf) return s.allOf.map(ts).join(" & ");
  if (s.enum) return s.enum.map((e) => JSON.stringify(e)).join(" | ");
  if (Array.isArray(s.type)) return s.type.map((t) => ts({ ...s, type: t })).join(" | ");
  if (s.type === "array") return `Array<${ts(s.items)}>`;
  if (s.properties) return `{ ${Object.entries(s.properties).map(([k, v]) => `${k}${s.required?.includes(k) ? "" : "?"}: ${ts(v)}`).join("; ")} }`;
  if (s.additionalProperties) return `Record<string, ${ts(s.additionalProperties)}>`;
  return { integer: "number", number: "number", boolean: "boolean", string: "string", null: "null", object: "Record<string, unknown>" }[s.type] ?? "unknown";
};
const optional = (c) => c.args.every((a) => !a.required);
const HEAD = "Written by clients/generate.mjs from docs/api/openapi.json.";
const dts = `// ${HEAD}
${Object.entries(api.components.schemas).map(([n, s]) => `export type ${n} = ${ts(s)};`).join("\n")}

export interface Calls {
${calls.map((c) => {
  const p = c.inPath.map((x) => `${x}: string`);
  if (c.args.length) p.push(`args${optional(c) ? "?" : ""}: { ${c.args.map((a) => `${a.name}${a.required ? "" : "?"}: ${a.name === "overwrite" ? "boolean" : ts(a.schema)}`).join("; ")} }`);
  return `  /** ${c.summary} */\n  ${c.name}(${p.join(", ")}): Promise<${c.result ? ts(c.result) : "any"}>;`;
}).join("\n")}
}
`;

// ------------------------------------------------------------------ JavaScript
const js = `// ${HEAD}
// name: [method, path, arguments in the query]
export const calls = {
${calls.map((c) => `  ${c.name}: [${JSON.stringify(c.method)}, ${JSON.stringify(c.path)}, ${JSON.stringify(c.args.filter((a) => a.in === "query").map((a) => a.name))}],`).join("\n")}
};
`;

// ---------------------------------------------------------------------- Python
const snake = (s) => s.replace(/[A-Z]/g, (c) => `_${c.toLowerCase()}`);
const py = (s) => {
  s = deref(s) ?? {};
  const t = Array.isArray(s.type) ? s.type.find((x) => x !== "null") : s.type;
  return { integer: "int", number: "float", boolean: "bool", string: "str", array: "list", object: "dict" }[t] ?? "Any";
};
const python = `# ${HEAD}
from typing import Any

_UNSET: Any = object()


class Calls:
    def _call(self, method, path, query=None, body=None) -> Any:
        raise NotImplementedError
${calls.map((c) => {
  const word = (n) => (n === "id" ? "id_" : n);
  const typed = (a) => (a.name === "overwrite" ? "bool" : py(a.schema));
  const params = ["self", ...c.inPath.map((p) => `${word(p)}: str`)];
  if (c.args.length) params.push("*", ...c.args.map((a) => `${word(a.name)}: ${typed(a)}${a.required ? "" : " = _UNSET"}`));
  const dict = (where) => `{${c.args.filter((a) => a.in === where).map((a) => `"${a.name}": ${word(a.name)}`).join(", ")}}`;
  const pass = [`"${c.method}"`, `("${c.path}", ${c.inPath.map(word).join(", ")}${c.inPath.length ? "," : ""})`.replace(", ,", ",").replace(", )", ",)")];
  if (c.args.some((a) => a.in === "query")) pass.push(`query=${dict("query")}`);
  if (c.hasBody) pass.push(`body=${dict("body")}`);
  return `
    def ${snake(c.name)}(${params.join(", ")}) -> ${c.result ? "dict" : "Any"}:
        """${c.summary}${c.summary.endsWith("?") ? "" : "."}"""
        return self._call(${pass.join(", ")})`;
}).join("\n")}
`;

let stale = false;
const files = [["js/calls.js", js], ["js/calls.d.ts", dts], ["python/noglobe/calls.py", python], ...typed(api, calls, HEAD)];
for (const [f, text] of files) {
  const at = `${root}clients/${f}`;
  let old = "";
  try { old = readFileSync(at, "utf8"); } catch {}
  // gofmt lines up what was generated: gofmt -w clients/go
  const plain = (s) => (f.endsWith(".go") ? s.replace(/\s+/g, " ") : s);
  if (plain(old) === plain(text)) continue;
  if (process.argv.includes("--check")) { console.error(`${f} is out of date: run node clients/generate.mjs`); stale = true; } else {
    mkdirSync(dirname(at), { recursive: true });
    writeFileSync(at, text);
  }
}
process.exit(stale ? 1 : 0);
