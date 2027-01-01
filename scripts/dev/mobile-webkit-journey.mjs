#!/usr/bin/env node
/**
 * TerminalQ Mobile WebKit Interactive Journey Verifier
 *
 * Exercises real touch taps (`locator.tap()`) in Playwright WebKit at an iPhone
 * viewport (`390x844`, `hasTouch: true`, `isMobile: true`).
 *
 * Specifically guards against WebKit / iOS Safari focus differences that
 * Chromium and jsdom miss — most notably Safari's refusal to focus `<button>`
 * elements on tap (firing `blur` with `relatedTarget === null` before `click`).
 */
import { existsSync, writeFileSync } from "node:fs";
import os from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import {
  assertPrivateFilePermissions,
  assertTargetOrigin,
  defaultStateDir,
  ensurePrivateDir,
  loadActiveWorkbenchState,
  loadPlaywright,
  resolveWebKitAvailability,
} from "./lib.mjs";

async function measureOverflow(page) {
  return page.evaluate(() => {
    const nodes = [
      document.documentElement,
      ...document.querySelectorAll(
        "dialog[open], .tq-rooms-shell, main, .tq-drawer, .tq-composer-dock, .tq-rooms-composer-dock",
      ),
    ];
    const offenders = [];
    for (const node of nodes) {
      const delta = node.scrollWidth - node.clientWidth;
      if (delta > 1) {
        offenders.push({
          tag: node.tagName.toLowerCase(),
          className: typeof node.className === "string" ? node.className : "",
          scrollWidth: node.scrollWidth,
          clientWidth: node.clientWidth,
          overflowPx: delta,
        });
      }
    }
    return offenders;
  });
}

async function runStep(steps, name, fn) {
  const startedAt = Date.now();
  try {
    const detail = await fn();
    steps.push({ name, ok: true, ms: Date.now() - startedAt, detail: detail ?? null });
    return true;
  } catch (err) {
    steps.push({
      name,
      ok: false,
      ms: Date.now() - startedAt,
      error: err instanceof Error ? err.message : String(err),
    });
    return false;
  }
}

