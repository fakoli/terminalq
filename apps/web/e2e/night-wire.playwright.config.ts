import { execFileSync, spawn } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

import { chromium, defineConfig, expect } from "@playwright/test";
import type { Browser, BrowserContext, BrowserContextOptions, Page } from "@playwright/test";

export const NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO = 0.005;
export const NIGHT_WIRE_REFLOW_WIDTH_PX = 320;
export const NIGHT_WIRE_ROOM_ID = "room_night_wire";
export const NIGHT_WIRE_DEFAULT_STARTER_ID = "str_aapl_earnings";
export const NIGHT_WIRE_DEFAULT_PROMPT =
  "How exposed am I to AAPL into the earnings print?";

/** Zero masked selectors: D003 enforces unmasked visual baselines and real geometry assertions. */
export const NIGHT_WIRE_EPHEMERAL_MASK_SELECTORS: readonly string[] = [] as const;

export const NIGHT_WIRE_PARITY_VIEWPORTS = [
  { name: "1440x900", width: 1440, height: 900, layout: "desktop" as const },
  { name: "1120x800", width: 1120, height: 800, layout: "medium" as const },
  { name: "960x720", width: 960, height: 720, layout: "medium" as const },
  { name: "390x844", width: 390, height: 844, layout: "mobile" as const },
] as const;

export const NIGHT_WIRE_BASELINE_STATES = [
  {
    id: "night-wire-1440x900",
    width: 1440,
    height: 900,
    layout: "desktop" as const,
    state: "default" as const,
  },
  {
    id: "night-wire-1440x900-thread-expanded",
    width: 1440,
    height: 900,
    layout: "desktop" as const,
    state: "thread-expanded" as const,
  },
  {
    id: "night-wire-1440x900-privacy-drawer",
    width: 1440,
    height: 900,
    layout: "desktop" as const,
    state: "privacy-drawer" as const,
  },
  {
    id: "night-wire-1120x800",
    width: 1120,
    height: 800,
    layout: "medium" as const,
    state: "default" as const,
  },
  {
    id: "night-wire-390x844",
    width: 390,
    height: 844,
    layout: "mobile" as const,
    state: "default" as const,
  },
] as const;

export function isNightWirePlaywrightConfig(configFile: string | undefined): boolean {
  return Boolean(
    configFile && configFile.replaceAll("\\", "/").endsWith("/night-wire.playwright.config.ts"),
  );
}

function findRepoRoot(): string {
  let cursor = resolve(process.cwd());
  for (let depth = 0; depth < 6; depth += 1) {
    if (existsSync(join(cursor, "Cargo.toml")) && existsSync(join(cursor, "apps", "web"))) {
      return cursor;
    }
    const parent = resolve(cursor, "..");
    if (parent === cursor) {
      break;
    }
    cursor = parent;
  }
  return resolve(process.cwd(), "../..");
}

const REPO_ROOT = findRepoRoot();

function resolveChromiumExecutable(): string | undefined {
  const configured = process.env.TERMINALQ_CHROMIUM_EXECUTABLE?.trim();
  if (configured && existsSync(configured)) {
    return configured;
  }
  try {
    const managed = chromium.executablePath();
    if (managed && existsSync(managed)) {
      return undefined;
    }
  } catch {
    // Fall through to local cache and system browser discovery.
  }

  const cacheRoots = [
    process.env.PLAYWRIGHT_BROWSERS_PATH?.trim(),
    process.env.HOME ? join(process.env.HOME, ".cache", "ms-playwright") : undefined,
  ].filter((root): root is string => Boolean(root));

  for (const root of cacheRoots) {
    if (!existsSync(root)) {
      continue;
    }
    const entries = readdirSync(root);
    const headlessDirs = entries
      .filter((name) => /^chromium_headless_shell-\d+$/.test(name))
      .sort((a, b) => Number(b.slice(24)) - Number(a.slice(24)));
    for (const dir of headlessDirs) {
      for (const rel of [
        "chrome-headless-shell-linux64/chrome-headless-shell",
        "chrome-linux/headless_shell",
      ]) {
        const candidate = join(root, dir, rel);
        if (existsSync(candidate)) {
          return candidate;
        }
      }
    }
    const fullDirs = entries
      .filter((name) => /^chromium-\d+$/.test(name))
      .sort((a, b) => Number(b.slice(9)) - Number(a.slice(9)));
    for (const dir of fullDirs) {
      for (const rel of ["chrome-linux64/chrome", "chrome-linux/chrome"]) {
        const candidate = join(root, dir, rel);
        if (existsSync(candidate)) {
          return candidate;
        }
      }
    }
  }

  for (const sysPath of [
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
  ]) {
    if (existsSync(sysPath)) {
      return sysPath;
    }
  }
  return undefined;
}

