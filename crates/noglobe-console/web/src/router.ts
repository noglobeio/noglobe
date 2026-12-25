import { useEffect, useState } from "react";

// Minimal history router under the console base path.
const BASE = import.meta.env.BASE_URL.replace(/\/$/, "");

export function currentPath(): string {
  const p = window.location.pathname;
  const rel = p.startsWith(BASE) ? p.slice(BASE.length) : p;
  return rel === "" ? "/" : rel;
}

export function navigate(path: string) {
  if (path !== currentPath()) {
    window.history.pushState(null, "", BASE + path);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }
}

export function usePath(): string {
  const [path, setPath] = useState(currentPath);
  useEffect(() => {
    const on = () => setPath(currentPath());
    window.addEventListener("popstate", on);
    return () => window.removeEventListener("popstate", on);
  }, []);
  return path;
}

/** Match `/iam/users/:name` style patterns; returns decoded params or null. */
export function match(pattern: string, path: string): Record<string, string> | null {
  const a = pattern.split("/");
  const b = path.split("/");
  if (a.length !== b.length) return null;
  const out: Record<string, string> = {};
  for (let i = 0; i < a.length; i++) {
    const pa = a[i]!;
    const pb = b[i]!;
    if (pa.startsWith(":")) {
      if (!pb) return null;
      try {
        out[pa.slice(1)] = decodeURIComponent(pb);
      } catch {
        return null;
      }
    } else if (pa !== pb) return null;
  }
  return out;
}

export const href = (path: string) => BASE + path;