export async function runMobileWebKitJourney({
  targetUrl,
  storageState = null,
  outDir = null,
  viewport = { width: 390, height: 844 },
}) {
  const parsedTarget = new URL(targetUrl);
  assertTargetOrigin(parsedTarget.origin, "--url");
  if (storageState) {
    if (!existsSync(storageState)) {
      throw new Error(`storageState file not found: ${storageState}`);
    }
    assertPrivateFilePermissions(storageState);
  }

  const avail = resolveWebKitAvailability();
  if (!avail.available) {
    throw new Error(
      "Playwright WebKit browser is not installed. Install with:\n" +
        "  npx --prefix apps/web playwright install webkit",
    );
  }

  const { webkit } = loadPlaywright();
  const browser = await webkit.launch({
    headless: true,
    ...(avail.executablePath ? { executablePath: avail.executablePath } : {}),
  });

  const consoleErrors = [];
  const pageErrors = [];
  const httpErrors = [];
  const steps = [];

  try {
    const context = await browser.newContext({
      viewport,
      hasTouch: true,
      isMobile: true,
      deviceScaleFactor: 2,
      ...(storageState ? { storageState } : {}),
    });
    const page = await context.newPage();

    page.on("console", (msg) => {
      if (
        msg.type() === "error" &&
        !msg.text().includes("Failed to load resource: the server responded with a status of 404")
      ) {
        consoleErrors.push(msg.text());
      }
    });
    page.on("pageerror", (err) => {
      pageErrors.push(String(err));
    });
    page.on("response", (res) => {
      const status = res.status();
      const urlPath = res.url().split("?")[0];
      const expectedGeneralSnapshot404 =
        status === 404 && /\/api\/v1\/rooms\/[^/]+\/snapshot$/.test(urlPath);
      if (status >= 400 && !expectedGeneralSnapshot404) {
        httpErrors.push({ status, url: urlPath });
      }
    });

    await page.goto(targetUrl, { waitUntil: "load", timeout: 20_000 });
    await page.evaluate(() => document.fonts.ready.then(() => undefined));

    const signInHeading = page.getByRole("heading", { name: "Sign in", exact: true });
    const menuBtn = page.locator('[data-testid="mobile-menu-button"]');
    await Promise.race([
      menuBtn.waitFor({ state: "visible", timeout: 15_000 }),
      signInHeading.waitFor({ state: "visible", timeout: 15_000 }),
    ]).catch(() => undefined);

    if (await signInHeading.isVisible().catch(() => false)) {
      throw new Error(
        `WebKit mobile journey landed on Sign in screen at ${targetUrl}. Pass a valid --storage-state.`,
      );
    }

    // 1. Initial mobile layout + composer dock fit
    await runStep(steps, "initial-layout-and-dock-fit", async () => {
      await menuBtn.waitFor({ state: "visible", timeout: 10_000 });
      const dock = page.locator(".tq-rooms-composer-dock").first();
      await dock.waitFor({ state: "visible", timeout: 10_000 });
      const box = await dock.boundingBox();
      if (!box) throw new Error("Composer dock has no bounding box");
      if (box.y + box.height > viewport.height + 2) {
        throw new Error(
          `Composer dock clipped below mobile viewport (bottom=${Math.round(box.y + box.height)} > ${viewport.height})`,
        );
      }
      const overflow = await measureOverflow(page);
      if (overflow.length > 0) {
        throw new Error(`Initial horizontal overflow: ${JSON.stringify(overflow)}`);
      }
      return { dockBottom: Math.round(box.y + box.height), viewportHeight: viewport.height };
    });

    // 2. Hamburger menu -> Rooms tap (exact iOS Safari onBlur regression)
    await runStep(steps, "hamburger-menu-tap-rooms-drawer", async () => {
      await menuBtn.tap();
      const navMenu = page.locator('[data-testid="mobile-nav-menu"]');
      await navMenu.waitFor({ state: "visible", timeout: 5_000 });
      const roomsItem = navMenu.locator("button", { hasText: "Rooms" }).first();
      await roomsItem.tap();
      const roomsDrawer = page.locator('[data-testid="mobile-drawer-rooms"]');
      await roomsDrawer.waitFor({ state: "visible", timeout: 5_000 });
      const overflow = await measureOverflow(page);
      if (overflow.length > 0) {
        throw new Error(`Rooms drawer horizontal overflow: ${JSON.stringify(overflow)}`);
      }
      if (outDir) {
        await page.screenshot({
          path: join(outDir, "webkit-mobile-rooms-drawer.png"),
          animations: "disabled",
        });
      }
      return { drawerOpen: true };
    });

    // 3. Switch rooms inside drawer & verify roster visibility, then restore initial room
    await runStep(steps, "rooms-drawer-switch-and-roster", async () => {
      const roomsDrawer = page.locator('[data-testid="mobile-drawer-rooms"]');
      const roomButtons = roomsDrawer.locator("button[data-room-id]");
      const count = await roomButtons.count();
      if (count === 0) {
        throw new Error("No room buttons visible inside Rooms drawer");
      }

      const rosterEntries = roomsDrawer.locator(".tq-member");
      const rosterCount = await rosterEntries.count();
      if (rosterCount === 0) {
        throw new Error("No roster/participant rows visible inside Rooms drawer");
      }

      const activeBtn = roomsDrawer.locator('button[data-room-id][aria-current="page"]').first();
      const initialRoomId = (await activeBtn.count())
        ? await activeBtn.getAttribute("data-room-id")
        : await roomButtons.first().getAttribute("data-room-id");

      let switchedTo = null;
      if (count >= 2) {
        for (let i = 0; i < count; i += 1) {
          const candidate = roomButtons.nth(i);
          const candidateId = await candidate.getAttribute("data-room-id");
          if (candidateId && candidateId !== initialRoomId) {
            await candidate.tap();
            await roomsDrawer.waitFor({ state: "hidden", timeout: 5_000 });
            // Reopen drawer and confirm the selected room actually became active.
            const switcher = page.locator('[data-testid="mobile-room-switcher"]');
            await switcher.tap();
            await roomsDrawer.waitFor({ state: "visible", timeout: 5_000 });
            const confirmedActive = roomsDrawer.locator(
              `button[data-room-id="${candidateId}"][aria-current="page"]`,
            );
            if ((await confirmedActive.count()) === 0) {
              throw new Error(`Room switch tap did not activate room ${candidateId}`);
            }
            switchedTo = candidateId;
            break;
          }
        }
      }

      // Restore original room if we switched, otherwise close drawer.
      if (switchedTo && initialRoomId) {
        await roomsDrawer.locator(`button[data-room-id="${initialRoomId}"]`).first().tap();
        await roomsDrawer.waitFor({ state: "hidden", timeout: 5_000 });
      } else {
        await roomsDrawer.getByRole("button", { name: "Close drawer" }).tap();
        await roomsDrawer.waitFor({ state: "hidden", timeout: 5_000 });
      }
      return { roomCount: count, rosterCount, initialRoomId, switchedTo };
    });

    // 4. 1-tap header room title switcher -> Rooms drawer -> Close
    await runStep(steps, "one-tap-room-switcher-header", async () => {
      const switcher = page.locator('[data-testid="mobile-room-switcher"]');
      await switcher.waitFor({ state: "visible", timeout: 5_000 });
      await switcher.tap();
      const roomsDrawer = page.locator('[data-testid="mobile-drawer-rooms"]');
      await roomsDrawer.waitFor({ state: "visible", timeout: 5_000 });
      await roomsDrawer.getByRole("button", { name: "Close drawer" }).tap();
      await roomsDrawer.waitFor({ state: "hidden", timeout: 5_000 });
      return { openedAndClosed: true };
    });

    // 5. 1-tap participants count button -> Rooms and roster drawer -> Close
    await runStep(steps, "one-tap-participants-button", async () => {
      const participantsBtn = page.locator('[data-testid="mobile-participants-button"]');
      await participantsBtn.waitFor({ state: "visible", timeout: 5_000 });
      await participantsBtn.tap();
      const roomsDrawer = page.locator('[data-testid="mobile-drawer-rooms"]');
      await roomsDrawer.waitFor({ state: "visible", timeout: 5_000 });
      await roomsDrawer.getByRole("button", { name: "Close drawer" }).tap();
      await roomsDrawer.waitFor({ state: "hidden", timeout: 5_000 });
      return { openedAndClosed: true };
    });

    // 6. Hamburger menu -> Inspector drawer tap
    await runStep(steps, "hamburger-menu-tap-inspector-drawer", async () => {
      await menuBtn.tap();
      const navMenu = page.locator('[data-testid="mobile-nav-menu"]');
      await navMenu.waitFor({ state: "visible", timeout: 5_000 });
      const inspectorItem = navMenu.locator("button", { hasText: "Inspector" }).first();
      if ((await inspectorItem.count()) === 0) {
        // Shared-role rooms hide Inspector; close menu and record skipped.
        await menuBtn.tap();
        return { skippedForSharedRole: true };
      }
      await inspectorItem.tap();
      const inspectorDrawer = page.locator('[data-testid="mobile-drawer-inspector"]');
      await inspectorDrawer.waitFor({ state: "visible", timeout: 5_000 });
      await inspectorDrawer.getByRole("button", { name: "Close drawer" }).tap();
      await inspectorDrawer.waitFor({ state: "hidden", timeout: 5_000 });
      return { openedAndClosed: true };
    });

    // 7. Composer touch controls: Emoji popover, Audience toggle, Room controls
    await runStep(steps, "composer-touch-controls", async () => {
      const emojiBtn = page.locator('[data-testid="composer-emoji-btn"]');
      await emojiBtn.tap();
      const emojiPopover = page.locator('[data-testid="composer-emoji-popover"]');
      await emojiPopover.waitFor({ state: "visible", timeout: 5_000 });
      const emojiOverflow = await measureOverflow(page);
      if (emojiOverflow.length > 0) {
        throw new Error(`Emoji popover overflow: ${JSON.stringify(emojiOverflow)}`);
      }
      await emojiBtn.tap();
      await emojiPopover.waitFor({ state: "hidden", timeout: 5_000 });

      const audienceBtn = page.locator('[data-testid="composer-audience-toggle"]');
      const beforePressed = await audienceBtn.getAttribute("aria-pressed");
      await audienceBtn.tap();
      const afterPressed = await audienceBtn.getAttribute("aria-pressed");
      if (beforePressed === afterPressed) {
        throw new Error(`Audience toggle did not change aria-pressed (remained ${beforePressed})`);
      }
      // Restore initial state
      await audienceBtn.tap();

      const roomControlsBtn = page.locator('[data-testid="room-controls-button"]');
      if (await roomControlsBtn.isVisible().catch(() => false)) {
        await roomControlsBtn.tap();
        const panel = page.locator('[data-testid="room-controls-panel"]');
        await panel.waitFor({ state: "visible", timeout: 5_000 });
        const panelOverflow = await measureOverflow(page);
        if (panelOverflow.length > 0) {
          throw new Error(`Room controls overflow: ${JSON.stringify(panelOverflow)}`);
        }
        await roomControlsBtn.tap();
        await panel.waitFor({ state: "hidden", timeout: 5_000 });
      }

      return { audienceToggled: `${beforePressed}->${afterPressed}` };
    });

    await context.close();
  } finally {
    await browser.close();
  }

  const allStepsOk = steps.length > 0 && steps.every((s) => s.ok);
  const ok =
    allStepsOk &&
    consoleErrors.length === 0 &&
    pageErrors.length === 0 &&
    httpErrors.length === 0;

  return {
    ok,
    engine: "webkit",
    viewport: `${viewport.width}x${viewport.height}`,
    steps_run: steps.length,
    steps,
    console_errors: consoleErrors,
    page_errors: pageErrors,
    http_errors: httpErrors,
  };
}

