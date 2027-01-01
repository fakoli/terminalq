#!/usr/bin/env node
/**
 * Run the three apps/web TypeScript typecheck passes concurrently with identical
 * flags to `npm --prefix apps/web run typecheck`. Fails closed on any error.
 */
import { spawn } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const WEB_DIR = resolve(REPO_ROOT, "apps/web");
const TSC_BIN = resolve(
  WEB_DIR,
  "node_modules/.bin",
  process.platform === "win32" ? "tsc.cmd" : "tsc",
);

const CHECKS = [
  {
    name: "app (tsconfig.json)",
    args: ["--noEmit", "-p", "tsconfig.json"],
  },
  {
    name: "tools (tsconfig.tools.json)",
    args: ["--noEmit", "-p", "tsconfig.tools.json"],
  },
  {
    name: "e2e",
    args: [
      "--noEmit",
      "--strict",
      "--target",
      "ES2022",
      "--module",
      "ESNext",
      "--moduleResolution",
      "Bundler",
      "--skipLibCheck",
      "--types",
      "node",
      "playwright.config.ts",
      "e2e/fixtures.ts",
      "e2e/native-accounts.spec.ts",
      "e2e/synthetic-journeys.spec.ts",
      "e2e/accessibility.spec.ts",
      "e2e/responsive-visual.spec.ts",
      "e2e/night-wire.playwright.config.ts",
      "e2e/night-wire-parity.spec.ts",
      "e2e/night-wire-interactions.spec.ts",
    ],
  },
];

function runCheck(check) {
  return new Promise((resolveCheck) => {
    const started = Date.now();
    const child = spawn(TSC_BIN, check.args, {
      cwd: WEB_DIR,
      stdio: ["ignore", "pipe", "pipe"],
      shell: process.platform === "win32",
    });
    let output = "";
    child.stdout.on("data", (chunk) => {
      output += chunk.toString("utf8");
    });
    child.stderr.on("data", (chunk) => {
      output += chunk.toString("utf8");
    });
    child.once("error", (error) => {
      resolveCheck({
        name: check.name,
        code: 1,
        elapsedMs: Date.now() - started,
        output: error.message,
      });
    });
    child.once("exit", (code) => {
      resolveCheck({
        name: check.name,
        code: code ?? 1,
        elapsedMs: Date.now() - started,
        output,
      });
    });
  });
}

const started = Date.now();
const results = await Promise.all(CHECKS.map(runCheck));
let failed = false;
for (const result of results) {
  if (result.code !== 0) {
    failed = true;
    process.stderr.write(`\n[FAIL] ${result.name} (${result.elapsedMs}ms)\n${result.output}\n`);
  }
}
if (failed) {
  process.exit(1);
}
const totalMs = Date.now() - started;
process.stdout.write(
  `typecheck:fast passed (${results.length} parallel tsc checks in ${(totalMs / 1000).toFixed(2)}s)\n`,
);
