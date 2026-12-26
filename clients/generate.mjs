// Writes the calls of the client libraries from docs/api/openapi.json.
//   node clients/generate.mjs          write
//   node clients/generate.mjs --check  fail if something would change
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { typed } from "./typed.mjs";
const root = new URL("..", import.meta.url).pathname;
const api = JSON.parse(readFileSync(`${root}docs/api/openapi.json`, "utf8"));

// Handled by the hand-written part, or only useful to a browser.
const SKIP = ["POST /auth/login", "POST /auth/mfa", "POST /auth/logout", "POST /auth/sso/{id}/start", "GET /auth/sso/{id}/callback", "GET /buckets/{bucket}/preview"];
const NAMES = {
  "POST /auth/mfa/enroll/start": "startMfaEnrollment", "POST /auth/mfa/enroll/finish": "finishMfaEnrollment", "GET /auth/session": "getSession",
  "POST /auth/password": "changePassword", "GET /auth/providers": "listSignInProviders",
  "GET /buckets": "listBuckets", "POST /buckets": "createBucket", "GET /buckets/{bucket}": "getBucket", "DELETE /buckets/{bucket}": "deleteBucket",
  "GET /buckets/{bucket}/policy": "getBucketPolicy", "PUT /buckets/{bucket}/policy": "putBucketPolicy", "DELETE /buckets/{bucket}/policy": "deleteBucketPolicy",
  "GET /buckets/{bucket}/objects": "listObjects", "GET /buckets/{bucket}/object": "getObjectDetails", "PUT /buckets/{bucket}/object": "putObject",
  "GET /buckets/{bucket}/download": "getObject", "POST /buckets/{bucket}/delete": "deleteObjects",
  "GET /buckets/{bucket}/sharing": "getSharing", "PUT /buckets/{bucket}/sharing/public": "setPublic", "POST /buckets/{bucket}/sharing/links": "createLink", "DELETE /buckets/{bucket}/sharing/links": "endLink",
  "GET /buckets/{bucket}/uploads": "listUploads", "POST /buckets/{bucket}/uploads": "beginUpload", "PUT /buckets/{bucket}/uploads/part": "uploadPart", "POST /buckets/{bucket}/uploads/complete": "completeUpload", "DELETE /buckets/{bucket}/uploads": "abortUpload",
  "PUT /buckets/{bucket}/versioning": "setBucketVersioning", "PUT /buckets/{bucket}/encryption": "setBucketEncryption", "PUT /buckets/{bucket}/object-lock": "setBucketObjectLock",
  "GET /buckets/{bucket}/lifecycle": "getBucketLifecycle", "PUT /buckets/{bucket}/lifecycle": "putBucketLifecycle",
  "PUT /buckets/{bucket}/tags": "putBucketTags", "PUT /buckets/{bucket}/cors": "putBucketCors", "PUT /buckets/{bucket}/object/tags": "putObjectTags",
  "GET /buckets/{bucket}/notifications": "getBucketNotifications", "PUT /buckets/{bucket}/notifications": "putBucketNotifications",
  "GET /buckets/{bucket}/replication": "getBucketReplication", "PUT /buckets/{bucket}/replication": "putBucketReplication", "POST /buckets/{bucket}/replication/sync": "syncBucketReplication",
  "GET /admin/targets": "listTargets", "POST /admin/targets": "createTarget", "PUT /admin/targets/{name}": "putTarget", "DELETE /admin/targets/{name}": "deleteTarget", "POST /admin/targets/{name}/test": "testTarget",
  "POST /cluster/scrub": "checkDisks", "POST /cluster/rebalance": "rebalance",
  "GET /buckets/{bucket}/versions": "listObjectVersions", "POST /buckets/{bucket}/versions": "changeObjectVersion",
  "GET /buckets/{bucket}/deleted": "listDeletedObjects", "POST /buckets/{bucket}/undelete": "undeleteObject",
  "GET /iam/users": "listUsers", "POST /iam/users": "createUser", "GET /iam/users/{name}": "getUser", "DELETE /iam/users/{name}": "deleteUser",
  "POST /iam/users/{name}/status": "setUserStatus", "POST /iam/users/{name}/password": "setUserPassword", "POST /iam/users/{name}/mfa/reset": "resetUserMfa",
  "POST /iam/users/{name}/policies": "attachUserPolicy", "DELETE /iam/users/{name}/policies/{policy}": "detachUserPolicy", "GET /iam/users/{name}/sessions": "listUserSessions",
  "DELETE /iam/sessions/{id}": "endSession", "GET /iam/users/{name}/keys": "listUserKeys", "POST /iam/users/{name}/keys": "createKey",
  "POST /iam/keys/{id}/status": "setKeyStatus", "DELETE /iam/keys/{id}": "deleteKey",
  "GET /iam/groups": "listGroups", "POST /iam/groups": "createGroup", "GET /iam/groups/{name}": "getGroup", "DELETE /iam/groups/{name}": "deleteGroup",
  "POST /iam/groups/{name}/members": "addGroupMember", "DELETE /iam/groups/{name}/members/{user}": "removeGroupMember",
  "POST /iam/groups/{name}/policies": "attachGroupPolicy", "DELETE /iam/groups/{name}/policies/{policy}": "detachGroupPolicy",
  "GET /iam/policies": "listPolicies", "POST /iam/policies": "putPolicy", "GET /iam/policies/{name}": "getPolicy", "DELETE /iam/policies/{name}": "deletePolicy",
  "POST /iam/policy-check": "checkPolicy", "GET /iam/policy-catalogue": "getPolicyCatalogue", "POST /iam/simulate": "simulate",
  "GET /iam/identity-providers": "listIdentityProviders", "POST /iam/identity-providers": "createIdentityProvider", "GET /iam/identity-providers/{id}": "getIdentityProvider",
  "PUT /iam/identity-providers/{id}": "putIdentityProvider", "DELETE /iam/identity-providers/{id}": "deleteIdentityProvider", "POST /iam/identity-provider-test": "testIdentityProvider",
  "GET /security/overview": "getSecurityOverview", "GET /security/keys": "listAllKeys", "GET /security/sessions": "listAllSessions",
  "GET /system/info": "getSystemInfo", "GET /cluster": "getCluster", "POST /cluster/lost-disks": "declareDiskLost", "DELETE /cluster/nodes/{id}": "removeNode",
};

