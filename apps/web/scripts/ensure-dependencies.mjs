import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const MARKER = resolve(WEB_ROOT, "node_modules/.terminalq-dependencies.sha256");
const INSTALL_COMMAND = "npm ci";
const REQUIRED_BINARIES = ["tsc", "vite", "vitest"];

const digest = createHash("sha256");
for (const manifest of ["package.json", "package-lock.json"]) {
  digest.update(manifest);
  digest.update("\0");
  digest.update(readFileSync(resolve(WEB_ROOT, manifest)));
  digest.update("\0");
}
const expectedDigest = digest.digest("hex");
const installedDigest = existsSync(MARKER) ? readFileSync(MARKER, "utf8").trim() : null;
const dependenciesPresent = REQUIRED_BINARIES.every((binary) =>
  existsSync(resolve(WEB_ROOT, `node_modules/.bin/${binary}`)),
);

if (installedDigest === expectedDigest && dependenciesPresent) {
  process.exit(0);
}

const npmExecutable = process.platform === "win32" ? "npm.cmd" : "npm";
const install = spawnSync(
  npmExecutable,
  [...INSTALL_COMMAND.split(" ").slice(1), "--no-audit", "--no-fund", "--prefer-offline"],
  { cwd: WEB_ROOT, stdio: "inherit" },
);
if (install.error) {
  throw install.error;
}
if (install.status !== 0) {
  process.exit(install.status ?? 1);
}
writeFileSync(MARKER, `${expectedDigest}\n`, "utf8");