// Standalone CLI entrypoint
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const args = process.argv.slice(2);
  let url = null;
  let storageState = null;
  let asPersona = "owner";
  let stateDir = defaultStateDir();
  let outDir = join(os.tmpdir(), `terminalq-webkit-mobile-${Date.now()}`);
  let json = false;

  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i];
    if (arg === "--url") url = args[++i];
    else if (arg === "--storage-state") storageState = resolve(args[++i]);
    else if (arg === "--as") asPersona = args[++i];
    else if (arg === "--state-dir") stateDir = resolve(args[++i]);
    else if (arg === "--out") outDir = resolve(args[++i]);
    else if (arg === "--json") json = true;
    else if (arg === "-h" || arg === "--help") {
      process.stdout.write(
        "Usage: node scripts/dev/mobile-webkit-journey.mjs [--url ORIGIN] [--storage-state PATH] [--as PERSONA] [--out DIR] [--json]\n",
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  ensurePrivateDir(outDir);
  const workbench = loadActiveWorkbenchState(stateDir);
  if (!url) {
    if (!workbench?.web_origin) {
      throw new Error("No --url provided and no running dev-workbench found.");
    }
    url = workbench.web_origin;
  }
  if (!storageState && workbench?.storage_states?.[asPersona]) {
    storageState = workbench.storage_states[asPersona];
  }

  runMobileWebKitJourney({ targetUrl: url, storageState, outDir })
    .then((report) => {
      writeFileSync(join(outDir, "webkit-mobile-report.json"), JSON.stringify(report, null, 2) + "\n", {
        mode: 0o600,
      });
      if (json) {
        process.stdout.write(JSON.stringify(report, null, 2) + "\n");
      } else {
        process.stdout.write(
          `\nWebKit Mobile Journey ${report.ok ? "PASSED" : "FAILED"} (${url}, ${report.viewport})\n` +
            `  Steps run: ${report.steps_run}\n` +
            `  Console errors: ${report.console_errors.length}, Page errors: ${report.page_errors.length}, HTTP >=400: ${report.http_errors.length}\n`,
        );
        for (const step of report.steps) {
          process.stdout.write(
            `  [${step.ok ? "PASS" : "FAIL"}] ${step.name} (${step.ms}ms)${step.error ? ` — ${step.error}` : ""}\n`,
          );
        }
      }
      process.exit(report.ok ? 0 : 1);
    })
    .catch((err) => {
      process.stderr.write(`mobile-webkit-journey error: ${err instanceof Error ? err.message : String(err)}\n`);
      process.exit(1);
    });
}