let resolvedBuiltTqBinary: string | null = null;

export function resolveTqBinary(): string {
  const explicit = process.env.TERMINALQ_TQ_BIN?.trim();
  if (explicit) {
    const resolved = resolve(explicit);
    if (!existsSync(resolved)) {
      throw new Error(`TERMINALQ_TQ_BIN does not exist at ${resolved}`);
    }
    return resolved;
  }

  if (resolvedBuiltTqBinary && existsSync(resolvedBuiltTqBinary)) {
    return resolvedBuiltTqBinary;
  }

  const targetDir = process.env.CARGO_TARGET_DIR?.trim()
    ? resolve(process.env.CARGO_TARGET_DIR.trim())
    : join(REPO_ROOT, "target");
  const candidate = join(targetDir, "debug", "tq");

  // Always run an incremental cargo build once per Playwright worker when
  // TERMINALQ_TQ_BIN is not explicitly supplied so shared CARGO_TARGET_DIR
  // caches never serve a stale tq binary with outdated embedded web assets.
  execFileSync(
    "cargo",
    ["build", "--manifest-path", join(REPO_ROOT, "Cargo.toml"), "--locked", "--offline", "--bin", "tq"],
    {
      cwd: REPO_ROOT,
      env: process.env,
      stdio: "inherit",
    },
  );
  if (!existsSync(candidate)) {
    throw new Error(`Built tq binary not found at ${candidate}`);
  }
  resolvedBuiltTqBinary = candidate;
  return candidate;
}

function assertLoopbackOrigin(origin: string): string {
  if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(origin)) {
    throw new Error(`Expected explicit 127.0.0.1 loopback origin; received ${origin}`);
  }
  return origin;
}

export interface NightWireSyntheticSession {
  readonly origin: string;
  readonly sessionId: string;
  readonly cookies: Awaited<ReturnType<BrowserContext["cookies"]>>;
  readonly stop: () => Promise<void>;
}

export interface LaunchNightWireSessionOptions {
  readonly label: string;
  readonly seedScenario?: boolean;
  readonly starterId?: string;
  readonly prompt?: string;
}

async function authenticateViaRealHandoff(
  context: BrowserContext,
  origin: string,
  handoffUrl: string,
): Promise<{ page: Page; sessionId: string }> {
  const handoffPage = await context.newPage();
  const popupPromise = context.waitForEvent("page", { timeout: 10_000 });
  void popupPromise.catch(() => undefined);

  const handoffClosed = new Promise<void>((resolveClose) => {
    handoffPage.once("close", () => resolveClose());
  });

  try {
    await handoffPage.goto(handoffUrl);
    const appPage = await popupPromise;
    await appPage.waitForURL(`${origin}/`, { timeout: 10_000 });

    await expect
      .poll(
        async () => {
          const cookies = await context.cookies(`${origin}/api/v1/session`);
          return cookies.some(
            (cookie) =>
              cookie.name === "tq_session" &&
              cookie.httpOnly &&
              cookie.path === "/api/v1" &&
              cookie.sameSite === "Strict",
          );
        },
        {
          message:
            "Real bootstrap handoff did not establish an HttpOnly SameSite=Strict /api/v1 tq_session cookie",
          timeout: 10_000,
        },
      )
      .toBe(true);

    let closeTimer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        handoffClosed,
        new Promise<void>((resolveTimer) => {
          closeTimer = setTimeout(resolveTimer, 2_000);
        }),
      ]);
    } finally {
      if (closeTimer !== undefined) {
        clearTimeout(closeTimer);
      }
    }

    await appPage.waitForLoadState("load");

    const sessionRes = await context.request.get(`${origin}/api/v1/session`, {
      headers: { Accept: "application/json" },
    });
    expect(sessionRes.status()).toBe(200);
    const sessionJson = (await sessionRes.json()) as { session_id: string };
    expect(sessionJson.session_id).toMatch(/^ses_[0-9a-f]+$/);

    return { page: appPage, sessionId: sessionJson.session_id };
  } finally {
    if (!handoffPage.isClosed()) {
      await handoffPage.close();
    }
  }
}

