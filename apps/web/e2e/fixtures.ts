import { spawn } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { expect, test as base } from "@playwright/test";
import type { Browser, BrowserContext, BrowserContextOptions, Page } from "@playwright/test";

export const SEED_ROOM_ID = "room_night_wire";
export const NIGHT_WIRE_STARTER_PROMPT =
  "Review the synthetic book against the mandate and highlight dissent.";

export interface SyntheticBackendTarget {
  readonly origin: string;
  readonly handoffUrl: string;
  readonly bootstrapSecret: string;
}

export interface RestartedBackendTarget {
  readonly origin: string;
  readonly handoffUrl: string;
}

export interface QualificationSession {
  readonly origin: string;
  readonly cookies: Awaited<ReturnType<BrowserContext["cookies"]>>;
}

function requiredEnv(name: string): string {
  const value = process.env[name]?.trim();
  if (!value) {
    throw new Error(
      `Missing required environment variable ${name}. Run ./scripts/test-e2e to launch isolated synthetic tq backends.`,
    );
  }
  return value;
}

function assertLoopbackOrigin(origin: string, name: string): string {
  if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(origin)) {
    throw new Error(`${name} must be an explicit 127.0.0.1 loopback origin; got ${origin}`);
  }
  return origin;
}

export async function authenticateViaHandoff(
  context: BrowserContext,
  target: Pick<SyntheticBackendTarget, "origin" | "handoffUrl">,
): Promise<Page> {
  const handoffPage = await context.newPage();
  const popupPromise = context.waitForEvent("page", { timeout: 10_000 });
  // Attach a no-op rejection handler so a navigation failure in goto() never surfaces an unhandled rejection.
  void popupPromise.catch(() => undefined);

  const handoffClosed = new Promise<void>((resolve) => {
    handoffPage.once("close", () => resolve());
  });

  try {
    await handoffPage.goto(target.handoffUrl);

    const appPage = await popupPromise;
    await appPage.waitForURL(`${target.origin}/`, { timeout: 10_000 });

    // Wait for the real HttpOnly SameSite=Strict tq_session cookie scoped to /api/v1.
    await expect
      .poll(
        async () => {
          const cookies = await context.cookies(`${target.origin}/api/v1/session`);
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
            "Bootstrap handoff did not establish an HttpOnly SameSite=Strict /api/v1 tq_session cookie",
          timeout: 10_000,
        },
      )
      .toBe(true);

    let closeTimer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        handoffClosed,
        new Promise<void>((resolve) => {
          closeTimer = setTimeout(resolve, 2_000);
        }),
      ]);
    } finally {
      if (closeTimer !== undefined) {
        clearTimeout(closeTimer);
      }
    }

    await appPage.waitForLoadState("networkidle");

    const sessionResponse = await context.request.get(`${target.origin}/api/v1/session`, {
      headers: { Accept: "application/json" },
    });
    expect(sessionResponse.status()).toBe(200);

    return appPage;
  } finally {
    if (!handoffPage.isClosed()) {
      await handoffPage.close();
    }
  }
}

