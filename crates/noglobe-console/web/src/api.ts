// Typed client for the noglobe console API (/_noglobe/v1). The session
// lives in an HttpOnly cookie the page cannot read; the CSRF token is held
// in memory only and sent on every state-changing request.

const BASE = "/_noglobe/v1";
let csrfToken: string | null = null;

export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly retryAfter?: number,
  ) {
    super(message);
  }
}

/** Called when any request finds the session gone. */
let onUnauthenticated: (() => void) | null = null;
export function setUnauthenticatedHandler(fn: () => void) {
  onUnauthenticated = fn;
}

async function request<T>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = { Accept: "application/json" };
  if (method !== "GET") {
    headers["Content-Type"] = "application/json";
    if (csrfToken) headers["X-CSRF-Token"] = csrfToken;
  }
  if (method === "DELETE") delete headers["Content-Type"];
  let res: Response;
  try {
    res = await fetch(BASE + path, {
      method,
      headers,
      credentials: "same-origin",
      cache: "no-store",
      body: method === "POST" || method === "PUT" ? JSON.stringify(body ?? {}) : undefined,
    });
  } catch {
    throw new ApiError(0, "NetworkError", "Cannot reach the server.");
  }
  const data = (await res.json().catch(() => ({}))) as Record<string, unknown>;
  if (typeof data.csrf_token === "string") csrfToken = data.csrf_token;
  if (!res.ok) {
    const code = typeof data.error === "string" ? data.error : "Error";
    const message = typeof data.message === "string" ? data.message : res.statusText;
    if (res.status === 401 && code === "Unauthenticated" && path !== "/auth/session") {
      csrfToken = null;
      onUnauthenticated?.();
    }
    const ra = Number(res.headers.get("Retry-After"));
    throw new ApiError(res.status, code, message, Number.isFinite(ra) && ra > 0 ? ra : undefined);
  }
  return data as T;
}

export type Stage = "ok" | "mfa_required" | "mfa_enrollment_required";

export interface Session {
  user: string;
  is_root: boolean;
  /** Actions on users and the deployment, such as `iam:CreateUser`, that work for this user. */
  permissions: string[];
  status: Stage;
  mfa_enrolled: boolean;
  /** False for people who sign in only through an identity provider. */
  has_password: boolean;
  expires_at_unix: number;
  idle_timeout_secs: number;
  /** Started with `noglobed --try`: everything is deleted when it stops. */
  trial?: boolean;
}

export interface LoginResult {
  status: Stage;
  user: string;
}

export interface EnrollStart {
  secret: string;
  otpauth_uri: string;
  enrollment_token: string;
}

export interface DiskInfo {
  disk_id: string;
  path: string;
  format_version: number;
  superblock: { state: string; [k: string]: unknown };
}

export interface SystemInfo {
  version: string;
  mode: string;
  cluster_id: string;
  disks: DiskInfo[];
  s3_operations_implemented: boolean;
  iam_bootstrapped: boolean;
}

export interface Simulation {
  allowed: boolean;
  reason: string;
  matched: { policy: string; sid: string | null; statement: number; effect: string }[];
}

// ---- IAM administration ------------------------------------------------------

export interface UserSummary {
  name: string;
  is_root: boolean;
  status: "active" | "disabled";
  created_at: number;
  mfa_enabled: boolean;
  groups: string[];
  policies: string[];
  locked: boolean;
  password_set: boolean;
}

export interface AccessKey {
  access_key_id: string;
  owner: string;
  status: "active" | "inactive";
  created_at: number;
  expires_at: number | null;
  service_account: boolean;
  description: string;
}

export interface NewAccessKey extends AccessKey {
  secret_key: string;
}

export interface UserDetail extends UserSummary {
  inline_policies: string[];
  password_changed_at: number | null;
  access_keys: AccessKey[];
  session_count: number;
  external_identity: { provider: string; issuer: string; subject: string; managed_groups: string[]; last_login: number } | null;
  is_self: boolean;
  /** False if this user has rights that the caller lacks. */
  can_manage: boolean;
}