const ref = (s) => s.$ref.split("/").pop();
const deref = (s) => (s?.$ref ? api.components.schemas[ref(s)] : s);
const calls = [];
for (const [path, methods] of Object.entries(api.paths))
  for (const [m, op] of Object.entries(methods)) {
    const id = `${m.toUpperCase()} ${path}`;
    if (SKIP.includes(id)) continue;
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
    calls.push({
      name: NAMES[id], method: m.toUpperCase(), path, inPath, args, summary: op.summary, hasBody: !!body,
      sends: !!content["application/octet-stream"], receives: !!ok["application/octet-stream"], result: ok["application/json"]?.schema,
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
  if (c.sends) p.push("data: Exclude<BodyInit, ReadableStream>");
  return `  /** ${c.summary} */\n  ${c.name}(${p.join(", ")}): Promise<${c.receives ? "Response" : c.result ? ts(c.result) : "any"}>;`;
}).join("\n")}
}
`;

// ------------------------------------------------------------------ JavaScript
const js = `// ${HEAD}
// name: [method, path, arguments in the query, sends data, returns data]
export const calls = {
${calls.map((c) => `  ${c.name}: [${JSON.stringify(c.method)}, ${JSON.stringify(c.path)}, ${JSON.stringify(c.args.filter((a) => a.in === "query").map((a) => a.name))}, ${c.sends}, ${c.receives}],`).join("\n")}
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
from typing import Any, BinaryIO, Union

_UNSET: Any = object()


class Calls:
    def _call(self, method, path, query=None, body=None, data=None, raw=False) -> Any:
        raise NotImplementedError
${calls.map((c) => {
  const word = (n) => (n === "id" ? "id_" : n);
  const typed = (a) => (a.name === "overwrite" ? "bool" : py(a.schema));
  const params = ["self", ...c.inPath.map((p) => `${word(p)}: str`)];
  if (c.sends) params.push("data: Union[bytes, BinaryIO]");
  if (c.args.length) params.push("*", ...c.args.map((a) => `${word(a.name)}: ${typed(a)}${a.required ? "" : " = _UNSET"}`));
  const dict = (where) => `{${c.args.filter((a) => a.in === where).map((a) => `"${a.name}": ${word(a.name)}`).join(", ")}}`;
  const pass = [`"${c.method}"`, `("${c.path}", ${c.inPath.map(word).join(", ")}${c.inPath.length ? "," : ""})`.replace(", ,", ",").replace(", )", ",)")];
  if (c.args.some((a) => a.in === "query")) pass.push(`query=${dict("query")}`);
  if (c.hasBody) pass.push(`body=${dict("body")}`);
  if (c.sends) pass.push("data=data");
  if (c.receives) pass.push("raw=True");
  return `
    def ${snake(c.name)}(${params.join(", ")}) -> ${c.receives ? "Any" : c.result ? "dict" : "Any"}:
        """${c.summary}."""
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