export async function seedNightWireRoomAndSelect(
  context: BrowserContext,
  origin: string,
  idempotencyKey: string,
): Promise<void> {
  const submitResponse = await context.request.post(
    `${origin}/api/v1/rooms/${encodeURIComponent(SEED_ROOM_ID)}/submissions`,
    {
      headers: {
        Origin: origin,
        "Content-Type": "application/json",
        Accept: "application/json",
      },
      data: {
        prompt: NIGHT_WIRE_STARTER_PROMPT,
        idempotency_key: idempotencyKey,
        expected_revision: 0,
      },
    },
  );
  if (!submitResponse.ok()) {
    throw new Error(
      `Failed seeding Night Wire submission (HTTP ${submitResponse.status()}): ${await submitResponse.text()}`,
    );
  }

  const prefsGet = await context.request.get(`${origin}/api/v1/preferences`, {
    headers: { Accept: "application/json" },
  });
  if (!prefsGet.ok()) {
    throw new Error(
      `Failed reading preferences (HTTP ${prefsGet.status()}): ${await prefsGet.text()}`,
    );
  }
  const prefs = (await prefsGet.json()) as { revision: number };

  const prefsPut = await context.request.put(`${origin}/api/v1/preferences`, {
    headers: {
      Origin: origin,
      "Content-Type": "application/json",
      Accept: "application/json",
    },
    data: {
      last_selected_room_id: SEED_ROOM_ID,
      expected_revision: prefs.revision,
    },
  });
  if (!prefsPut.ok()) {
    throw new Error(
      `Failed updating last_selected_room_id preference (HTTP ${prefsPut.status()}): ${await prefsPut.text()}`,
    );
  }
}

export async function openAuthenticatedQualificationPage(
  browser: Browser,
  session: QualificationSession,
  options: BrowserContextOptions = {},
): Promise<{ context: BrowserContext; page: Page }> {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    ...options,
  });
  try {
    await context.addCookies(session.cookies);
    const page = await context.newPage();
    await page.goto(`${session.origin}/`, { waitUntil: "networkidle" });
    const main = page.locator("main#night-wire-main");
    await expect(main).toHaveAttribute("data-room-state", "ready");
    await expect(main).toHaveAttribute("data-room-id", SEED_ROOM_ID);
    await page.evaluate(async () => {
      await document.fonts.ready;
    });
    return { context, page };
  } catch (error) {
    await context.close();
    throw error;
  }
}

interface ManagedSyntheticBackend extends SyntheticBackendTarget {
  readonly stop: () => Promise<void>;
}

async function startSyntheticTq(homeDir: string, label: string): Promise<ManagedSyntheticBackend> {
  const tqBin = requiredEnv("TERMINALQ_TQ_BIN");
  const tmpRoot = requiredEnv("TERMINALQ_E2E_TMP_ROOT");
  const captureScript = requiredEnv("TERMINALQ_E2E_CAPTURE_SCRIPT");
  const handoffFile = join(tmpRoot, `${label}-${process.pid}-${Date.now()}-handoff.html`);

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

  let exited = false;
  let exitCode: number | null = null;
  let exitSignal: NodeJS.Signals | null = null;
  const exitPromise = new Promise<void>((resolve) => {
    child.once("exit", (code, signal) => {
      exited = true;
      exitCode = code;
      exitSignal = signal;
      resolve();
    });
  });

  child.stdout?.on("data", (chunk: Buffer) => {
    stdout += chunk.toString("utf8");
  });
  child.stderr?.on("data", (chunk: Buffer) => {
    stderr += chunk.toString("utf8");
  });

  const stop = async (): Promise<void> => {
    if (exited) {
      return;
    }
    child.kill("SIGTERM");
    let killTimer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        exitPromise,
        new Promise<void>((resolve) => {
          killTimer = setTimeout(() => {
            if (!exited) {
              child.kill("SIGKILL");
            }
            resolve();
          }, 3_000);
        }),
      ]);
      await exitPromise;
    } finally {
      if (killTimer !== undefined) {
        clearTimeout(killTimer);
      }
    }
  };

  const deadline = Date.now() + 15_000;
  try {
    while (Date.now() < deadline) {
      if (exited) {
        throw new Error(
          `tq (${label}) exited prematurely (code=${String(exitCode)}, signal=${String(exitSignal)}).\nstdout:\n${stdout}\nstderr:\n${stderr}`,
        );
      }
      const readyMatch = stdout.match(
        /TerminalQ ready: (http:\/\/127\.0\.0\.1:\d+) mode=synthetic status=ready/,
      );
      if (readyMatch && existsSync(handoffFile)) {
        const handoffHtml = readFileSync(handoffFile, "utf8");
        const secretMatch = handoffHtml.match(/bootstrapSecret="([0-9a-f]{64})"/);
        if (secretMatch) {
          return {
            origin: assertLoopbackOrigin(readyMatch[1]!, `tq (${label}) origin`),
            handoffUrl: `file://${handoffFile}`,
            bootstrapSecret: secretMatch[1]!,
            stop,
          };
        }
      }
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    throw new Error(
      `Timed out waiting for tq (${label}) readiness.\nstdout:\n${stdout}\nstderr:\n${stderr}`,
    );
  } catch (error) {
    await stop();
    throw error;
  }
}