export interface SessionInfo {
  id: string;
  /** Present when sessions of several users are listed. */
  user?: string;
  created_at: number;
  last_seen: number;
  expires_at: number;
  mfa: boolean;
  source_ip: string | null;
  user_agent: string | null;
  current: boolean;
}

export interface GroupSummary {
  name: string;
  created_at: number;
  members: string[];
  policies: string[];
}

export interface GroupDetail extends GroupSummary {
  inline_policies: string[];
}

export interface PolicySummary {
  name: string;
  builtin: boolean;
  created_at: number;
  versions: number;
  updated_at: number | null;
  attached_users: number;
  attached_groups: number;
}

export interface PolicyDetail {
  name: string;
  builtin: boolean;
  created_at: number;
  document: string;
  versions: { created_at: number; document: string }[];
  attached_users: string[];
  attached_groups: string[];
}

/** What can be edited on an identity provider. */
export interface ProviderSettings {
  display_name: string;
  enabled: boolean;
  issuer: string;
  client_id: string;
  scopes: string[];
  username_claim: string;
  groups_claim: string | null;
  /** Provider group → local groups. */
  group_mappings: Record<string, string[]>;
  default_groups: string[];
  create_users: boolean;
}

export interface Provider extends ProviderSettings {
  id: string;
  has_client_secret: boolean;
  created_at: number;
  updated_at: number;
  user_count: number;
  /** Null when the server needs auth.public_url for this address. */
  redirect_uri: string | null;
}

export type ProviderInput = ProviderSettings & { id?: string; client_secret?: string; remove_client_secret?: boolean };

export interface ProviderTest {
  authorization_endpoint: string;
  signing_algorithms: string[];
  signing_keys: number;
  scopes_supported: string[] | null;
}

/** Everything the policy engine understands, for the visual editor. */
export interface PolicyCatalogue {
  services: { name: string; actions: string[] }[];
  operators: string[];
  condition_keys: string[];
  variables: string[];
  max_bytes: number;
}

export type PolicyCheck = { valid: true } | { valid: false; path: string; message: string };

const enc = encodeURIComponent;
type Ok = { status: "ok" };

// ---- Buckets and objects -------------------------------------------------------

export interface BucketSummary {
  name: string;
  created_at: number;
  objects: number;
  bytes: number;
  has_policy: boolean;
  /** Open to people without an account: all of it, or something in it. */
  public: "all" | "some" | null;
}

/** Something people without an account can open. */
export interface PublicPath {
  /** Empty for the whole bucket, with a / at the end for a folder. */
  path: string;
  address: string;
  by: string;
  at: number;
}

export interface ShareLink {
  id: string;
  key: string;
  by: string;
  created_at: number;
  expires_at: number;
  /** Saves the file instead of showing it. */
  download: boolean;
  /** Only for the creator and root. */
  address: string | null;
}

export interface Sharing {
  enabled: boolean;
  /** Address of the S3 API from the configuration; otherwise that of this page. */
  base: string | null;
  public: PublicPath[];
  links: ShareLink[];
  can_publish_all: boolean;
}

type BucketRight = "upload" | "download" | "delete_objects" | "delete_bucket" | "read_policy" | "write_policy" | "list_uploads"
  | "read_tags" | "write_tags" | "read_cors" | "write_cors" | "read_notifications" | "write_notifications" | "read_replication" | "write_replication"
  | "write_versioning" | "write_encryption" | "write_object_lock" | "read_lifecycle" | "write_lifecycle" | "list_versions" | "read_versions" | "delete_versions";

export interface ObjectLock {
  default: { mode: "GOVERNANCE" | "COMPLIANCE"; period: number; years: boolean } | null;
}

export interface LifecycleRule {
  id: string;
  enabled: boolean;
  prefix: string;
  larger_than: number | null;
  smaller_than: number | null;
  expire_days: number | null;
  /** Unix seconds, midnight UTC. */
  expire_date: number | null;
  expire_markers: boolean;
  noncurrent_days: number | null;
  noncurrent_keep: number | null;
  abort_days: number | null;
  /** Only objects with all of these. */
  tags: Tags;
}