export async function launchNightWireSyntheticSession(
  browser: Browser,
  options: LaunchNightWireSessionOptions,
): Promise<NightWireSyntheticSession> {
  const tqBin = resolveTqBinary();
  const baseTmp = process.env.TMPDIR?.replace(/\/+$/, "") || "/tmp";
  const runDir = mkdtempSync(join(baseTmp, `terminalq-nw-${options.label}-`));
  chmodSync(runDir, 0o700);

  const homeDir = join(runDir, "home");
  const handoffFile = join(runDir, "handoff.html");
  const captureScript = join(runDir, "capture-browser.sh");
  writeFileSync(
    captureScript,
    [
      "#!/usr/bin/env bash",
      "set -euo pipefail",
      'tmp="${TERMINALQ_CAPTURE_HANDOFF}.tmp.$$"',
      'cp "$1" "${tmp}"',
      'mv "${tmp}" "${TERMINALQ_CAPTURE_HANDOFF}"',
      "",
    ].join("\n"),
    { mode: 0o700 },
  );

  let stdout = "";
  let stderr = "";
  const child = spawn(tqBin, ["start", "--home", homeDir, "--mode", "synthetic", "--port", "0"], {
    env: {
      ...process.env,
      TERMINALQ_BROWSER: captureScript,
      TERMINALQ_CAPTURE_HANDOFF: handoffFile,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });

  const procState: {
    exited: boolean;
    code: number | null;
    signal: NodeJS.Signals | null;
    error: Error | null;
  } = {
    exited: false,
    code: null,
    signal: null,
    error: null,
  };

  const exitPromise = new Promise<void>((resolveExit) => {
    child.once("error", (err) => {
      procState.error = err;
      procState.exited = true;
      resolveExit();
    });
    child.once("exit", (code, signal) => {
      procState.code = code;
      procState.signal = signal;
      procState.exited = true;
      resolveExit();
    });
  });

  child.stdout?.on("data", (chunk: Buffer) => {
    stdout += chunk.toString("utf8");
  });
  child.stderr?.on("data", (chunk: Buffer) => {
    stderr += chunk.toString("utf8");
  });

  const stop = async (): Promise<void> => {
    if (!procState.exited) {
      child.kill("SIGTERM");
      let killTimer: ReturnType<typeof setTimeout> | undefined;
      try {
        await Promise.race([
          exitPromise,
          new Promise<void>((resolveKill) => {
            killTimer = setTimeout(() => {
              if (!procState.exited) {
                child.kill("SIGKILL");
              }
              resolveKill();
            }, 3_000);
          }),
        ]);
        await exitPromise;
      } finally {
        if (killTimer !== undefined) {
          clearTimeout(killTimer);
        }
      }
    }
    rmSync(runDir, { recursive: true, force: true });
  };

  let bootstrapContext: BrowserContext | undefined;
  try {
    let origin = "";
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      if (procState.error) {
        throw new Error(`Failed spawning tq (${options.label}): ${procState.error.message}`);
      }
      if (procState.exited) {
        throw new Error(
          `tq (${options.label}) exited early (code=${String(procState.code)}, signal=${String(procState.signal)}).\nstdout:\n${stdout}\nstderr:\n${stderr}`,
        );
      }
      const match = stdout.match(
        /TerminalQ ready: (http:\/\/127\.0\.0\.1:\d+) mode=synthetic status=ready/,
      );
      if (match && existsSync(handoffFile)) {
        const html = readFileSync(handoffFile, "utf8");
        if (/bootstrapSecret="[0-9a-f]{64}"/.test(html)) {
          origin = assertLoopbackOrigin(match[1]!);
          break;
        }
      }
      await new Promise((r) => setTimeout(r, 40));
    }

    if (!origin) {
      throw new Error(
        `Timed out waiting for synthetic tq (${options.label}).\nstdout:\n${stdout}\nstderr:\n${stderr}`,
      );
    }

    bootstrapContext = await browser.newContext({
      viewport: { width: 1440, height: 900 },
    });

    const { sessionId } = await authenticateViaRealHandoff(
      bootstrapContext,
      origin,
      `file://${handoffFile}`,
    );

    if (options.seedScenario !== false) {
      const starterId = options.starterId ?? NIGHT_WIRE_DEFAULT_STARTER_ID;
      const prompt = options.prompt ?? NIGHT_WIRE_DEFAULT_PROMPT;

      const submitRes = await bootstrapContext.request.post(
        `${origin}/api/v1/rooms/${encodeURIComponent(NIGHT_WIRE_ROOM_ID)}/submissions`,
        {
          headers: {
            Origin: origin,
            "Content-Type": "application/json",
            Accept: "application/json",
          },
          data: {
            prompt,
            starter_id: starterId,
            idempotency_key: `nw-e2e-seed-${options.label}-1`,
            expected_revision: 0,
          },
        },
      );
      if (!submitRes.ok()) {
        throw new Error(
          `Failed seeding 5-agent Night Wire room (HTTP ${submitRes.status()}): ${await submitRes.text()}`,
        );
      }

      const prefsGet = await bootstrapContext.request.get(`${origin}/api/v1/preferences`, {
        headers: { Accept: "application/json" },
      });
      if (!prefsGet.ok()) {
        throw new Error(
          `Failed reading preferences (HTTP ${prefsGet.status()}): ${await prefsGet.text()}`,
        );
      }
      const prefs = (await prefsGet.json()) as { revision: number };

      const prefsPut = await bootstrapContext.request.put(`${origin}/api/v1/preferences`, {
        headers: {
          Origin: origin,
          "Content-Type": "application/json",
          Accept: "application/json",
        },
        data: {
          last_selected_room_id: NIGHT_WIRE_ROOM_ID,
          expected_revision: prefs.revision,
        },
      });
      if (!prefsPut.ok()) {
        throw new Error(
          `Failed selecting Night Wire room in preferences (HTTP ${prefsPut.status()}): ${await prefsPut.text()}`,
        );
      }
    }

    const cookies = await bootstrapContext.cookies();
    await bootstrapContext.close();
    bootstrapContext = undefined;

    return { origin, sessionId, cookies, stop };
  } catch (err) {
    if (bootstrapContext) {
      await bootstrapContext.close().catch(() => undefined);
    }
    await stop();
    throw err;
  }
}

