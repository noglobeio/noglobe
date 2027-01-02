// Writes openapi.json from the compact list below.
// A server test (tests/auth.rs) checks that every protected route is listed.
import { writeFileSync } from "node:fs";

const S = (props, required = Object.keys(props)) => ({ type: "object", required, properties: props });
const str = { type: "string" }, bool = { type: "boolean" }, int = { type: "integer" };
const list = (items) => ({ type: "array", items });
const time = { type: "integer", description: "Unix seconds" };
const tags = { type: "object", additionalProperties: str };
const maybe = (t, description) => ({ type: [t, "null"], ...(description ? { description } : {}) });
const oneOf = (...e) => ({ type: "string", enum: e });

const schemas = {
  Error: S({ error: { type: "string", description: "Stable code, e.g. AccessDenied" }, message: str }),
  Session: S({ status: oneOf("ok", "mfa_required", "mfa_enrollment_required"), user: str, csrf_token: str }),
  SessionInfo: S({ user: str, is_root: bool, permissions: { ...list(str), description: "Actions on users and the deployment, such as iam:CreateUser, that work on at least one resource. Empty until the second factor is done" }, status: oneOf("ok", "mfa_required", "mfa_enrollment_required"), mfa_enrolled: bool, has_password: bool, csrf_token: str, expires_at_unix: time, idle_timeout_secs: int }),
  AccessKey: S({ access_key_id: str, owner: str, status: oneOf("active", "inactive"), created_at: time, expires_at: { type: ["integer", "null"] }, service_account: bool, description: str }),
  NewAccessKey: { allOf: [{ $ref: "#/components/schemas/AccessKey" }, S({ secret_key: { type: "string", description: "Returned only here" } })] },
  User: S({ name: str, is_root: bool, status: oneOf("active", "disabled"), created_at: time, mfa_enabled: bool, groups: list(str), policies: list(str), locked: bool, password_set: bool }),
  UserDetail: { allOf: [{ $ref: "#/components/schemas/User" }, S({ is_self: bool, can_manage: { ...bool, description: "False if this user has administrative rights that the caller lacks" }, session_count: int, access_keys: list({ $ref: "#/components/schemas/AccessKey" }) })] },
  Group: S({ name: str, created_at: time, members: list(str), policies: list(str) }),
  Bucket: S({ name: str, created_at: time, objects: int, bytes: int, has_policy: bool, public: { type: ["string", "null"], enum: ["all", "some", null], description: "Readable without an account: everything, or something in it" } }),
  Link: S({ id: str, key: str, by: str, created_at: time, expires_at: time, download: bool, address: { type: ["string", "null"], description: "Path and query of the link, for its creator and root" } }),
  LifecycleRule: S({ id: str, enabled: bool, prefix: str, larger_than: { type: ["integer", "null"] }, smaller_than: { type: ["integer", "null"] }, expire_days: { type: ["integer", "null"] }, expire_date: { type: ["integer", "null"], description: "Unix seconds, midnight UTC" }, expire_markers: bool, noncurrent_days: { type: ["integer", "null"] }, noncurrent_keep: { type: ["integer", "null"] }, abort_days: { type: ["integer", "null"] }, tags: { ...tags, description: "Only objects with all of these tags" } }, ["id", "enabled", "prefix"]),
  CorsRule: S({ id: str, origins: list(str), methods: list(str), headers: list(str), expose: list(str), max_age: maybe("integer", "Seconds") }, ["origins", "methods"]),
  Queue: S({ waiting: { ...int, description: "Events that are not sent yet" }, lost: { ...int, description: "Events dropped because too many were waiting" }, error: maybe("string", "Why the last attempt failed"), since: maybe("integer", "Unix seconds"), syncing: { ...bool, description: "Existing objects are being copied" } }, ["waiting", "lost"]),
  NotificationRule: S({ id: str, target: { ...str, description: "Name of a web hook" }, events: { ...list(str), description: "Such as s3:ObjectCreated:*" }, prefix: str, suffix: str, queue: { $ref: "#/components/schemas/Queue" } }, ["id", "target", "events"]),
  ReplicationRule: S({ id: str, enabled: bool, target: { ...str, description: "Name of an S3 server" }, bucket: { ...str, description: "Bucket on that server" }, prefix: str, deletes: { ...bool, description: "Also delete there what is deleted here" }, existing: { ...bool, description: "Copy the objects that exist already" }, queue: { $ref: "#/components/schemas/Queue" } }, ["id", "enabled", "target", "bucket"]),
  Target: S({ name: str, kind: oneOf("webhook", "s3"), url: str, region: str, access_key: str, has_secret: bool, ca: { ...str, description: "Certificate authority in PEM format; empty: the public ones" }, buckets: { ...list(str), description: "Buckets that use it" } }),
  DiskCheck: S({ started_at: maybe("integer", "Unix seconds; null: requested, not begun"), finished_at: maybe("integer", "Unix seconds; null: running"), chunks: int, bytes: int, replaced: { ...int, description: "Bad copies that are replaced from good ones" }, lost: { ...int, description: "Bad copies without a good one" }, lost_objects: list(str), stopped: maybe("string", "Why the check ended early") }),
  ObjectVersion: S({ id: str, latest: bool, marker: bool, size: { type: ["integer", "null"] }, etag: { type: ["string", "null"] }, modified: time, legal_hold: bool, retention: { oneOf: [{ type: "null" }, S({ mode: oneOf("GOVERNANCE", "COMPLIANCE"), until: time })] } }),
  Provider: S({ id: str, display_name: str, enabled: bool, issuer: str, client_id: str, client_secret: { type: "string", description: "Write only; leave out to keep it" }, scopes: list(str), username_claim: str, groups_claim: { type: ["string", "null"] }, group_mappings: { type: "object", additionalProperties: list(str) }, default_groups: list(str), create_users: { ...bool, description: "Create an account at the first sign-in" }, remove_client_secret: { ...bool, description: "Only when changing a provider" } }, ["display_name", "enabled", "issuer", "client_id", "scopes", "username_claim", "create_users"]),
  Cluster: S({
    mode: oneOf("standalone", "distributed"), node: int, leader: { type: ["integer", "null"] },
    voters: S({ total: int, online: int, needed: int }),
    nodes: list(S({ id: int, address: { type: ["string", "null"] }, role: oneOf("leader", "follower", "joining", "not a member"), online: bool, this: bool })),
    disks: list(S({ id: str, node: { type: ["integer", "null"] }, status: oneOf("online", "missing", "lost"), in_use: bool, size_bytes: { type: ["integer", "null"] }, free_bytes: { type: ["integer", "null"] }, accepts_data: { type: ["boolean", "null"], description: "False if too little space is left for new data" } })),
    repair: S({ queued: int, more: bool }),
    scrub: S({ days: { ...int, description: "Every disk is checked so often; 0: never" }, disks: { type: "object", additionalProperties: { $ref: "#/components/schemas/DiskCheck" }, description: "By disk id" } }),
    rebalance: S({ running: bool, started_at: maybe("integer"), finished_at: maybe("integer"), checked: int, moved: int, bytes: int, failed: int, waiting: maybe("string", "Why it does not go on at the moment") }),
  }),
};
const ref = (n) => ({ $ref: `#/components/schemas/${n}` });
const doc = { document: { type: "string", description: "The JSON policy document as a string" } };
const status = (...e) => S({ status: oneOf(...e) });