export type Tags = Record<string, string>;

/** Which web pages of other origins may use the bucket. */
export interface CorsRule {
  id: string;
  origins: string[];
  methods: string[];
  headers: string[];
  expose: string[];
  max_age: number | null;
}

/** What waits to be sent by a rule. */
export interface Queue {
  waiting: number;
  lost: number;
  error: string | null;
  since: number | null;
  syncing?: boolean;
}

export interface NotificationRule {
  id: string;
  target: string;
  events: string[];
  prefix: string;
  suffix: string;
  queue?: Queue;
}

export interface ReplicationRule {
  id: string;
  enabled: boolean;
  target: string;
  bucket: string;
  prefix: string;
  deletes: boolean;
  existing: boolean;
  queue?: Queue;
}

/** The state of the queue is only reported, never sent. */
const plain = <T extends { queue?: Queue }>(rules: T[]) => rules.map(({ queue: _, ...r }) => r);

export interface ObjectVersion {
  id: string;
  latest: boolean;
  /** A delete marker: no data, hides the versions before it. */
  marker: boolean;
  size: number | null;
  etag: string | null;
  modified: number;
  legal_hold: boolean;
  retention: { mode: string; until: number } | null;
}

export interface DeletedObject {
  key: string;
  /** Id of the delete marker. */
  id: string;
  deleted_at: number;
}

type Durability = { kind: "replicated"; copies: number } | { kind: "erasure-coded"; data: number; parity: number };

export interface BucketDetail extends BucketSummary {
  uploads: number;
  /** May anything be shared, according to the configuration of the server? */
  sharing: boolean;
  region: string;
  durability: Durability;
  /** Of new objects over 1 MiB. */
  durability_large: Durability;
  versioning: "off" | "enabled" | "suspended";
  object_lock: ObjectLock | null;
  encryption: { enabled: boolean; by_server: boolean };
  /** Missing without the permission to read them. */
  tags?: Tags;
  cors?: CorsRule[];
  /** What the signed-in user may do here; the server checks again. */
  can: Record<BucketRight, boolean>;
}

export interface ObjectEntry {
  key: string;
  size: number;
  modified: number;
  /** How the console can show it; null when it can only be downloaded. */
  preview: PreviewKind | null;
  public: boolean;
  /** When the server deletes it by itself. */
  expires_at: number | null;
}

export type PreviewKind = "image" | "video" | "audio" | "pdf" | "text";

export interface ObjectInfo extends ObjectEntry {
  etag: string;
  content_type: string | null;
  encrypted: boolean;
  /** Encrypted with a key that only the client has. */
  customer_key: boolean;
  tags: Tags | null;
  may_tag: boolean;
  /** The path that makes it public: its own, that of a folder, or "" for the bucket. */
  public_by: string | null;
  may_publish: boolean;
  /** Path of its address in the S3 API. */
  address: string;
  headers: Record<string, string>;
  metadata: Record<string, string>;
  checksums: { algorithm: string; value: string }[];
}

export interface UnfinishedUpload {
  id: string;
  key: string;
  started_at: number;
  parts: number;
  bytes: number;
}

const at = (b: string) => `/buckets/${enc(b)}`;

export interface UploadOptions {
  /** Seconds to keep the file; null: until somebody deletes it. */
  keep: number | null;
  overwrite: boolean;
  signal: AbortSignal;
  onProgress: (sent: number) => void;
}

const PART = 64 * 1024 * 1024;
const MAX_PARTS = 10_000;
const PARALLEL_PARTS = 4;
const ATTEMPTS = 5;