export async function openNightWirePage(
  browser: Browser,
  session: Pick<NightWireSyntheticSession, "origin" | "cookies">,
  options: BrowserContextOptions = {},
  initialState: "ready" | "idle" = "ready",
): Promise<{
  readonly context: BrowserContext;
  readonly page: Page;
  readonly externalRequests: string[];
  readonly pageErrors: string[];
}> {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    ...options,
  });
  const externalRequests: string[] = [];
  const pageErrors: string[] = [];

  try {
    await context.addCookies(session.cookies);
    const page = await context.newPage();

    // Passive telemetry only (zero route interception, zero MSW).
    page.on("request", (request) => {
      const url = request.url();
      if (
        !url.startsWith(session.origin) &&
        !url.startsWith("data:") &&
        !url.startsWith("blob:") &&
        !url.startsWith("about:")
      ) {
        externalRequests.push(url);
      }
    });
    page.on("pageerror", (error) => {
      pageErrors.push(error.message);
    });

    await page.goto(`${session.origin}/`, { waitUntil: "load" });
    const main = page.locator("main#night-wire-main");
    await expect(main).toHaveAttribute("data-workspace-state", initialState);
    await expect(main).toHaveAttribute("data-room-id", NIGHT_WIRE_ROOM_ID);
    // Wait for the authenticated session handle in Session details.
    await expect(page.locator(".nightwire-session-meta")).toHaveText(/^ses_[0-9a-f]+ · opened \d{2}:\d{2} UTC$/);
    await page.evaluate(async () => {
      await document.fonts.ready;
    });

    return { context, page, externalRequests, pageErrors };
  } catch (err) {
    await context.close();
    throw err;
  }
}

const executablePath = resolveChromiumExecutable();
const defaultArtifactRoot = process.env.TMPDIR?.replace(/\/+$/, "") || "/tmp";
const artifactDir =
  process.env.TERMINALQ_NW_E2E_ARTIFACT_DIR ||
  `${defaultArtifactRoot}/terminalq-night-wire-e2e-${process.pid}`;

export default defineConfig({
  testDir: ".",
  testMatch: ["night-wire-parity.spec.ts", "night-wire-interactions.spec.ts"],
  outputDir: artifactDir,
  snapshotPathTemplate: "{testDir}/night-wire-baselines/{arg}-{projectName}{ext}",
  updateSnapshots: "none",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 30_000,
  expect: {
    timeout: 10_000,
    toHaveScreenshot: {
      maxDiffPixelRatio: NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO,
      animations: "disabled",
      caret: "hide",
    },
  },
  reporter: [["list"]],
  use: {
    viewport: { width: 1440, height: 900 },
    // Keep trace disabled so failure artifacts never persist plaintext bootstrap secrets or session cookies.
    trace: "off",
    screenshot: "only-on-failure",
    actionTimeout: 10_000,
    navigationTimeout: 15_000,
    launchOptions: executablePath ? { executablePath } : undefined,
  },
  projects: [
    {
      name: "chromium",
      use: {
        browserName: "chromium",
      },
    },
  ],
});