const targetBody = { kind: oneOf("webhook", "s3"), url: str, region: str, access_key: str, secret: { ...str, description: "Secret key, or what web hook calls are signed with. Write only; leave out to keep it" }, ca: str };

// tag, method, path, summary, body, response, query
const R = [
  ["Sign-in", "post", "/auth/login", "Sign in with a password", S({ user: str, password: str }), ref("Session")],
  ["Sign-in", "post", "/auth/mfa", "Complete sign-in with a second factor", S({ code: str, recovery_code: str }, []), ref("Session")],
  ["Sign-in", "post", "/auth/mfa/enroll/start", "Begin two-factor enrollment", S({ current_password: str }, []), S({ secret: str, otpauth_uri: str, enrollment_token: str })],
  ["Sign-in", "post", "/auth/mfa/enroll/finish", "Confirm two-factor enrollment", S({ enrollment_token: str, code: str }), S({ status: str, recovery_codes: list(str) })],
  ["Sign-in", "get", "/auth/session", "Who is signed in, and what they may administer", null, ref("SessionInfo")],
  ["Sign-in", "post", "/auth/logout", "Sign out"],
  ["Sign-in", "post", "/auth/password", "Change your password", S({ current_password: str, new_password: str })],
  ["Sign-in", "get", "/auth/providers", "Providers offered on the sign-in page"],
  ["Sign-in", "post", "/auth/sso/{id}/start", "Begin single sign-on", null, S({ authorization_url: str })],
  ["Sign-in", "get", "/auth/sso/{id}/callback", "Return address for the provider"],
  ["Buckets", "get", "/buckets", "List buckets", null, S({ buckets: list(ref("Bucket")), can_create: bool })],
  ["Buckets", "post", "/buckets", "Create a bucket", S({ name: str, versioning: bool, object_lock: bool, encryption: bool }, ["name"])],
  ["Buckets", "get", "/buckets/{bucket}", "Details of a bucket"],
  ["Buckets", "delete", "/buckets/{bucket}", "Delete an empty bucket"],
  ["Buckets", "get", "/buckets/{bucket}/policy", "Read the bucket policy", null, S({ document: { type: ["string", "null"] } })],
  ["Buckets", "put", "/buckets/{bucket}/policy", "Replace the bucket policy", S(doc)],
  ["Buckets", "delete", "/buckets/{bucket}/policy", "Remove the bucket policy"],
  ["Buckets", "put", "/buckets/{bucket}/versioning", "Turn versioning on or suspend it", S({ enabled: bool })],
  ["Buckets", "put", "/buckets/{bucket}/encryption", "Encrypt new objects on disk", S({ enabled: bool })],
  ["Buckets", "put", "/buckets/{bucket}/object-lock", "Turn object lock on, or change the default retention", S({ default: { oneOf: [{ type: "null" }, S({ mode: oneOf("GOVERNANCE", "COMPLIANCE"), period: int, years: bool })] } })],
  ["Buckets", "get", "/buckets/{bucket}/lifecycle", "Read the lifecycle rules", null, S({ rules: list(ref("LifecycleRule")) })],
  ["Buckets", "put", "/buckets/{bucket}/lifecycle", "Replace the lifecycle rules; an empty list removes them", S({ rules: list(ref("LifecycleRule")) })],
  ["Buckets", "put", "/buckets/{bucket}/tags", "Replace the tags of a bucket", S({ tags })],
  ["Buckets", "put", "/buckets/{bucket}/cors", "Replace the rules for web pages of other origins; an empty list removes them", S({ rules: list(ref("CorsRule")) })],
  ["Notifications and replication", "get", "/buckets/{bucket}/notifications", "Read the notification rules and what waits to be sent", null, S({ rules: list(ref("NotificationRule")), targets: list(str) })],
  ["Notifications and replication", "put", "/buckets/{bucket}/notifications", "Replace the notification rules; the field queue is ignored", S({ rules: list(ref("NotificationRule")) })],
  ["Notifications and replication", "get", "/buckets/{bucket}/replication", "Read the replication rules and what waits to be sent", null, S({ rules: list(ref("ReplicationRule")), targets: list(str) })],
  ["Notifications and replication", "put", "/buckets/{bucket}/replication", "Replace the replication rules; the field queue is ignored", S({ rules: list(ref("ReplicationRule")) })],
  ["Notifications and replication", "post", "/buckets/{bucket}/replication/sync", "Copy all objects again that the other side does not have", S({ id: { ...str, description: "Id of the rule" } })],
  ["Notifications and replication", "get", "/admin/targets", "List web hooks and S3 servers", null, S({ targets: list(ref("Target")) })],
  ["Notifications and replication", "post", "/admin/targets", "Add a web hook or an S3 server", S({ name: str, ...targetBody }, ["name", "kind", "url"])],
  ["Notifications and replication", "put", "/admin/targets/{name}", "Change a target", S(targetBody, ["kind", "url"])],
  ["Notifications and replication", "delete", "/admin/targets/{name}", "Remove a target that no bucket uses"],
  ["Notifications and replication", "post", "/admin/targets/{name}/test", "Try to reach a target with its credentials", null, S({ ok: bool, message: str })],
  ["Objects", "put", "/buckets/{bucket}/object/tags", "Replace the tags of an object", S({ tags }), null, { "key!": "Object key" }],
  ["Objects", "get", "/buckets/{bucket}/versions", "Versions of one object, newest first", null, S({ versions: list(ref("ObjectVersion")), more: bool }), { "key!": "Object key" }],
  ["Objects", "post", "/buckets/{bucket}/versions", "Make a version the current one, or delete it for good", S({ key: str, id: str, action: oneOf("restore", "delete") })],
  ["Objects", "get", "/buckets/{bucket}/deleted", "Objects hidden by a delete marker", null, S({ entries: list(S({ key: str, id: str, deleted_at: time })), next: { type: ["string", "null"] } }), { prefix: "Only keys that begin with this", after: "Continue after this key" }],
  ["Objects", "post", "/buckets/{bucket}/undelete", "Bring a deleted object back", S({ key: str, id: { type: "string", description: "Id of the delete marker" } })],
  ["Objects", "get", "/buckets/{bucket}/objects", "List one folder level", null, null, { prefix: "Folder, ending in /", after: "Continue after this entry" }],
  ["Sharing", "get", "/buckets/{bucket}/sharing", "What people without an account can read", null, S({ enabled: bool, base: { type: ["string", "null"] }, public: list(S({ path: str, address: str, by: str, at: time })), links: list(ref("Link")), can_publish_all: bool }), { key: "Only links to this object" }],
  ["Sharing", "put", "/buckets/{bucket}/sharing/public", "Make an object, a folder or the bucket public or private", S({ path: { type: "string", description: "Object key, folder with a / at the end, or empty for the bucket" }, public: bool }), S({ address: str })],
  ["Sharing", "post", "/buckets/{bucket}/sharing/links", "Create a link to an object", S({ key: str, seconds: int, download: bool }), ref("Link")],
  ["Sharing", "delete", "/buckets/{bucket}/sharing/links", "End a link", null, null, { "id!": "Id of the link" }],
  ["Objects", "get", "/buckets/{bucket}/object", "Details of an object", null, null, { "key!": "Object key" }],
  ["Objects", "put", "/buckets/{bucket}/object", "Upload an object (the body is its content)", "binary", S({ etag: str }), { "key!": "Object key", overwrite: "true to replace an existing object", expires_in: "Seconds to keep the object, 60 to 315360000; then it is deleted. Without it, it stays" }],
  ["Objects", "get", "/buckets/{bucket}/download", "Download an object", null, "binary", { "key!": "Object key", version: "Version id; without it, the current one" }],
  ["Objects", "get", "/buckets/{bucket}/preview", "Content for safe display in a browser", null, "binary", { "key!": "Object key" }],
  ["Objects", "post", "/buckets/{bucket}/delete", "Delete up to 1000 keys, or a folder: repeat it while more is true", S({ keys: list(str), prefix: { ...str, description: "Folder, ending in /" } }, []), S({ deleted: int, more: bool })],
  ["Objects", "get", "/buckets/{bucket}/uploads", "Unfinished multipart uploads"],
  ["Objects", "post", "/buckets/{bucket}/uploads", "Begin to upload a large object in parts", S({ key: str, content_type: str, overwrite: bool, expires_in: { ...int, description: "Seconds to keep the object" } }, ["key"]), S({ id: str })],
  ["Objects", "put", "/buckets/{bucket}/uploads/part", "Upload one part (the body is its content): 5 MiB to 5 GiB, the last may be smaller", "binary", S({ etag: str }), { "key!": "Object key", "id!": "Upload id", "part!": "Number of the part, 1 to 10000" }],
  ["Objects", "post", "/buckets/{bucket}/uploads/complete", "Make an object of the parts", S({ key: str, id: str, parts: list(S({ part: int, etag: str })), overwrite: bool }, ["key", "id", "parts"]), S({ etag: str })],
  ["Objects", "delete", "/buckets/{bucket}/uploads", "Abort a multipart upload", null, null, { "key!": "Object key", "id!": "Upload id" }],
  ["Users", "get", "/iam/users", "List users", null, S({ users: list(ref("User")) })],
  ["Users", "post", "/iam/users", "Create a user", S({ name: str, password: str, policies: list(str), groups: list(str) }, ["name"])],
  ["Users", "get", "/iam/users/{name}", "Details of a user", null, ref("UserDetail")],
  ["Users", "delete", "/iam/users/{name}", "Delete a user"],
  ["Users", "post", "/iam/users/{name}/status", "Enable or disable a user", status("active", "disabled")],
  ["Users", "post", "/iam/users/{name}/password", "Set a user's password", S({ password: str })],
  ["Users", "post", "/iam/users/{name}/mfa/reset", "Remove a user's second factor"],
  ["Users", "post", "/iam/users/{name}/policies", "Attach a policy", S({ policy: str })],
  ["Users", "delete", "/iam/users/{name}/policies/{policy}", "Detach a policy"],
  ["Users", "get", "/iam/users/{name}/sessions", "Open sessions of a user"],
  ["Users", "delete", "/iam/sessions/{id}", "End a session"],
  ["Access keys", "get", "/iam/users/{name}/keys", "List a user's access keys", null, S({ access_keys: list(ref("AccessKey")) })],
  ["Access keys", "post", "/iam/users/{name}/keys", "Create an access key or service account", S({ description: str, expires_in_days: int, policy: str }, []), ref("NewAccessKey")],
  ["Access keys", "post", "/iam/keys/{id}/status", "Enable or disable a key", status("active", "inactive")],
  ["Access keys", "delete", "/iam/keys/{id}", "Delete a key"],
  ["Groups", "get", "/iam/groups", "List groups", null, S({ groups: list(ref("Group")) })],
  ["Groups", "post", "/iam/groups", "Create a group", S({ name: str })],
  ["Groups", "get", "/iam/groups/{name}", "Details of a group", null, ref("Group")],
  ["Groups", "delete", "/iam/groups/{name}", "Delete a group"],
  ["Groups", "post", "/iam/groups/{name}/members", "Add a member", S({ user: str })],
  ["Groups", "delete", "/iam/groups/{name}/members/{user}", "Remove a member"],
  ["Groups", "post", "/iam/groups/{name}/policies", "Attach a policy", S({ policy: str })],
  ["Groups", "delete", "/iam/groups/{name}/policies/{policy}", "Detach a policy"],
  ["Policies", "get", "/iam/policies", "List policies"],
  ["Policies", "post", "/iam/policies", "Create or change a policy", S({ name: str, ...doc })],
  ["Policies", "get", "/iam/policies/{name}", "A policy with its versions"],
  ["Policies", "delete", "/iam/policies/{name}", "Delete a policy"],
  ["Policies", "post", "/iam/policy-check", "Check a document without saving", S(doc), S({ valid: bool, path: str, message: str }, ["valid"])],
  ["Policies", "get", "/iam/policy-catalogue", "Known actions, conditions and operators"],
  ["Policies", "post", "/iam/simulate", "Would this request be allowed?", S({ user: str, action: str, resource: str, context: { type: "object", additionalProperties: list(str) } }, ["user", "action", "resource"]), S({ allowed: bool, reason: str, matched: list({ type: "object" }) })],
  ["Single sign-on", "get", "/iam/identity-providers", "List providers"],
  ["Single sign-on", "post", "/iam/identity-providers", "Add a provider", ref("Provider")],
  ["Single sign-on", "get", "/iam/identity-providers/{id}", "A provider", null, ref("Provider")],
  ["Single sign-on", "put", "/iam/identity-providers/{id}", "Change a provider", ref("Provider")],
  ["Single sign-on", "delete", "/iam/identity-providers/{id}", "Remove a provider"],
  ["Single sign-on", "post", "/iam/identity-provider-test", "Read a provider's configuration", S({ issuer: str })],
  ["Security", "get", "/security/overview", "Findings for the security center"],
  ["Security", "get", "/security/keys", "Every access key", null, S({ keys: list(ref("AccessKey")) })],
  ["Security", "get", "/security/sessions", "Every open session"],
  ["Cluster", "get", "/system/info", "Version and disks of this node"],
  ["Cluster", "get", "/cluster", "Nodes, disks and repairs", null, ref("Cluster")],
  ["Cluster", "post", "/cluster/lost-disks", "Declare a missing disk lost", S({ disk_id: str })],
  ["Cluster", "delete", "/cluster/nodes/{id}", "Remove a stopped node"],
  ["Cluster", "post", "/cluster/scrub", "Check all stored data now"],
  ["Cluster", "post", "/cluster/rebalance", "Start or stop moving data to disks and nodes that were added", S({ running: bool })],
];

