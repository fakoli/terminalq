/**
 * Dev-only Vite configuration for scripts/dev-workbench.
 * Lives outside apps/web so apps/web/vite.config.ts stays locked for CI and
 * transport-boundary AST verification.
 */
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const WEB_ROOT = resolve(REPO_ROOT, "apps/web");
const webRequire = createRequire(resolve(WEB_ROOT, "package.json"));

const { defineConfig } = webRequire("vite");
const reactModule = webRequire("@vitejs/plugin-react");
const react = reactModule.default ?? reactModule;

const apiTarget = process.env.TERMINALQ_DEV_API_TARGET?.trim() || "http://127.0.0.1:7313";
if (!/^http:\/\/127\.0\.0\.1:[1-9][0-9]{0,4}$/.test(apiTarget)) {
  throw new Error(
    `TERMINALQ_DEV_API_TARGET must be an explicit IPv4 loopback origin (http://127.0.0.1:<port>); got: ${apiTarget}`,
  );
}

const rawPort = process.env.TERMINALQ_DEV_WEB_PORT?.trim() || "5173";
const webPort = Number(rawPort);
if (!Number.isInteger(webPort) || webPort < 1 || webPort > 65535) {
  throw new Error(`TERMINALQ_DEV_WEB_PORT must be an integer 1..65535; got: ${rawPort}`);
}

const accountsEnabled = process.env.TERMINALQ_DEV_ACCOUNTS === "1";

const allowedOriginRaw = process.env.TERMINALQ_DEV_ALLOWED_ORIGIN?.trim() || "";
let allowedHosts = undefined;
if (allowedOriginRaw) {
  let parsed;
  try {
    parsed = new URL(allowedOriginRaw);
  } catch {
    throw new Error(`Invalid TERMINALQ_DEV_ALLOWED_ORIGIN: ${allowedOriginRaw}`);
  }
  if (parsed.protocol !== "https:" || !parsed.hostname) {
    throw new Error(
      `TERMINALQ_DEV_ALLOWED_ORIGIN must be an explicit https://<host>[:port] origin; got: ${allowedOriginRaw}`,
    );
  }
  allowedHosts = [parsed.hostname];
}

const accountsHtmlPlugin = {
  name: "terminalq-dev-accounts-html",
  transformIndexHtml(html) {
    if (!accountsEnabled) return html;
    return html.replace('<div id="root"></div>', '<div id="root" data-auth="accounts"></div>');
  },
};

export default defineConfig({
  root: WEB_ROOT,
  plugins: [react(), accountsHtmlPlugin],
  server: {
    host: "127.0.0.1",
    port: webPort,
    strictPort: true,
    ...(allowedHosts ? { allowedHosts } : {}),
    proxy: {
      "/api": {
        target: apiTarget,
        // Preserve Host header so policy_guard validates loopback or --allowed-origin.
        changeOrigin: false,
      },
    },
  },
  preview: {
    host: "127.0.0.1",
    port: webPort,
    strictPort: true,
    ...(allowedHosts ? { allowedHosts } : {}),
    proxy: {
      "/api": {
        target: apiTarget,
        changeOrigin: false,
      },
    },
  },
});
