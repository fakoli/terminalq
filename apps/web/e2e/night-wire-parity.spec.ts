import AxeBuilder from "@axe-core/playwright";
import { expect, test as base } from "@playwright/test";
import type { Locator, Page } from "@playwright/test";

import {
  NIGHT_WIRE_EPHEMERAL_MASK_SELECTORS,
  NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO,
  NIGHT_WIRE_PARITY_VIEWPORTS,
  NIGHT_WIRE_REFLOW_WIDTH_PX,
  isNightWirePlaywrightConfig,
  launchNightWireSyntheticSession,
  openNightWirePage,
  type NightWireSyntheticSession,
} from "./night-wire.playwright.config";

const WCAG_22_AA_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

const test = base.extend<object, { nightWireSession: NightWireSyntheticSession }>({
  nightWireSession: [
    async ({ browser }, use, workerInfo) => {
      if (!isNightWirePlaywrightConfig(workerInfo.config.configFile)) {
        await use({
          origin: "",
          sessionId: "",
          cookies: [],
          stop: async () => undefined,
        });
        return;
      }
      const session = await launchNightWireSyntheticSession(browser, {
        label: "parity",
        seedScenario: true,
      });
      try {
        await use(session);
      } finally {
        await session.stop();
      }
    },
    { scope: "worker" },
  ],
});

test.beforeEach(({}, testInfo) => {
  test.skip(
    !isNightWirePlaywrightConfig(testInfo.config.configFile),
    "Isolated Night Wire qualification suite: run with -c e2e/night-wire.playwright.config.ts",
  );
});

async function expectZeroAxeViolations(page: Page, contextLabel: string): Promise<void> {
  // Wait for CSS entrance animations and state transitions (e.g. dispatch fade-in, chip deselection)
  // to reach settled final-frame styles before measuring rendered color contrast with axe-core.
  await page.waitForFunction(() => {
    const cards = Array.from(document.querySelectorAll(".nightwire-dispatch"));
    const cardsSettled = cards.every((el) => Number.parseFloat(getComputedStyle(el).opacity) >= 0.99);
    const activeTransitions = document
      .getAnimations()
      .filter((anim) => anim.playState === "running" && anim.effect?.getComputedTiming().iterations === 1);
    return cardsSettled && activeTransitions.length === 0;
  });
  const results = await new AxeBuilder({ page }).withTags(WCAG_22_AA_TAGS).analyze();
  const violations = results.violations.map((v) => ({
    id: v.id,
    impact: v.impact,
    help: v.help,
    nodes: v.nodes.map((n) => ({ target: n.target, failureSummary: n.failureSummary })),
  }));
  expect(violations, `Expected zero WCAG 2.2 AA axe violations (${contextLabel})`).toEqual([]);
}

async function expectVisibleFocusIndicator(locator: Locator, label: string): Promise<void> {
  await expect(locator, `${label} should be focused`).toBeFocused();
  const metrics = await locator.evaluate((element) => {
    const style = getComputedStyle(element);
    const rect = element.getBoundingClientRect();
    return {
      outlineStyle: style.outlineStyle,
      outlineWidthPx: Number.parseFloat(style.outlineWidth),
      outlineColor: style.outlineColor,
      inViewport:
        rect.width > 0 &&
        rect.height > 0 &&
        rect.left >= 0 &&
        rect.top >= 0 &&
        rect.right <= window.innerWidth + 1 &&
        rect.bottom <= window.innerHeight + 1,
    };
  });

  expect(metrics.outlineStyle, `${label} must render a visible outline`).not.toBe("none");
  expect(metrics.outlineWidthPx, `${label} focus outline must be >= 2px`).toBeGreaterThanOrEqual(2);
  expect(metrics.outlineColor, `${label} focus outline must not be transparent`).not.toBe(
    "rgba(0, 0, 0, 0)",
  );
  expect(metrics.inViewport, `${label} must be visible inside the viewport when focused`).toBe(
    true,
  );
}