/** Streams bytes from disk; XMLHttpRequest because fetch reports no upload progress. */
function sendBlob(path: string, data: Blob, signal: AbortSignal, onProgress: (sent: number) => void): Promise<{ etag: string }> {
  return new Promise((resolve, reject) => {
    const cancelled = () => reject(new ApiError(0, "Cancelled", "Cancelled."));
    if (signal.aborted) return cancelled();
    const x = new XMLHttpRequest();
    const abort = () => x.abort();
    x.open("PUT", `${BASE}${path}`);
    x.setRequestHeader("Content-Type", data.type || "application/octet-stream");
    if (csrfToken) x.setRequestHeader("X-CSRF-Token", csrfToken);
    x.upload.onprogress = (e) => onProgress(e.loaded);
    x.onload = () => {
      let d: { error?: string; message?: string; etag?: string } = {};
      try {
        d = JSON.parse(x.responseText) as typeof d;
      } catch {
        // Not JSON: a proxy or a cut connection; the status says enough.
      }
      if (x.status < 300) return resolve({ etag: d.etag ?? "" });
      if (x.status === 401) onUnauthenticated?.();
      reject(new ApiError(x.status, d.error ?? "Error", d.message ?? `The server answered ${x.status}`));
    };
    x.onerror = () => reject(new ApiError(0, "NetworkError", "The connection was interrupted."));
    x.onabort = cancelled;
    x.onloadend = () => signal.removeEventListener("abort", abort);
    signal.addEventListener("abort", abort);
    x.send(data);
  });
}

async function sendParts(path: string, file: File, o: UploadOptions): Promise<{ part: number; etag: string }[]> {
  const size = Math.max(PART, Math.ceil(file.size / MAX_PARTS));
  const total = Math.ceil(file.size / size);
  const etags = new Array<string>(total);
  const sent = new Map<number, number>();
  let done = 0;
  const report = () => o.onProgress(done + [...sent.values()].reduce((a, b) => a + b, 0));
  // The first failure stops the other parts too.
  const stop = new AbortController();
  const cancel = () => stop.abort();
  o.signal.addEventListener("abort", cancel);
  if (o.signal.aborted) cancel();
  let next = 0;
  const work = async () => {
    while (next < total) {
      const i = next++;
      const data = file.slice(i * size, (i + 1) * size);
      for (let attempt = 1; ; attempt++) {
        try {
          const r = await sendBlob(`${path}&part=${i + 1}`, data, stop.signal, (n) => {
            sent.set(i, n);
            report();
          });
          etags[i] = r.etag;
          break;
        } catch (e) {
          // Only what may pass by itself: no connection, or a busy server.
          const passing = e instanceof ApiError && (e.status === 0 || e.status === 429 || (e.status >= 500 && e.status !== 507));
          if (stop.signal.aborted || !passing || attempt === ATTEMPTS) throw e;
          sent.delete(i);
          await new Promise((r) => setTimeout(r, 1000 * 2 ** (attempt - 1)));
        }
      }
      sent.delete(i);
      done += data.size;
      report();
    }
  };
  try {
    await Promise.all(Array.from({ length: Math.min(PARALLEL_PARTS, total) }, work));
  } catch (e) {
    cancel();
    throw e;
  } finally {
    o.signal.removeEventListener("abort", cancel);
  }
  return etags.map((etag, i) => ({ part: i + 1, etag }));
}

