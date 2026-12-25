// usage: mkkey.mjs <base> <root password>  → prints "<id> <secret>"
import crypto from "node:crypto";
const [, , base, password] = process.argv;
let cookie = "", csrf = "";
async function call(path, body) {
  const r = await fetch(base + "/_noglobe/v1" + path, { method: "POST", headers: { "content-type": "application/json", origin: base, cookie, ...(csrf ? { "x-csrf-token": csrf } : {}) }, body: JSON.stringify(body) });
  const c = r.headers.get("set-cookie"); if (c) cookie = c.split(";")[0];
  const j = await r.json(); if (!r.ok) throw new Error(path + " " + JSON.stringify(j));
  if (j.csrf_token) csrf = j.csrf_token; return j;
}
const b32 = (s) => { let bits = ""; for (const c of s) bits += "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".indexOf(c).toString(2).padStart(5, "0"); const o = []; for (let i = 0; i + 8 <= bits.length; i += 8) o.push(parseInt(bits.slice(i, i + 8), 2)); return Buffer.from(o); };
const totp = (key) => { const c = Buffer.alloc(8); c.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000))); const h = crypto.createHmac("sha1", key).update(c).digest(); const o = h[19] & 15; return String((h.readUInt32BE(o) & 0x7fffffff) % 1e6).padStart(6, "0"); };
await call("/auth/login", { user: "root", password });
const s = await call("/auth/mfa/enroll/start", {});
await call("/auth/mfa/enroll/finish", { enrollment_token: s.enrollment_token, code: totp(b32(s.secret)) });
const k = await call("/iam/users/root/keys", { description: "clients" });
console.log(k.access_key_id, k.secret_key);