test.describe("Night Wire visual parity, tokens, accessibility, reduced motion, and reflow", () => {
  test("verifies computed Impeccable tokens, 0px radii, zero box-shadows, local fonts, and 1440x900 first-viewport visibility", async ({
    browser,
    nightWireSession,
  }) => {
    const fontResponses: Array<{ url: string; status: number }> = [];
    const { context, page, externalRequests, pageErrors } = await openNightWirePage(
      browser,
      nightWireSession,
      { viewport: { width: 1440, height: 900 } },
    );

    try {
      // Reload once while passively capturing local .woff2 font HTTP responses.
      page.on("response", (response) => {
        const url = response.url();
        if (url.includes("/fonts/") && url.endsWith(".woff2")) {
          fontResponses.push({ url, status: response.status() });
        }
      });
      await page.reload({ waitUntil: "load" });
      await expect(page.locator("main#night-wire-main")).toHaveAttribute(
        "data-workspace-state",
        "ready",
      );
      await page.evaluate(async () => {
        await document.fonts.ready;
      });

      expect(externalRequests, "Zero external/Google Font network requests allowed").toEqual([]);
      expect(pageErrors, "Zero uncaught page errors expected").toEqual([]);
      expect(fontResponses.length, "Self-hosted .woff2 fonts must load from 127.0.0.1").toBeGreaterThan(
        0,
      );
      for (const font of fontResponses) {
        expect(font.url.startsWith(nightWireSession.origin)).toBe(true);
        expect(font.status, `Font ${font.url} must return HTTP 200`).toBe(200);
      }
      await expect(page.locator('[data-asset-status="degraded"]')).toHaveCount(0);

      // Verify all five specialist agents and core Night Wire structures render.
      for (const callsign of ["ATLAS", "MARA", "VIGIL", "QUILL", "LEDGER"]) {
        await expect(
          page.locator(`.nightwire-desk button.nightwire-agent[data-agent="${callsign}"]`),
        ).toBeVisible();
      }
      await expect(page.locator(".nightwire-verdict-cell")).toHaveCount(3);
      await expect(page.locator(".nightwire-dissent-line")).toBeVisible();
      await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
      await expect(page.locator(".nightwire-book-row")).toHaveCount(7);
      await expect(page.locator('.nightwire-ledger-row[data-status="flag"]')).toBeVisible();

      const audit = await page.evaluate(() => {
        const loadedFamilies = new Set<string>();
        document.fonts.forEach((face) => {
          if (face.status === "loaded") {
            loadedFamilies.add(face.family.replaceAll(/^['"]+|['"]+$/g, ""));
          }
        });

        const app = document.querySelector(".nightwire-app");
        const masthead = document.querySelector("header.nightwire-masthead");
        const lede = document.querySelector(".nightwire-lede");
        const askSend = document.querySelector(".nightwire-ask-send");
        const wordmark = document.querySelector(".nightwire-wordmark");
        const dispatchText = document.querySelector(".nightwire-dispatch-text");
        const bookTable = document.querySelector(".nightwire-book-table");

        const nonZeroRadii: string[] = [];
        const boxShadows: string[] = [];
        const gradients: string[] = [];
        const backdropFilters: string[] = [];

        const root = document.querySelector(".nightwire-app");
        const allNodes = root ? [root, ...root.querySelectorAll("*")] : [];
        for (const el of allNodes) {
          const style = getComputedStyle(el);
          if (
            style.borderTopLeftRadius !== "0px" ||
            style.borderTopRightRadius !== "0px" ||
            style.borderBottomRightRadius !== "0px" ||
            style.borderBottomLeftRadius !== "0px"
          ) {
            nonZeroRadii.push(`${el.tagName}.${el.className}: ${style.borderRadius}`);
          }
          if (style.boxShadow !== "none") {
            boxShadows.push(`${el.tagName}.${el.className}: ${style.boxShadow}`);
          }
          if (style.backgroundImage !== "none") {
            gradients.push(`${el.tagName}.${el.className}: ${style.backgroundImage}`);
          }
          const bf = style.getPropertyValue("backdrop-filter");
          if (bf && bf !== "none") {
            backdropFilters.push(`${el.tagName}.${el.className}: ${bf}`);
          }
        }

        const inFirstViewport = (selector: string) => {
          const el = document.querySelector(selector);
          if (!el) {
            return { selector, found: false, visible: false, rect: null };
          }
          const rect = el.getBoundingClientRect();
          const visible =
            rect.width > 0 &&
            rect.height > 0 &&
            rect.top >= 0 &&
            rect.top < window.innerHeight &&
            rect.left >= 0 &&
            rect.right <= window.innerWidth + 1;
          return {
            selector,
            found: true,
            visible,
            rect: {
              x: Math.round(rect.x),
              y: Math.round(rect.y),
              w: Math.round(rect.width),
              h: Math.round(rect.height),
            },
          };
        };

        return {
          loadedFamilies: [...loadedFamilies],
          appBg: app ? getComputedStyle(app).backgroundColor : "",
          mastheadBg: masthead ? getComputedStyle(masthead).backgroundColor : "",
          mastheadColor: masthead ? getComputedStyle(masthead).color : "",
          mastheadHeight: masthead ? Math.round(masthead.getBoundingClientRect().height) : 0,
          ledeBg: lede ? getComputedStyle(lede).backgroundColor : "",
          askSendBg: askSend ? getComputedStyle(askSend).backgroundColor : "",
          wordmarkFont: wordmark ? getComputedStyle(wordmark).fontFamily : "",
          dispatchBodyFont: dispatchText ? getComputedStyle(dispatchText).fontFamily : "",
          bookMonoFont: bookTable ? getComputedStyle(bookTable).fontFamily : "",
          nonZeroRadii,
          boxShadows,
          gradients,
          backdropFilters,
          firstViewportChecks: [
            inFirstViewport("header.nightwire-masthead"),
            inFirstViewport(".nightwire-desk"),
            inFirstViewport('.nightwire-desk button[data-agent="LEDGER"]'),
            inFirstViewport(".nightwire-question"),
            inFirstViewport(".nightwire-lede"),
            inFirstViewport(".nightwire-verdict"),
            inFirstViewport(".nightwire-dissent-line"),
            inFirstViewport(".nightwire-dispatch"),
            inFirstViewport(".nightwire-ask-zone"),
            inFirstViewport(".nightwire-panel-mandate"),
            inFirstViewport(".nightwire-panel-book"),
            inFirstViewport(".nightwire-book-flag"),
          ],
        };
      });

      expect(audit.loadedFamilies).toEqual(
        expect.arrayContaining(["Spectral", "Archivo", "Azeret Mono"]),
      );
      expect(audit.appBg).toBe("rgb(14, 12, 9)");
      expect(audit.mastheadBg).toBe("rgb(232, 152, 66)");
      expect(audit.mastheadColor).toBe("rgb(24, 17, 10)");
      expect(audit.mastheadHeight).toBe(46);
      expect(audit.ledeBg).toBe("rgb(25, 20, 12)");
      expect(audit.askSendBg).toBe("rgb(89, 192, 127)");
      expect(audit.wordmarkFont).toContain("Spectral");
      expect(audit.dispatchBodyFont).toContain("Archivo");
      expect(audit.bookMonoFont).toContain("Azeret Mono");
      expect(audit.nonZeroRadii, "All corners must remain sharp 0px").toEqual([]);
      expect(audit.boxShadows, "Zero box-shadows allowed in Night Wire").toEqual([]);
      expect(audit.gradients, "Zero CSS gradients allowed in Night Wire").toEqual([]);
      expect(audit.backdropFilters, "Zero backdrop-filter/glass allowed in Night Wire").toEqual([]);

      for (const check of audit.firstViewportChecks) {
        expect(check.found, `Expected ${check.selector} to exist`).toBe(true);
        expect(
          check.visible,
          `Expected ${check.selector} to be visible in 1440x900 first viewport (${JSON.stringify(check.rect)})`,
        ).toBe(true);
      }
    } finally {
      await context.close();
    }
  });

  for (const viewport of NIGHT_WIRE_PARITY_VIEWPORTS) {
    test(`matches committed visual baseline within <=0.5% perceptual diff at ${viewport.name}`, async ({
      browser,
      nightWireSession,
    }) => {
      const { context, page, externalRequests, pageErrors } = await openNightWirePage(
        browser,
        nightWireSession,
        {
          viewport: { width: viewport.width, height: viewport.height },
          reducedMotion: "reduce",
        },
      );

      try {
        expect(externalRequests).toEqual([]);
        expect(pageErrors).toEqual([]);

        // Assert real session identifiers rendered before masking ephemeral hex suffix for pixel diff.
        await expect(page.locator(".nightwire-thread-id")).toHaveText(/^THREAD ses_[0-9a-f]+$/);
        await expect(page.locator(".nightwire-session-meta")).toHaveText(
          /^ses_[0-9a-f]+ · opened \d{2}:\d{2} UTC$/,
        );

        // Optional unmasked captures for Swarm UI Timeline evidence.
        if (viewport.name === "1440x900" && process.env.NIGHT_WIRE_DESKTOP_SCREENSHOT_PATH) {
          await page.screenshot({ path: process.env.NIGHT_WIRE_DESKTOP_SCREENSHOT_PATH });
        }
        if (viewport.name === "390x844" && process.env.NIGHT_WIRE_MOBILE_SCREENSHOT_PATH) {
          await page.screenshot({ path: process.env.NIGHT_WIRE_MOBILE_SCREENSHOT_PATH });
        }

        const geometry = await page.evaluate(() => {
          const doc = document.documentElement;
          const masthead = document.querySelector("header.nightwire-masthead");
          const mastheadSub = document.querySelector(".nightwire-masthead-sub");
          const mastheadSession = document.querySelector(".nightwire-session");
          const desk = document.querySelector("aside.nightwire-desk")?.getBoundingClientRect();
          const wire = document.querySelector("main#night-wire-main")?.getBoundingClientRect();
          const side = document.querySelector("aside.nightwire-side")?.getBoundingClientRect();
          const ledeHead = document.querySelector(".nightwire-lede-head");
          return {
            scrollWidth: doc.scrollWidth,
            clientWidth: doc.clientWidth,
            mastheadHeight: masthead ? Math.round(masthead.getBoundingClientRect().height) : 0,
            mastheadSubDisplay: mastheadSub ? getComputedStyle(mastheadSub).display : "",
            mastheadSessionDisplay: mastheadSession ? getComputedStyle(mastheadSession).display : "",
            ledeFontSize: ledeHead ? getComputedStyle(ledeHead).fontSize : "",
            desk: desk ? { x: Math.round(desk.x), y: Math.round(desk.y), w: Math.round(desk.width) } : null,
            wire: wire ? { x: Math.round(wire.x), y: Math.round(wire.y), w: Math.round(wire.width) } : null,
            side: side ? { x: Math.round(side.x), y: Math.round(side.y), w: Math.round(side.width) } : null,
          };
        });

        expect(
          geometry.scrollWidth,
          `Zero horizontal overflow required at ${viewport.name}`,
        ).toBeLessThanOrEqual(geometry.clientWidth);
        expect(geometry.desk).not.toBeNull();
        expect(geometry.wire).not.toBeNull();
        expect(geometry.side).not.toBeNull();

        if (viewport.layout === "desktop") {
          expect(geometry.desk!.x).toBeLessThan(geometry.wire!.x);
          expect(geometry.wire!.x).toBeLessThan(geometry.side!.x);
          expect(geometry.desk!.w).toBe(236);
          expect(geometry.side!.w).toBe(290);
          expect(geometry.mastheadHeight).toBe(46);
          expect(geometry.ledeFontSize).toBe("24px");
        } else if (viewport.layout === "medium") {
          expect(geometry.desk!.x).toBeLessThan(geometry.wire!.x);
          expect(geometry.wire!.x).toBeLessThan(geometry.side!.x);
          expect(geometry.desk!.w).toBe(204);
          expect(geometry.side!.w).toBe(262);
          expect(geometry.ledeFontSize).toBe("21px");
        } else {
          // Mobile conversation-first stack: wire -> desk -> side.
          expect(geometry.wire!.y).toBeLessThan(geometry.desk!.y);
          expect(geometry.desk!.y).toBeLessThan(geometry.side!.y);
          expect(geometry.mastheadHeight).toBe(40);
          expect(geometry.mastheadSubDisplay).toBe("none");
          expect(geometry.mastheadSessionDisplay).toBe("none");
        }

        const maskLocators = NIGHT_WIRE_EPHEMERAL_MASK_SELECTORS.map((selector) =>
          page.locator(selector),
        );

        await expect(page).toHaveScreenshot(`night-wire-${viewport.name}.png`, {
          maxDiffPixelRatio: NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO,
          animations: "disabled",
          caret: "hide",
          mask: maskLocators,
          maskColor: "#120F0B",
        });
      } finally {
        await context.close();
      }
    });
  }

  test("passes @axe-core/playwright WCAG 2.2 AA across desktop, mobile, expanded disclosures, filtered roster, and scope-sheet states", async ({
    browser,
    nightWireSession,
  }) => {
    // Desktop states (ready, expanded chips/query/ledger, filtered roster).
    const desktop = await openNightWirePage(browser, nightWireSession, {
      viewport: { width: 1440, height: 900 },
    });
    try {
      const { page } = desktop;
      await expect(page.locator("header.nightwire-masthead")).toBeVisible();
      await expect(page.locator("main#night-wire-main")).toBeVisible();
      await expect(page.locator('aside[aria-label="The desk"]')).toBeVisible();
      await expect(page.locator('aside[aria-label="Mandate, book and ledger"]')).toBeVisible();
      await expect(page.locator("h1")).toHaveCount(1);

      await expectZeroAxeViolations(page, "desktop 1440x900 ready state");

      // Expand source chip, Show query, and Show full ledger, then filter by VIGIL.
      await page.locator(".nightwire-lede .nightwire-src-chip").first().click();
      await page.locator(".nightwire-query-toggle").first().click();
      await page.locator(".nightwire-ledger-toggle").click();
      await page.locator('.nightwire-desk button[data-agent="VIGIL"]').click();

      await expectZeroAxeViolations(
        page,
        "desktop 1440x900 expanded source chip, query block, full ledger, and VIGIL filter",
      );
    } finally {
      await desktop.context.close();
    }

    // Mobile 390x844 ready state.
    const mobile = await openNightWirePage(browser, nightWireSession, {
      viewport: { width: 390, height: 844 },
    });
    try {
      await expectZeroAxeViolations(mobile.page, "mobile 390x844 ready state");
    } finally {
      await mobile.context.close();
    }

    // Isolated session for re-briefing compare drawer + honest scope-sheet axe checks.
    const statefulSession = await launchNightWireSyntheticSession(browser, {
      label: "parity-axe-states",
      seedScenario: true,
    });
    try {
      const stateful = await openNightWirePage(browser, statefulSession, {
        viewport: { width: 1440, height: 900 },
      });
      try {
        const { page } = stateful;

        // Re-brief to Conservative and open BriefingHistoryBar comparison panel.
        await page.locator("#nightwire-mandate-risk").selectOption("conservative");
        await expect(page.locator(".nightwire-verdict")).toContainText("CAP NOW");
        const compareBtn = page.locator(".nightwire-version-compare-btn");
        await expect(compareBtn).toBeVisible();
        await compareBtn.click();
        await expect(page.locator(".nightwire-version-compare")).toBeVisible();
        await expectZeroAxeViolations(
          page,
          "desktop 1440x900 re-briefed conservative state with version comparison open",
        );

        // Unmatched prompt -> honest scope-sheet state.
        const askInput = page.locator("#nightwire-ask-input");
        await askInput.fill("Should I speculate on pork bellies tomorrow?");
        await page.locator("button.nightwire-ask-send").click();
        await expect(page.locator('[data-nightwire-state="scope-sheet"]')).toBeVisible();
        await expectZeroAxeViolations(page, "desktop 1440x900 honest scope-sheet state");
      } finally {
        await stateful.context.close();
      }
    } finally {
      await statefulSession.stop();
    }
  });

  test("suppresses animations under prefers-reduced-motion: reduce and preserves focus across keyboard walkthrough and live updates", async ({
    browser,
  }) => {
    const session = await launchNightWireSyntheticSession(browser, {
      label: "parity-motion-kbd",
      seedScenario: true,
    });
    try {
      const { context, page } = await openNightWirePage(browser, session, {
        viewport: { width: 1440, height: 900 },
        reducedMotion: "reduce",
      });
      try {
        // 1. Reduced-motion assertions.
        const motion = await page.evaluate(() => {
          const reducedMatches = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
          const dispatch = document.querySelector(".nightwire-dispatch");
          const wireScroll = document.querySelector(".nightwire-wire-scroll");
          const agent = document.querySelector(".nightwire-agent");
          const send = document.querySelector(".nightwire-ask-send");

          const parseDurationMs = (raw: string): number => {
            const first = raw.split(",")[0]?.trim() ?? "0s";
            if (first.endsWith("ms")) return Number.parseFloat(first);
            if (first.endsWith("s")) return Number.parseFloat(first) * 1000;
            return Number.parseFloat(first);
          };

          return {
            reducedMatches,
            dispatchAnimationName: dispatch ? getComputedStyle(dispatch).animationName : "",
            dispatchFilter: dispatch ? getComputedStyle(dispatch).filter : "",
            dispatchOpacity: dispatch ? getComputedStyle(dispatch).opacity : "",
            wireScrollBehavior: wireScroll ? getComputedStyle(wireScroll).scrollBehavior : "",
            agentTransitionMs: agent ? parseDurationMs(getComputedStyle(agent).transitionDuration) : -1,
            sendTransitionMs: send ? parseDurationMs(getComputedStyle(send).transitionDuration) : -1,
          };
        });

        expect(motion.reducedMatches).toBe(true);
        expect(motion.dispatchAnimationName).toBe("none");
        expect(motion.dispatchFilter).toBe("none");
        expect(motion.dispatchOpacity).toBe("1");
        expect(motion.wireScrollBehavior).toBe("auto");
        expect(motion.agentTransitionMs).toBeLessThanOrEqual(0.01);
        expect(motion.sendTransitionMs).toBeLessThanOrEqual(0.01);

        // 2. Keyboard-only tab walkthrough + focus preservation across filter & Escape.
        await page.bringToFront();
        const skipLink = page.locator("a.nightwire-skip-link");
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(skipLink, "skip link");

        const allButton = page.locator('.nightwire-desk button[data-agent="ALL"]');
        const atlasButton = page.locator('.nightwire-desk button[data-agent="ATLAS"]');
        const maraButton = page.locator('.nightwire-desk button[data-agent="MARA"]');

        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(allButton, "ALL DISPATCHES roster button");

        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(atlasButton, "ATLAS roster button");
        await page.keyboard.press("Enter");
        await expect(atlasButton).toHaveAttribute("aria-pressed", "true");
        await expectVisibleFocusIndicator(atlasButton, "ATLAS button after Enter filter update");
        await expect(page.locator('[data-nightwire-live-region="workspace"]')).toContainText(
          "ATLAS",
        );

        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(maraButton, "MARA roster button");
        await page.keyboard.press("Space");
        await expect(maraButton).toHaveAttribute("aria-pressed", "true");
        await expectVisibleFocusIndicator(maraButton, "MARA button after Space filter update");

        // Escape resets filter while preserving focus on MARA button.
        await page.keyboard.press("Escape");
        await expect(allButton).toHaveAttribute("aria-pressed", "true");
        await expectVisibleFocusIndicator(maraButton, "MARA button after Escape filter reset");

        // '/' focuses the Ask input; Tab reaches File submit button.
        const askInput = page.locator("#nightwire-ask-input");
        await page.keyboard.press("/");
        await expectVisibleFocusIndicator(askInput, "ask input after '/' shortcut");

        const fileButton = page.locator("button.nightwire-ask-send");
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(fileButton, "File submit button");

        // 3. Focus preserved across live mandate re-briefing & reduced-motion suppresses status flash.
        const riskSelect = page.locator("#nightwire-mandate-risk");
        await riskSelect.focus();
        await expectVisibleFocusIndicator(riskSelect, "Mandate Risk band select");
        await riskSelect.selectOption("conservative");
        await expect(page.locator(".nightwire-verdict")).toContainText("CAP NOW");
        await expect(page.locator(".nightwire-mandate-status")).not.toHaveClass(/is-flash/);
        await expectVisibleFocusIndicator(
          riskSelect,
          "Mandate Risk band select after live re-briefing",
        );
      } finally {
        await context.close();
      }
    } finally {
      await session.stop();
    }
  });

  test(`reflows cleanly at ${NIGHT_WIRE_REFLOW_WIDTH_PX}px CSS width with zero horizontal page scroll outside <pre> query blocks`, async ({
    browser,
  }) => {
    const session = await launchNightWireSyntheticSession(browser, {
      label: "parity-reflow-320",
      seedScenario: true,
    });
    try {
      const { context, page } = await openNightWirePage(browser, session, {
        viewport: { width: NIGHT_WIRE_REFLOW_WIDTH_PX, height: 640 },
        reducedMotion: "reduce",
      });
      try {
        const assertZeroPageOverflow = async (stateLabel: string) => {
          const metrics = await page.evaluate(() => {
            const doc = document.documentElement;
            const selectors = [
              "header.nightwire-masthead",
              "main#night-wire-main",
              "aside.nightwire-desk",
              "aside.nightwire-side",
              "#nightwire-ask-input",
              "button.nightwire-ask-send",
            ];
            const boxes = selectors.map((selector) => {
              const el = document.querySelector(selector);
              const rect = el?.getBoundingClientRect();
              return {
                selector,
                found: Boolean(el),
                width: rect ? Math.round(rect.width) : 0,
                right: rect ? Math.round(rect.right) : -1,
              };
            });
            return {
              scrollWidth: doc.scrollWidth,
              clientWidth: doc.clientWidth,
              boxes,
            };
          });

          expect(
            metrics.scrollWidth,
            `320px page scrollWidth must be <= clientWidth (${stateLabel})`,
          ).toBeLessThanOrEqual(metrics.clientWidth);
          for (const box of metrics.boxes) {
            expect(box.found, `Expected ${box.selector} at 320px (${stateLabel})`).toBe(true);
            expect(box.width, `${box.selector} width > 0 at 320px (${stateLabel})`).toBeGreaterThan(
              0,
            );
            expect(
              box.right,
              `${box.selector} must stay within 320px (${stateLabel})`,
            ).toBeLessThanOrEqual(NIGHT_WIRE_REFLOW_WIDTH_PX + 1);
          }
        };

        await assertZeroPageOverflow("ready state");

        // Expand source chip, <pre> query block, and full ledger at 320px.
        await page.locator(".nightwire-lede .nightwire-src-chip").first().click();
        await page.locator(".nightwire-query-toggle").first().click();
        await expect(page.locator("pre.nightwire-query-block").first()).toBeVisible();
        await page.locator(".nightwire-ledger-toggle").click();
        await assertZeroPageOverflow("expanded source chip + <pre> query block + full ledger");

        // Unmatched prompt -> scope-sheet state at 320px.
        await page.locator("#nightwire-ask-input").fill("What is the weather in Tokyo?");
        await page.locator("button.nightwire-ask-send").click();
        await expect(page.locator('[data-nightwire-state="scope-sheet"]')).toBeVisible();
        await assertZeroPageOverflow("scope-sheet state");
      } finally {
        await context.close();
      }
    } finally {
      await session.stop();
    }
  });
});
