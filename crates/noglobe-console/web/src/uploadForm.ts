// An HTML form that lets a visitor without an account upload one file (S3 POST
// upload). The policy is signed here in the browser; the secret of the key is
// used once and does not become part of the form.

export interface FormSettings {
  endpoint: string;
  region: string;
  bucket: string;
  /** Empty, or ends with a slash. */
  folder: string;
  maxBytes: number;
  /** Unix milliseconds. */
  expires: number;
  /** Page to show after the upload. */
  next?: string;
}

/** `/a//b` → `a/b/`; null for characters with a meaning in policies or forms. */
export function folderOf(text: string): string | null {
  const parts = text.trim().split("/").filter(Boolean);
  if (/[*?$\\\u0000-\u001f]/.test(text) || parts.some((p) => p === "." || p === "..")) return null;
  return parts.length ? `${parts.join("/")}/` : "";
}

export function isWebAddress(text: string): boolean {
  try {
    return ["http:", "https:"].includes(new URL(text).protocol);
  } catch {
    return false;
  }
}

const utf8 = (s: string) => new TextEncoder().encode(s);
const base64 = (b: Uint8Array) => btoa(Array.from(b, (x) => String.fromCharCode(x)).join(""));
const hex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
const escape = (s: string) => s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

async function hmac(key: Uint8Array<ArrayBuffer>, text: string): Promise<Uint8Array<ArrayBuffer>> {
  const k = await crypto.subtle.importKey("raw", key, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return new Uint8Array(await crypto.subtle.sign("HMAC", k, utf8(text)));
}

/** Browsers offer signing on HTTPS pages and on localhost only. */
export const canSign = () => typeof crypto !== "undefined" && crypto.subtle !== undefined;

export async function uploadForm(s: FormSettings, key: { access_key_id: string; secret_key: string }, now = new Date()): Promise<string> {
  const day = now.toISOString().slice(0, 10).replace(/-/g, "");
  const credential = `${key.access_key_id}/${day}/${s.region}/s3/aws4_request`;
  const after: [string, string] = s.next ? ["success_action_redirect", s.next] : ["success_action_status", "201"];
  const policy = base64(
    utf8(
      JSON.stringify({
        expiration: new Date(s.expires).toISOString(),
        conditions: [
          { bucket: s.bucket },
          ["starts-with", "$key", s.folder],
          ["content-length-range", 1, s.maxBytes],
          { "x-amz-credential": credential },
          { [after[0]]: after[1] },
        ],
      }),
    ),
  );
  let k = utf8(`AWS4${key.secret_key}`);
  for (const part of [day, s.region, "s3", "aws4_request"]) k = await hmac(k, part);
  const fields: [string, string][] = [
    ["key", `${s.folder}\${filename}`],
    ["x-amz-credential", credential],
    ["policy", policy],
    ["x-amz-signature", hex(await hmac(k, policy))],
    after,
  ];
  return [
    `<form action="${escape(`${s.endpoint}/${s.bucket}`)}" method="post" enctype="multipart/form-data">`,
    ...fields.map(([n, v]) => `  <input type="hidden" name="${n}" value="${escape(v)}">`),
    `  <input type="file" name="file" required>`,
    `  <button>Upload</button>`,
    `</form>`,
  ].join("\n");
}