export const buckets = {
  list: () => request<{ buckets: BucketSummary[]; can_create: boolean }>("GET", "/buckets"),
  create: (name: string, o: { versioning: boolean; object_lock: boolean; encryption: boolean }) => request<{ name: string }>("POST", "/buckets", { name, ...o }),
  get: (b: string) => request<BucketDetail>("GET", at(b)),
  remove: (b: string) => request<unknown>("DELETE", at(b)),
  policy: (b: string) => request<{ document: string | null }>("GET", `${at(b)}/policy`),
  putPolicy: (b: string, document: string) => request<unknown>("PUT", `${at(b)}/policy`, { document }),
  deletePolicy: (b: string) => request<unknown>("DELETE", `${at(b)}/policy`),
  setVersioning: (b: string, enabled: boolean) => request<unknown>("PUT", `${at(b)}/versioning`, { enabled }),
  setEncryption: (b: string, enabled: boolean) => request<unknown>("PUT", `${at(b)}/encryption`, { enabled }),
  setObjectLock: (b: string, lock: ObjectLock) => request<unknown>("PUT", `${at(b)}/object-lock`, lock),
  lifecycle: (b: string) => request<{ rules: LifecycleRule[] }>("GET", `${at(b)}/lifecycle`).then((r) => r.rules),
  setLifecycle: (b: string, rules: LifecycleRule[]) => request<unknown>("PUT", `${at(b)}/lifecycle`, { rules }),
  setTags: (b: string, tags: Tags) => request<unknown>("PUT", `${at(b)}/tags`, { tags }),
  setObjectTags: (b: string, key: string, tags: Tags) => request<unknown>("PUT", `${at(b)}/object/tags?key=${enc(key)}`, { tags }),
  setCors: (b: string, rules: CorsRule[]) => request<unknown>("PUT", `${at(b)}/cors`, { rules }),
  notifications: (b: string) => request<{ rules: NotificationRule[]; targets: string[] }>("GET", `${at(b)}/notifications`),
  setNotifications: (b: string, rules: NotificationRule[]) => request<unknown>("PUT", `${at(b)}/notifications`, { rules: plain(rules) }),
  replication: (b: string) => request<{ rules: ReplicationRule[]; targets: string[] }>("GET", `${at(b)}/replication`),
  setReplication: (b: string, rules: ReplicationRule[]) => request<unknown>("PUT", `${at(b)}/replication`, { rules: plain(rules) }),
  /** Send all objects of the bucket again. */
  syncReplication: (b: string, id: string) => request<unknown>("POST", `${at(b)}/replication/sync`, { id }),
  versions: (b: string, key: string) => request<{ versions: ObjectVersion[]; more: boolean }>("GET", `${at(b)}/versions?key=${enc(key)}`),
  changeVersion: (b: string, key: string, id: string, action: "restore" | "delete") => request<unknown>("POST", `${at(b)}/versions`, { key, id, action }),
  /** Objects hidden by a delete marker. */
  deleted: (b: string, after?: string) => request<{ entries: DeletedObject[]; next: string | null }>("GET", `${at(b)}/deleted?after=${enc(after ?? "")}`),
  undelete: (b: string, key: string, id: string) => request<unknown>("POST", `${at(b)}/undelete`, { key, id }),
  /** What is open to others; with a key, the links to that object only. */
  sharing: (b: string, key?: string) => request<Sharing>("GET", `${at(b)}/sharing${key === undefined ? "" : `?key=${enc(key)}`}`),
  setPublic: (b: string, path: string, on: boolean) => request<{ address: string }>("PUT", `${at(b)}/sharing/public`, { path, public: on }),
  createLink: (b: string, link: { key: string; seconds: number; download: boolean }) => request<ShareLink>("POST", `${at(b)}/sharing/links`, link),
  endLink: (b: string, id: string) => request<unknown>("DELETE", `${at(b)}/sharing/links?id=${enc(id)}`),
  objects: (b: string, prefix: string, after?: string) =>
    request<{ entries: (ObjectEntry | { prefix: string; public: boolean })[]; next: string | null }>("GET", `${at(b)}/objects?prefix=${enc(prefix)}&after=${enc(after ?? "")}`),
  object: (b: string, key: string) => request<ObjectInfo>("GET", `${at(b)}/object?key=${enc(key)}`),
  downloadUrl: (b: string, key: string, version?: string) => `${BASE}${at(b)}/download?key=${enc(key)}${version ? `&version=${enc(version)}` : ""}`,
  previewUrl: (b: string, key: string) => `${BASE}${at(b)}/preview?key=${enc(key)}`,
  /** The first `limit` bytes of a text object. */
  previewText: async (b: string, key: string, limit: number): Promise<string> => {
    const r = await fetch(`${BASE}${at(b)}/preview?key=${enc(key)}`, { headers: { Range: `bytes=0-${limit - 1}` }, credentials: "same-origin", cache: "no-store" });
    if (!r.ok) {
      const d = (await r.json().catch(() => ({}))) as { error?: string; message?: string };
      throw new ApiError(r.status, d.error ?? "Error", d.message ?? r.statusText);
    }
    return new TextDecoder().decode(await r.arrayBuffer());
  },
  deleteKeys: (b: string, keys: string[]) => request<{ deleted: number }>("POST", `${at(b)}/delete`, { keys }),
  /** Deletes one batch below `prefix`; repeat while `more` is true. */
  deletePrefix: (b: string, prefix: string) => request<{ deleted: number; more: boolean }>("POST", `${at(b)}/delete`, { prefix }),
  uploads: (b: string) => request<{ uploads: UnfinishedUpload[] }>("GET", `${at(b)}/uploads`).then((r) => r.uploads),
  abortUpload: (b: string, key: string, id: string) => request<unknown>("DELETE", `${at(b)}/uploads?key=${enc(key)}&id=${enc(id)}`),
  /** Large files go in parts: several at a time, and a broken connection costs one part, not everything. */
  upload: async (b: string, key: string, file: File, o: UploadOptions): Promise<void> => {
    if (file.size <= PART) {
      await sendBlob(`${at(b)}/object?key=${enc(key)}&overwrite=${o.overwrite}${o.keep === null ? "" : `&expires_in=${o.keep}`}`, file, o.signal, o.onProgress);
      return;
    }
    const type = file.type || "application/octet-stream";
    const { id } = await request<{ id: string }>("POST", `${at(b)}/uploads`, { key, content_type: type, overwrite: o.overwrite, expires_in: o.keep ?? undefined });
    try {
      const parts = await sendParts(`${at(b)}/uploads/part?key=${enc(key)}&id=${enc(id)}`, file, o);
      await request<unknown>("POST", `${at(b)}/uploads/complete`, { key, id, parts, overwrite: o.overwrite });
    } catch (e) {
      // Not everybody who may upload may also abort; then it stays listed under “Unfinished uploads”.
      await buckets.abortUpload(b, key, id).catch(() => undefined);
      throw e;
    }
  },
};

