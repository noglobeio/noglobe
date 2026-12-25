import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The console is served by noglobed under /_noglobe/console/ (same origin as
// the API). In development, `npm run dev` proxies the API to a local
// noglobed; the Origin header is rewritten so the server's same-origin
// check passes.
const target = process.env.NOGLOBE_URL ?? "http://127.0.0.1:9000";

export default defineConfig({
  base: "/_noglobe/console/",
  plugins: [react()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
    // No inline scripts: the server's CSP is script-src 'self'.
    modulePreload: { polyfill: false },
    assetsInlineLimit: 0,
  },
  server: {
    proxy: {
      "/_noglobe/v1": {
        target,
        changeOrigin: true,
        configure: (proxy) => {
          proxy.on("proxyReq", (req) => req.setHeader("origin", target));
        },
      },
    },
  },
});