// What belongs to a session of the console; access keys have none.
const SESSION = (path) => path.startsWith("/auth/");
const OPEN = new Set(["/auth/login", "/auth/providers", "/auth/sso/{id}/start", "/auth/sso/{id}/callback"]);
const content = (b) => (b === "binary" ? { "application/octet-stream": { schema: { type: "string", format: "binary" } } } : { "application/json": { schema: b } });
const paths = {};
for (const [tag, method, path, summary, body, response, query] of R) {
  const parameters = [...path.matchAll(/\{(\w+)\}/g)].map((m) => ({ name: m[1], in: "path", required: true, schema: str }));
  for (const [q, description] of Object.entries(query ?? {})) parameters.push({ name: q.replace("!", ""), in: "query", required: q.endsWith("!"), description, schema: q === "part!" ? int : str });
  (paths[path] ??= {})[method] = {
    tags: [tag], summary, operationId: `${method}${path.replace(/\{(\w+)\}/g, "$1").replace(/[^a-z]+(\w)/gi, (_, c) => c.toUpperCase())}`,
    ...(parameters.length ? { parameters } : {}),
    ...(body ? { requestBody: { required: true, content: content(body) } } : {}),
    ...(OPEN.has(path) ? { security: [] } : SESSION(path) ? { security: [method === "get" ? { session: [] } : { session: [], csrf: [] }] } : method === "get" ? {} : { security: [{ session: [], csrf: [] }, { accessKey: [] }] }),
    responses: { "2XX": { description: "Success", ...(response ? { content: content(response) } : {}) }, "4XX": { description: "Refused", content: content(ref("Error")) } },
  };
}
const spec = {
  openapi: "3.1.0",
  info: { title: "noglobe management API", version: "0.10.1", description: "Buckets, people, keys and the cluster. The web console uses it with a session, programs with an access key whose own policy allows it. Applications store objects through the S3 API." },
  servers: [{ url: "/_noglobe/v1" }],
  security: [{ session: [] }, { accessKey: [] }],
  tags: [...new Set(R.map((r) => r[0]))].map((name) => ({ name })),
  paths,
  components: { schemas, securitySchemes: { session: { type: "apiKey", in: "cookie", name: "__Host-noglobe_session" }, csrf: { type: "apiKey", in: "header", name: "X-CSRF-Token" }, accessKey: { type: "apiKey", in: "header", name: "Authorization", description: "AWS Signature Version 4 for the service s3, over the full path /_noglobe/v1/…, with the SHA-256 of the body in x-amz-content-sha256. What administers people or the deployment needs a key with a policy of its own that allows the iam: or admin: action" } } },
};
writeFileSync(new URL("openapi.json", import.meta.url), JSON.stringify(spec, null, 1) + "\n");
console.log(`${R.length} operations`);