// ---- Security overview -----------------------------------------------------------

export interface SecurityOverview {
  users: { total: number; with_mfa: number; without_mfa: string[]; locked: string[]; disabled: string[]; external: number };
  keys: { active: number; total: number; old: string[]; root: number };
  sessions: number;
  providers: { total: number; enabled: number };
  /** Buckets that people without an account can read something of. */
  public: { bucket: string; all: boolean }[];
  transport: { tls: boolean; proxied: boolean; loopback: boolean };
  limits: { lockout_threshold: number; lockout_duration_secs: number; idle_timeout_secs: number; session_lifetime_secs: number };
}

export interface ClusterNode {
  id: number;
  address: string | null;
  role: "leader" | "follower" | "joining" | "not a member";
  online: boolean;
  this: boolean;
  version?: string | null;
  disks?: number | null;
  last_seen_secs?: number | null;
}

export interface ClusterDisk {
  id: string;
  node: number | null;
  status: "online" | "missing" | "lost";
  in_use: boolean;
  /** Unknown for disks that cannot be reached. */
  size_bytes: number | null;
  free_bytes: number | null;
  /** False if too little space is left for new data. */
  accepts_data: boolean | null;
}

export interface ClusterInfo {
  mode: "standalone" | "distributed";
  node: number;
  leader: number | null;
  voters: { total: number; online: number; needed: number };
  nodes: ClusterNode[];
  disks: ClusterDisk[];
  repair: { queued: number; more: boolean };
  /** The last or running check of each disk, by its id. */
  scrub: { days: number; disks: Record<string, DiskCheck> };
  rebalance: Rebalance | null;
}

export interface DiskCheck {
  started_at: number | null;
  finished_at: number | null;
  chunks: number;
  bytes: number;
  replaced: number;
  lost: number;
  lost_objects: string[];
  stopped: string | null;
}

export interface Rebalance {
  running: boolean;
  started_at: number | null;
  finished_at: number | null;
  checked: number;
  moved: number;
  bytes: number;
  failed: number;
  waiting: string | null;
}