export const test = base.extend<
  {
    backend: SyntheticBackendTarget;
    restartedBackend: RestartedBackendTarget;
  },
  {
    qualificationSession: QualificationSession;
  }
>({
  backend: async ({}, use) => {
    if (process.env.TERMINALQ_E2E_ORIGIN) {
      await use({
        origin: assertLoopbackOrigin(requiredEnv("TERMINALQ_E2E_ORIGIN"), "TERMINALQ_E2E_ORIGIN"),
        handoffUrl: requiredEnv("TERMINALQ_E2E_HANDOFF_URL"),
        bootstrapSecret: requiredEnv("TERMINALQ_E2E_BOOTSTRAP_SECRET"),
      });
      return;
    }
    const managed = await startSyntheticTq(requiredEnv("TERMINALQ_E2E_MAIN_HOME"), "main");
    try {
      await use({
        origin: managed.origin,
        handoffUrl: managed.handoffUrl,
        bootstrapSecret: managed.bootstrapSecret,
      });
    } finally {
      await managed.stop();
    }
  },
  restartedBackend: async ({}, use) => {
    if (process.env.TERMINALQ_E2E_RESTARTED_ORIGIN) {
      await use({
        origin: assertLoopbackOrigin(
          requiredEnv("TERMINALQ_E2E_RESTARTED_ORIGIN"),
          "TERMINALQ_E2E_RESTARTED_ORIGIN",
        ),
        handoffUrl: requiredEnv("TERMINALQ_E2E_RESTARTED_HANDOFF_URL"),
      });
      return;
    }
    const managed = await startSyntheticTq(
      requiredEnv("TERMINALQ_E2E_RESTART_HOME"),
      "restart-reopen",
    );
    try {
      await use({
        origin: managed.origin,
        handoffUrl: managed.handoffUrl,
      });
    } finally {
      await managed.stop();
    }
  },
  qualificationSession: [
    async ({ browser }, use) => {
      const managed = process.env.TERMINALQ_E2E_QUALIFICATION_ORIGIN
        ? null
        : await startSyntheticTq(requiredEnv("TERMINALQ_E2E_QUALIFICATION_HOME"), "qualification");
      const origin = managed
        ? managed.origin
        : assertLoopbackOrigin(
            requiredEnv("TERMINALQ_E2E_QUALIFICATION_ORIGIN"),
            "TERMINALQ_E2E_QUALIFICATION_ORIGIN",
          );
      const handoffUrl = managed
        ? managed.handoffUrl
        : requiredEnv("TERMINALQ_E2E_QUALIFICATION_HANDOFF_URL");
      const bootstrapContext = await browser.newContext({
        viewport: { width: 1440, height: 900 },
      });
      try {
        const appPage = await authenticateViaHandoff(bootstrapContext, { origin, handoffUrl });
        const main = appPage.locator("main#night-wire-main");
        await expect(main).toHaveAttribute("data-room-state", "ready");
        await expect(main).toHaveAttribute("data-room-id", SEED_ROOM_ID);
        const cookies = await bootstrapContext.cookies();
        await bootstrapContext.close();
        await use({ origin, cookies });
      } finally {
        await bootstrapContext.close().catch(() => undefined);
        if (managed) {
          await managed.stop();
        }
      }
    },
    { scope: "worker" },
  ],
});

export { expect };
