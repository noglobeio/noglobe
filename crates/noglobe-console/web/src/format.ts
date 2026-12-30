// Display helpers shared by pages.

const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });
const UNITS: [Intl.RelativeTimeFormatUnit, number][] = [
  ["year", 31536000],
  ["month", 2592000],
  ["day", 86400],
  ["hour", 3600],
  ["minute", 60],
];

/** "3 hours ago" / "in 2 days" for a unix timestamp (seconds). */
export function relative(unix: number): string {
  const diff = unix - Date.now() / 1000;
  for (const [unit, secs] of UNITS) {
    if (Math.abs(diff) >= secs) return rtf.format(Math.round(diff / secs), unit);
  }
  return "just now";
}

export function dateTime(unix: number): string {
  return new Date(unix * 1000).toLocaleString();
}

/** "1.5 GiB": binary units, as disks and S3 clients count. */
export function bytes(n: number): string {
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n.toLocaleString(undefined, { maximumFractionDigits: i && n < 100 ? 1 : 0 })} ${units[i]}`;
}

export const count = (n: number) => n.toLocaleString();

/** "1 member", "2 members". */
export const plural = (n: number, one: string, many = `${one}s`) => `${count(n)} ${n === 1 ? one : many}`;

/** Strong random password from the browser CSPRNG (5 groups of 5, ~143 bits). */
export function generatePassword(): string {
  const alphabet = "abcdefghjkmnpqrstuvwxyzABCDEFGHJKMNPQRSTUVWXYZ23456789";
  const out: string[] = [];
  const buf = new Uint32Array(25);
  crypto.getRandomValues(buf);
  for (let i = 0; i < 25; i++) out.push(alphabet[buf[i]! % alphabet.length]!);
  return [0, 5, 10, 15, 20].map((i) => out.slice(i, i + 5).join("")).join("-");
}

/** Pretty-print a JSON document; returns the input unchanged if it does not parse. */
export function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}