export interface Target {
  name: string;
  kind: "webhook" | "s3";
  url: string;
  region: string;
  access_key: string;
  has_secret: boolean;
  ca: string;
  buckets: string[];
}

export type TargetInput = { kind: Target["kind"]; url: string; region?: string; access_key?: string; secret?: string; ca?: string };

export const targets = {
  list: () => request<{ targets: Target[] }>("GET", "/admin/targets").then((r) => r.targets),
  create: (t: TargetInput & { name: string }) => request<unknown>("POST", "/admin/targets", t),
  update: (name: string, t: TargetInput) => request<unknown>("PUT", `/admin/targets/${enc(name)}`, t),
  remove: (name: string) => request<unknown>("DELETE", `/admin/targets/${enc(name)}`),
  test: (name: string) => request<{ ok: boolean; message: string }>("POST", `/admin/targets/${enc(name)}/test`),
};

export const cluster = {
  info: () => request<ClusterInfo>("GET", "/cluster"),
  markLost: (disk_id: string) => request<void>("POST", "/cluster/lost-disks", { disk_id }),
  checkDisks: () => request<void>("POST", "/cluster/scrub"),
  rebalance: (running: boolean) => request<void>("POST", "/cluster/rebalance", { running }),
  removeNode: (id: number) => request<void>("DELETE", `/cluster/nodes/${id}`),
};

export const security = {
  overview: () => request<SecurityOverview>("GET", "/security/overview"),
  keys: () => request<{ keys: AccessKey[] }>("GET", "/security/keys").then((r) => r.keys),
  sessions: () => request<{ sessions: SessionInfo[] }>("GET", "/security/sessions").then((r) => r.sessions),
};

export const iam = {
  users: () => request<{ users: UserSummary[] }>("GET", "/iam/users").then((r) => r.users),
  createUser: (b: { name: string; password?: string; policies: string[]; groups: string[] }) => request<Ok>("POST", "/iam/users", b),
  user: (name: string) => request<UserDetail>("GET", `/iam/users/${enc(name)}`),
  deleteUser: (name: string) => request<Ok>("DELETE", `/iam/users/${enc(name)}`),
  setUserStatus: (name: string, status: "active" | "disabled") => request<Ok>("POST", `/iam/users/${enc(name)}/status`, { status }),
  resetPassword: (name: string, password: string) => request<Ok>("POST", `/iam/users/${enc(name)}/password`, { password }),
  resetMfa: (name: string) => request<Ok>("POST", `/iam/users/${enc(name)}/mfa/reset`),
  attachUserPolicy: (name: string, policy: string) => request<Ok>("POST", `/iam/users/${enc(name)}/policies`, { policy }),
  detachUserPolicy: (name: string, policy: string) => request<Ok>("DELETE", `/iam/users/${enc(name)}/policies/${enc(policy)}`),
  keys: (name: string) => request<{ access_keys: AccessKey[] }>("GET", `/iam/users/${enc(name)}/keys`).then((r) => r.access_keys),
  createKey: (name: string, b: { description: string; expires_in_days?: number; policy?: string }) =>
    request<NewAccessKey>("POST", `/iam/users/${enc(name)}/keys`, b),
  deleteKey: (id: string) => request<Ok>("DELETE", `/iam/keys/${enc(id)}`),
  setKeyStatus: (id: string, status: "active" | "inactive") => request<Ok>("POST", `/iam/keys/${enc(id)}/status`, { status }),
  sessions: (name: string) => request<{ sessions: SessionInfo[] }>("GET", `/iam/users/${enc(name)}/sessions`).then((r) => r.sessions),
  revokeSession: (id: string) => request<Ok>("DELETE", `/iam/sessions/${enc(id)}`),
  groups: () => request<{ groups: GroupSummary[] }>("GET", "/iam/groups").then((r) => r.groups),
  createGroup: (name: string) => request<Ok>("POST", "/iam/groups", { name }),
  group: (name: string) => request<GroupDetail>("GET", `/iam/groups/${enc(name)}`),
  deleteGroup: (name: string) => request<Ok>("DELETE", `/iam/groups/${enc(name)}`),
  addMember: (group: string, user: string) => request<Ok>("POST", `/iam/groups/${enc(group)}/members`, { user }),
  removeMember: (group: string, user: string) => request<Ok>("DELETE", `/iam/groups/${enc(group)}/members/${enc(user)}`),
  attachGroupPolicy: (group: string, policy: string) => request<Ok>("POST", `/iam/groups/${enc(group)}/policies`, { policy }),
  detachGroupPolicy: (group: string, policy: string) => request<Ok>("DELETE", `/iam/groups/${enc(group)}/policies/${enc(policy)}`),
  policies: () => request<{ policies: PolicySummary[] }>("GET", "/iam/policies").then((r) => r.policies),
  policy: (name: string) => request<PolicyDetail>("GET", `/iam/policies/${enc(name)}`),
  policyCatalogue: () => request<PolicyCatalogue>("GET", "/iam/policy-catalogue"),
  putPolicy: (name: string, document: string) => request<Ok>("POST", "/iam/policies", { name, document }),
  validatePolicy: (document: string) => request<PolicyCheck>("POST", "/iam/policy-check", { document }),
  providers: () => request<{ providers: Provider[]; redirect_base: string | null }>("GET", "/iam/identity-providers"),
  provider: (id: string) => request<Provider>("GET", `/iam/identity-providers/${enc(id)}`),
  createProvider: (b: ProviderInput) => request<Provider>("POST", "/iam/identity-providers", b),
  updateProvider: (id: string, b: ProviderInput) => request<Provider>("PUT", `/iam/identity-providers/${enc(id)}`, b),
  deleteProvider: (id: string) => request<Ok>("DELETE", `/iam/identity-providers/${enc(id)}`),
  testProvider: (issuer: string) => request<ProviderTest>("POST", "/iam/identity-provider-test", { issuer }),
  deletePolicy: (name: string) => request<Ok>("DELETE", `/iam/policies/${enc(name)}`),
};

export const api = {
  session: () => request<Session>("GET", "/auth/session"),
  login: (user: string, password: string) => request<LoginResult>("POST", "/auth/login", { user, password }),
  /** Identity providers offered on the sign-in page. */
  providers: () => request<{ providers: { id: string; name: string }[] }>("GET", "/auth/providers").then((r) => r.providers),
  ssoStart: (id: string) => request<{ authorization_url: string }>("POST", `/auth/sso/${enc(id)}/start`),
  mfa: (code: string) => request<LoginResult>("POST", "/auth/mfa", { code }),
  mfaRecovery: (recovery_code: string) => request<LoginResult>("POST", "/auth/mfa", { recovery_code }),
  /** `current_password` is required when enrolling from an open session. */
  enrollStart: (current_password?: string) => request<EnrollStart>("POST", "/auth/mfa/enroll/start", { current_password }),
  enrollFinish: (enrollment_token: string, code: string) =>
    request<LoginResult & { recovery_codes: string[] }>("POST", "/auth/mfa/enroll/finish", { enrollment_token, code }),
  logout: async () => {
    try {
      await request("POST", "/auth/logout");
    } finally {
      csrfToken = null;
    }
  },
  changePassword: (current_password: string, new_password: string) =>
    request<LoginResult>("POST", "/auth/password", { current_password, new_password }),
  systemInfo: () => request<SystemInfo>("GET", "/system/info"),
  simulate: (user: string, action: string, resource: string) =>
    request<Simulation>("POST", "/iam/simulate", { user, action, resource }),
};

export function errorText(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.code === "TooManyAttempts" && e.retryAfter) return `Too many attempts. Try again in ${e.retryAfter} s.`;
    if (e.code === "InvalidCredentials") return "Invalid credentials.";
    if (e.status === 403 && e.code === "AccessDenied") return `You do not have permission: ${e.message}.`;
    return e.message.charAt(0).toUpperCase() + e.message.slice(1) + (e.message.endsWith(".") ? "" : ".");
  }
  return "Something went wrong.";
}
