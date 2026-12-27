import AxeBuilder from "@axe-core/playwright";
import { expect, test as base } from "@playwright/test";
import type { Locator, Page } from "@playwright/test";

import {
  NIGHT_WIRE_BASELINE_STATES,
  NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO,
  NIGHT_WIRE_REFLOW_WIDTH_PX,
  NIGHT_WIRE_ROOM_ID,
  isNightWirePlaywrightConfig,
  launchNightWireSyntheticSession,
  openNightWirePage,
  type NightWireSyntheticSession,
} from "./night-wire.playwright.config";

const WCAG_22_AA_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const MOBILE_COMPOSER_MAX_HEIGHT_PX = 108;
const MOBILE_TOUCH_TARGET_MIN_PX = 36;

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
      .filter(
        (anim) => anim.playState === "running" && anim.effect?.getComputedTiming().iterations === 1,
      );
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

test.describe("Night Wire v2 unmasked fold parity, tokens, threads, privacy, accessibility, reduced motion, and reflow", () => {
  test("verifies flush y=0 masthead, hidden ready runtime banner, visible PRIVACY drawer, collapsed @desk thread, 1440x900 fold budgets, and Impeccable tokens", async ({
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

      // Verify all five specialist agents, collapsed thread bar, header PINNED pill, and right rail render.
      for (const callsign of ["ATLAS", "MARA", "VIGIL", "QUILL", "LEDGER"]) {
        await expect(
          page.locator(`.nightwire-desk button.nightwire-agent[data-agent="${callsign}"]`),
        ).toBeVisible();
      }
      await expect(page.locator(".nightwire-verdict-cell")).toHaveCount(3);
      await expect(page.locator(".nightwire-dissent-line")).toBeVisible();
      await expect(page.getByTestId("nightwire-pin-pill")).toBeVisible();
      await expect(page.locator(".nightwire-book-row")).toHaveCount(7);
      await expect(page.locator(".nightwire-ledger-row")).toHaveCount(3);
      await expect(page.locator('.nightwire-ledger-row[data-status="flag"]')).toBeVisible();

      // Default collapsed @desk specialist thread: aria-expanded="false" and 0 expanded dispatch cards.
      const threadToggle = page.getByTestId("nightwire-thread-toggle");
      await expect(threadToggle).toBeVisible();
      await expect(threadToggle).toHaveAttribute("aria-expanded", "false");
      await expect(page.locator(".nightwire-dispatch")).toHaveCount(0);

      // Compute exact unmasked DOM geometry & Impeccable token audit directly in Chromium.
      const audit = await page.evaluate(() => {
        const loadedFamilies = new Set<string>();
        document.fonts.forEach((face) => {
          if (face.status === "loaded") {
            loadedFamilies.add(face.family.replaceAll(/^['"]+|['"]+$/g, ""));
          }
        });

        const runtimeStatus = document.getElementById("terminalq-runtime-status");
        const runtimeStatusStyle = runtimeStatus ? getComputedStyle(runtimeStatus) : null;
        const runtimeStatusRect = runtimeStatus ? runtimeStatus.getBoundingClientRect() : null;

        const app = document.querySelector(".nightwire-app");
        const masthead = document.querySelector("header.nightwire-masthead");
        const mastheadRect = masthead?.getBoundingClientRect();
        const privacyBtn = document.querySelector('[data-testid="masthead-privacy-button"]');
        const privacyRect = privacyBtn?.getBoundingClientRect();
        const lede = document.querySelector(".nightwire-lede");
        const ledeRect = lede?.getBoundingClientRect();
        const questionRect = document.querySelector(".nightwire-question")?.getBoundingClientRect();
        const threadToggleRect = document
          .querySelector('[data-testid="nightwire-thread-toggle"]')
          ?.getBoundingClientRect();
        const askZoneRect = document.querySelector(".nightwire-ask-zone")?.getBoundingClientRect();
        const askSend = document.querySelector(".nightwire-ask-send");
        const wordmark = document.querySelector(".nightwire-wordmark");
        const mandateStatus = document.querySelector(".nightwire-mandate-status");
        const mandateStatusRect = mandateStatus?.getBoundingClientRect();
        const ledgerRows = Array.from(document.querySelectorAll(".nightwire-ledger-row"));
        const ledgerToggleRect = document
          .querySelector(".nightwire-ledger-toggle")
          ?.getBoundingClientRect();
        const disclaimerRect = document
          .querySelector(".nightwire-synth-note")
          ?.getBoundingClientRect();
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

        const toBox = (rect: DOMRect | undefined | null) =>
          rect
            ? {
                x: Math.round(rect.x),
                y: Math.round(rect.y),
                w: Math.round(rect.width),
                h: Math.round(rect.height),
                right: Math.round(rect.right),
                bottom: Math.round(rect.bottom),
              }
            : null;

        return {
          loadedFamilies: [...loadedFamilies],
          runtimeStatus: runtimeStatus
            ? {
                hiddenAttr: runtimeStatus.hasAttribute("hidden"),
                mode: runtimeStatus.getAttribute("data-mode"),
                status: runtimeStatus.getAttribute("data-status"),
                display: runtimeStatusStyle?.display ?? "",
                height: runtimeStatusRect ? Math.round(runtimeStatusRect.height) : -1,
              }
            : null,
          appBg: app ? getComputedStyle(app).backgroundColor : "",
          mastheadBg: masthead ? getComputedStyle(masthead).backgroundColor : "",
          mastheadColor: masthead ? getComputedStyle(masthead).color : "",
          mastheadBox: toBox(mastheadRect),
          privacyBox: toBox(privacyRect),
          ledeBg: lede ? getComputedStyle(lede).backgroundColor : "",
          askSendBg: askSend ? getComputedStyle(askSend).backgroundColor : "",
          wordmarkFont: wordmark ? getComputedStyle(wordmark).fontFamily : "",
          bookMonoFont: bookTable ? getComputedStyle(bookTable).fontFamily : "",
          questionBox: toBox(questionRect),
          ledeBox: toBox(ledeRect),
          threadToggleBox: toBox(threadToggleRect),
          askZoneBox: toBox(askZoneRect),
          mandateSummaryBox: toBox(mandateStatusRect),
          mandateSummaryWhiteSpace: mandateStatus ? getComputedStyle(mandateStatus).whiteSpace : "",
          ledgerRowBoxes: ledgerRows.map((row) => toBox(row.getBoundingClientRect())),
          ledgerToggleBox: toBox(ledgerToggleRect),
          disclaimerBox: toBox(disclaimerRect),
          nonZeroRadii,
          boxShadows,
          gradients,
          backdropFilters,
        };
      });

      // Runtime status banner must remain hidden in ready state while keeping data-mode/data-status.
      expect(audit.runtimeStatus).toEqual({
        hiddenAttr: true,
        mode: "synthetic",
        status: "ready",
        display: "none",
        height: 0,
      });

      // Masthead flush at y === 0, 46px tall, #E89842 with dark ink.
      expect(audit.mastheadBox?.y, "Masthead must sit flush at y = 0").toBe(0);
      expect(audit.mastheadBox?.h, "Desktop masthead must be 46px tall").toBe(46);
      expect(audit.appBg).toBe("rgb(14, 12, 9)");
      expect(audit.mastheadBg).toBe("rgb(232, 152, 66)");
      expect(audit.mastheadColor).toBe("rgb(24, 17, 10)");
      expect(audit.ledeBg).toBe("rgb(25, 20, 12)");
      expect(audit.askSendBg).toBe("rgb(89, 192, 127)");

      // Visible masthead PRIVACY [N] control never off-screen.
      expect(audit.privacyBox).not.toBeNull();
      expect(audit.privacyBox!.x).toBeGreaterThanOrEqual(0);
      expect(audit.privacyBox!.y).toBeGreaterThanOrEqual(0);
      expect(audit.privacyBox!.right).toBeLessThanOrEqual(1440);
      expect(audit.privacyBox!.bottom).toBeLessThanOrEqual(46);
      expect(audit.privacyBox!.w).toBeGreaterThan(50);

      // Desktop 1440x900 fold budgets: Question, Brief, and collapsed thread bar visible above askTop.
      expect(audit.askZoneBox).not.toBeNull();
      const askTop = audit.askZoneBox!.y;
      expect(audit.questionBox!.bottom, "Question block must sit above askTop").toBeLessThanOrEqual(
        askTop,
      );
      expect(audit.ledeBox!.bottom, "ATLAS Brief card must sit above askTop").toBeLessThanOrEqual(
        askTop,
      );
      expect(
        audit.threadToggleBox!.bottom,
        `Collapsed @desk thread bar (${JSON.stringify(audit.threadToggleBox)}) must be visible above askTop (${askTop})`,
      ).toBeLessThanOrEqual(askTop);

      // Single-line mandate summary & all 3 Ledger rows + toggle + disclaimer <= 900px.
      expect(audit.mandateSummaryWhiteSpace).toBe("nowrap");
      expect(
        audit.mandateSummaryBox!.h,
        "Mandate summary must stay single-line",
      ).toBeLessThanOrEqual(28);
      expect(audit.ledgerRowBoxes).toHaveLength(3);
      for (const [idx, rowBox] of audit.ledgerRowBoxes.entries()) {
        expect(
          rowBox!.bottom,
          `Ledger row ${idx + 1} must fit within 1440x900 first viewport`,
        ).toBeLessThanOrEqual(900);
      }
      expect(
        audit.ledgerToggleBox!.bottom,
        "SHOW FULL LEDGER button must fit <= 900px",
      ).toBeLessThanOrEqual(900);
      expect(
        audit.disclaimerBox!.bottom,
        "Ledger synthetic disclaimer must fit <= 900px",
      ).toBeLessThanOrEqual(900);

      // Self-hosted fonts & zero rounded/shadow/gradient/glass violations.
      expect(audit.loadedFamilies).toEqual(
        expect.arrayContaining(["Spectral", "Archivo", "Azeret Mono"]),
      );
      expect(audit.wordmarkFont).toContain("Spectral");
      expect(audit.bookMonoFont).toContain("Azeret Mono");
      expect(audit.nonZeroRadii, "All corners must remain sharp 0px").toEqual([]);
      expect(audit.boxShadows, "Zero box-shadows allowed in Night Wire").toEqual([]);
      expect(audit.gradients, "Zero CSS gradients allowed in Night Wire").toEqual([]);
      expect(audit.backdropFilters, "Zero backdrop-filter/glass allowed in Night Wire").toEqual([]);

      // Clicking thread bar expands inline specialist dispatches cleanly and confirms Archivo body font.
      await threadToggle.click();
      await expect(threadToggle).toHaveAttribute("aria-expanded", "true");
      await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
      const dispatchFont = await page
        .locator(".nightwire-dispatch-text")
        .first()
        .evaluate((el) => getComputedStyle(el).fontFamily);
      expect(dispatchFont).toContain("Archivo");

      // Masthead PRIVACY button opens room-scoped 4-tab drawer and restores focus on Escape.
      const privacyButton = page.getByTestId("masthead-privacy-button");
      await privacyButton.click();
      const drawer = page.getByTestId("privacy-drawer");
      await expect(drawer).toBeVisible();
      await expect(drawer).toHaveAttribute("data-scoped-room-id", NIGHT_WIRE_ROOM_ID);
      await expect(page.getByTestId("privacy-scope-banner")).toContainText(NIGHT_WIRE_ROOM_ID);
      for (const tabName of [/^SERVICES/i, /^MEMORY/i, /^ROOM PRIVACY/i, /^EXPORTS & PURGE/i]) {
        const tab = drawer.getByRole("tab", { name: tabName });
        await expect(tab).toBeVisible();
        await tab.click();
        await expect(tab).toHaveAttribute("aria-selected", "true");
      }
      await page.keyboard.press("Escape");
      await expect(drawer).toHaveCount(0);
      await expect(privacyButton).toBeFocused();
    } finally {
      await context.close();
    }
  });

  for (const baseline of NIGHT_WIRE_BASELINE_STATES) {
    test(`matches unmasked 5-state visual baseline (${baseline.id}) within <=0.5% diff with zero masked selectors`, async ({
      browser,
      nightWireSession,
    }) => {
      const { context, page, externalRequests, pageErrors } = await openNightWirePage(
        browser,
        nightWireSession,
        {
          viewport: { width: baseline.width, height: baseline.height },
          reducedMotion: "reduce",
        },
      );

      try {
        expect(externalRequests).toEqual([]);
        expect(pageErrors).toEqual([]);

        // Assert real session identifiers rendered unmasked.
        await expect(page.locator(".nightwire-thread-id")).toHaveText(/^THREAD ses_[0-9a-f]+$/);
        await expect(page.locator(".nightwire-session-meta")).toHaveText(
          /^ses_[0-9a-f]+ · opened \d{2}:\d{2} UTC$/,
        );

        if (baseline.state === "thread-expanded") {
          const toggle = page.getByTestId("nightwire-thread-toggle");
          await expect(toggle).toHaveAttribute("aria-expanded", "false");
          await toggle.click();
          await expect(toggle).toHaveAttribute("aria-expanded", "true");
          await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
          // Scroll wire slightly so the expanded amber rail, MARA, and VIGIL dissent are clearly visible.
          await page.evaluate(() => {
            const scroller = document.querySelector(".nightwire-wire-scroll");
            if (scroller) {
              scroller.scrollTop = 320;
            }
          });
        } else if (baseline.state === "privacy-drawer") {
          await page.getByTestId("masthead-privacy-button").click();
          const drawer = page.getByTestId("privacy-drawer");
          await expect(drawer).toBeVisible();
          await drawer.getByRole("tab", { name: /^ROOM PRIVACY/i }).click();
          await expect(drawer.getByTestId("room-privacy-section")).toBeVisible();
        }

        // Optional unmasked captures for external timeline evidence.
        if (baseline.id === "night-wire-1440x900" && process.env.NIGHT_WIRE_DESKTOP_SCREENSHOT_PATH) {
          await page.screenshot({ path: process.env.NIGHT_WIRE_DESKTOP_SCREENSHOT_PATH });
        }
        if (baseline.id === "night-wire-390x844" && process.env.NIGHT_WIRE_MOBILE_SCREENSHOT_PATH) {
          await page.screenshot({ path: process.env.NIGHT_WIRE_MOBILE_SCREENSHOT_PATH });
        }

        const geometry = await page.evaluate(() => {
          const doc = document.documentElement;
          const masthead = document.querySelector("header.nightwire-masthead");
          const mastheadRect = masthead?.getBoundingClientRect();
          const mastheadSub = document.querySelector(".nightwire-masthead-sub");
          const mastheadSession = document.querySelector(".nightwire-session");
          const mastheadClock = document.querySelector(".nightwire-clock");
          const privacyRect = document
            .querySelector('[data-testid="masthead-privacy-button"]')
            ?.getBoundingClientRect();
          const desk = document.querySelector("aside.nightwire-desk")?.getBoundingClientRect();
          const wire = document.querySelector("main#night-wire-main")?.getBoundingClientRect();
          const side = document.querySelector("aside.nightwire-side")?.getBoundingClientRect();
          const askZone = document.querySelector(".nightwire-ask-zone")?.getBoundingClientRect();
          const askInput = document.querySelector("#nightwire-ask-input")?.getBoundingClientRect();
          const askSend = document.querySelector(".nightwire-ask-send")?.getBoundingClientRect();
          const firstChip = document.querySelector(".nightwire-chip")?.getBoundingClientRect();
          const ledeHead = document.querySelector(".nightwire-lede-head");
          return {
            scrollWidth: doc.scrollWidth,
            clientWidth: doc.clientWidth,
            mastheadY: mastheadRect ? Math.round(mastheadRect.y) : -1,
            mastheadHeight: mastheadRect ? Math.round(mastheadRect.height) : 0,
            mastheadSubDisplay: mastheadSub ? getComputedStyle(mastheadSub).display : "",
            mastheadSessionDisplay: mastheadSession ? getComputedStyle(mastheadSession).display : "",
            mastheadClockDisplay: mastheadClock ? getComputedStyle(mastheadClock).display : "",
            privacyHeight: privacyRect ? Math.round(privacyRect.height) : 0,
            privacyRight: privacyRect ? Math.round(privacyRect.right) : -1,
            ledeFontSize: ledeHead ? getComputedStyle(ledeHead).fontSize : "",
            askZoneHeight: askZone ? Math.round(askZone.height) : 0,
            askInputHeight: askInput ? Math.round(askInput.height) : 0,
            askSendHeight: askSend ? Math.round(askSend.height) : 0,
            firstChipHeight: firstChip ? Math.round(firstChip.height) : 0,
            desk: desk
              ? { x: Math.round(desk.x), y: Math.round(desk.y), w: Math.round(desk.width) }
              : null,
            wire: wire
              ? { x: Math.round(wire.x), y: Math.round(wire.y), w: Math.round(wire.width) }
              : null,
            side: side
              ? { x: Math.round(side.x), y: Math.round(side.y), w: Math.round(side.width) }
              : null,
          };
        });

        expect(
          geometry.scrollWidth,
          `Zero horizontal overflow required for ${baseline.id}`,
        ).toBeLessThanOrEqual(geometry.clientWidth);
        expect(geometry.mastheadY, `Masthead must remain flush at y=0 (${baseline.id})`).toBe(0);
        expect(geometry.privacyRight, `PRIVACY button must stay inside viewport (${baseline.id})`).toBeLessThanOrEqual(
          baseline.width,
        );
        expect(geometry.desk).not.toBeNull();
        expect(geometry.wire).not.toBeNull();
        expect(geometry.side).not.toBeNull();

        if (baseline.layout === "desktop") {
          expect(geometry.desk!.x).toBeLessThan(geometry.wire!.x);
          expect(geometry.wire!.x).toBeLessThan(geometry.side!.x);
          expect(geometry.desk!.w).toBe(236);
          expect(geometry.side!.w).toBe(290);
          expect(geometry.mastheadHeight).toBe(46);
          expect(geometry.ledeFontSize).toBe("24px");
        } else if (baseline.layout === "medium") {
          expect(geometry.desk!.x).toBeLessThan(geometry.wire!.x);
          expect(geometry.wire!.x).toBeLessThan(geometry.side!.x);
          expect(geometry.desk!.w).toBe(204);
          expect(geometry.side!.w).toBe(262);
          expect(geometry.ledeFontSize).toBe("21px");
        } else {
          // Mobile 390x844 conversation-first stack: wire -> desk -> side, <= 108px idle sticky composer, >= 36px touch targets.
          expect(geometry.wire!.y).toBeLessThan(geometry.desk!.y);
          expect(geometry.desk!.y).toBeLessThan(geometry.side!.y);
          expect(geometry.mastheadHeight).toBe(40);
          expect(geometry.mastheadSubDisplay).toBe("none");
          expect(geometry.mastheadSessionDisplay).toBe("none");
          expect(geometry.mastheadClockDisplay).toBe("none");
          expect(
            geometry.askZoneHeight,
            `Mobile idle sticky composer height (${geometry.askZoneHeight}px) must stay <= ${MOBILE_COMPOSER_MAX_HEIGHT_PX}px`,
          ).toBeLessThanOrEqual(MOBILE_COMPOSER_MAX_HEIGHT_PX);
          expect(geometry.privacyHeight).toBeGreaterThanOrEqual(MOBILE_TOUCH_TARGET_MIN_PX);
          expect(geometry.firstChipHeight).toBeGreaterThanOrEqual(MOBILE_TOUCH_TARGET_MIN_PX);
          expect(geometry.askInputHeight).toBeGreaterThanOrEqual(MOBILE_TOUCH_TARGET_MIN_PX);
          expect(geometry.askSendHeight).toBeGreaterThanOrEqual(MOBILE_TOUCH_TARGET_MIN_PX);
        }

        // Unmasked screenshot parity check (zero mask selectors — D003).
        await expect(page).toHaveScreenshot(`${baseline.id}.png`, {
          maxDiffPixelRatio: NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO,
          animations: "disabled",
          caret: "hide",
        });
      } finally {
        await context.close();
      }
    });
  }

  test("verifies 960x720 compact desktop geometry and 320x844 WCAG 1.4.10 reflow with zero horizontal overflow", async ({
    browser,
    nightWireSession,
  }) => {
    // 1. Compact 960x720 three-column geometry check.
    const compact = await openNightWirePage(browser, nightWireSession, {
      viewport: { width: 960, height: 720 },
      reducedMotion: "reduce",
    });
    try {
      const compactMetrics = await compact.page.evaluate(() => {
        const doc = document.documentElement;
        const desk = document.querySelector("aside.nightwire-desk")?.getBoundingClientRect();
        const wire = document.querySelector("main#night-wire-main")?.getBoundingClientRect();
        const side = document.querySelector("aside.nightwire-side")?.getBoundingClientRect();
        return {
          scrollWidth: doc.scrollWidth,
          clientWidth: doc.clientWidth,
          deskW: desk ? Math.round(desk.width) : 0,
          sideW: side ? Math.round(side.width) : 0,
          deskX: desk ? Math.round(desk.x) : -1,
          wireX: wire ? Math.round(wire.x) : -1,
          sideX: side ? Math.round(side.x) : -1,
        };
      });
      expect(compactMetrics.scrollWidth).toBeLessThanOrEqual(compactMetrics.clientWidth);
      expect(compactMetrics.deskX).toBeLessThan(compactMetrics.wireX);
      expect(compactMetrics.wireX).toBeLessThan(compactMetrics.sideX);
      expect(compactMetrics.deskW).toBe(204);
      expect(compactMetrics.sideW).toBe(262);
    } finally {
      await compact.context.close();
    }

    // 2. 320x844 reflow check across ready, expanded thread/chip/query/ledger, and privacy drawer.
    const reflow = await openNightWirePage(browser, nightWireSession, {
      viewport: { width: NIGHT_WIRE_REFLOW_WIDTH_PX, height: 844 },
      reducedMotion: "reduce",
    });
    try {
      const { page } = reflow;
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
          expect(box.width, `${box.selector} width > 0 at 320px (${stateLabel})`).toBeGreaterThan(0);
          expect(
            box.right,
            `${box.selector} must stay within 320px (${stateLabel})`,
          ).toBeLessThanOrEqual(NIGHT_WIRE_REFLOW_WIDTH_PX + 1);
        }
      };

      await assertZeroPageOverflow("ready state");

      // Expand collapsed thread, source chip, <pre> query block, and full ledger at 320px.
      await page.getByTestId("nightwire-thread-toggle").click();
      await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
      await page.locator(".nightwire-lede .nightwire-src-chip").first().click();
      await page.locator(".nightwire-query-toggle").first().click();
      await expect(page.locator("pre.nightwire-query-block").first()).toBeVisible();
      await page.locator(".nightwire-ledger-toggle").click();
      await assertZeroPageOverflow("expanded thread + source chip + <pre> query block + full ledger");

      // Open room-scoped Privacy Drawer at 320px and verify drawer + page stay <= 320px with zero overflow.
      const privacyButton = page.getByTestId("masthead-privacy-button");
      await privacyButton.click();
      const drawer = page.getByTestId("privacy-drawer");
      await expect(drawer).toBeVisible();
      await assertZeroPageOverflow("privacy drawer open");
      const drawerRect = await drawer.evaluate((el) => {
        const rect = el.getBoundingClientRect();
        return {
          left: Math.round(rect.left),
          right: Math.round(rect.right),
          width: Math.round(rect.width),
        };
      });
      expect(drawerRect.left).toBeGreaterThanOrEqual(0);
      expect(drawerRect.width).toBeGreaterThan(0);
      expect(drawerRect.right).toBeLessThanOrEqual(NIGHT_WIRE_REFLOW_WIDTH_PX + 1);
      await page.keyboard.press("Escape");
      await expect(drawer).toHaveCount(0);
      await expect(privacyButton).toBeFocused();
    } finally {
      await reflow.context.close();
    }
  });

  test("passes @axe-core/playwright WCAG 2.2 AA across desktop, expanded thread, privacy drawer, re-brief delta, scope-sheet, and mobile views", async ({
    browser,
    nightWireSession,
  }) => {
    // 1. Desktop 1440x900: default collapsed, expanded thread/disclosures, VIGIL filter, and Privacy Drawer.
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

      await expectZeroAxeViolations(page, "desktop 1440x900 default collapsed thread state");

      // Expand collapsed @desk thread, source chip, Show query, full ledger, and VIGIL filter.
      await page.getByTestId("nightwire-thread-toggle").click();
      await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
      await page.locator(".nightwire-lede .nightwire-src-chip").first().click();
      await page.locator(".nightwire-query-toggle").first().click();
      await page.locator(".nightwire-ledger-toggle").click();
      await page.locator('.nightwire-desk button[data-agent="VIGIL"]').click();
      await expectZeroAxeViolations(
        page,
        "desktop 1440x900 expanded thread, source chip, query block, full ledger, and VIGIL filter",
      );

      // Open 4-tab Privacy Drawer and audit ROOM PRIVACY tab.
      await page.getByTestId("masthead-privacy-button").click();
      const drawer = page.getByTestId("privacy-drawer");
      await expect(drawer).toBeVisible();
      await drawer.getByRole("tab", { name: /^ROOM PRIVACY/i }).click();
      await expectZeroAxeViolations(page, "desktop 1440x900 Privacy Drawer (ROOM PRIVACY tab)");
      await page.keyboard.press("Escape");
      await expect(drawer).toHaveCount(0);
    } finally {
      await desktop.context.close();
    }

    // 2. Mobile 390x844 ready state.
    const mobile = await openNightWirePage(browser, nightWireSession, {
      viewport: { width: 390, height: 844 },
    });
    try {
      await expectZeroAxeViolations(mobile.page, "mobile 390x844 default ready state");
    } finally {
      await mobile.context.close();
    }

    // 3. Isolated stateful session for re-briefing delta table, scope-sheet axe, and 320px scope-sheet reflow.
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

        // Re-brief to Conservative; row-aligned RebriefDeltaTable opens by default.
        await page.locator("#nightwire-mandate-risk").selectOption("conservative");
        await expect(page.locator(".nightwire-verdict")).toContainText("CAP NOW");
        const comparePanel = page.locator(".nightwire-version-compare");
        await expect(comparePanel).toBeVisible();
        await expectZeroAxeViolations(
          page,
          "desktop 1440x900 re-briefed conservative state with row-aligned RebriefDeltaTable open",
        );

        // Unmatched prompt -> honest scope-sheet state.
        const askInput = page.locator("#nightwire-ask-input");
        await askInput.fill("Should I speculate on pork bellies tomorrow?");
        await page.locator("button.nightwire-ask-send").click();
        await expect(page.locator('[data-nightwire-state="scope-sheet"]')).toBeVisible();
        await expectZeroAxeViolations(page, "desktop 1440x900 honest scope-sheet state");

        // Verify scope-sheet also reflows cleanly at 320x844 with zero horizontal overflow.
        await page.setViewportSize({ width: NIGHT_WIRE_REFLOW_WIDTH_PX, height: 844 });
        const scopeOverflow = await page.evaluate(() => ({
          scrollWidth: document.documentElement.scrollWidth,
          clientWidth: document.documentElement.clientWidth,
        }));
        expect(scopeOverflow.scrollWidth).toBeLessThanOrEqual(scopeOverflow.clientWidth);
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
        // 1. Keyboard-only tab walkthrough from fresh top-of-document focus:
        //    Skip Link -> PRIVACY -> DESK tab -> + NEW -> ALL DISPATCHES -> ATLAS -> ATLAS SPEC -> MARA -> Escape -> '/'.
        await page.bringToFront();

        const skipLink = page.locator("a.nightwire-skip-link");
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(skipLink, "skip link");

        const privacyButton = page.getByTestId("masthead-privacy-button");
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(privacyButton, "masthead PRIVACY button");

        const deskTab = page.locator('.nightwire-desk [role="tab"]').first();
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(deskTab, "DESK rail tab");

        const newRoomButton = page.locator(".nightwire-rail-new-btn");
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(newRoomButton, "+ NEW room button");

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

        // Tab reaches ATLAS SPEC trigger next, then MARA roster button.
        const atlasSpecButton = page
          .locator(".nightwire-roster-row button.nightwire-agent-spec-btn")
          .first();
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(atlasSpecButton, "ATLAS SPEC button");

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

        // 2. Reduced-motion assertions (expand collapsed thread so live .nightwire-dispatch cards are audited too).
        const threadToggle = page.getByTestId("nightwire-thread-toggle");
        await threadToggle.click();
        await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);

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
            agentTransitionMs: agent
              ? parseDurationMs(getComputedStyle(agent).transitionDuration)
              : -1,
            sendTransitionMs: send
              ? parseDurationMs(getComputedStyle(send).transitionDuration)
              : -1,
          };
        });

        expect(motion.reducedMatches).toBe(true);
        expect(motion.dispatchAnimationName).toBe("none");
        expect(motion.dispatchFilter).toBe("none");
        expect(motion.dispatchOpacity).toBe("1");
        expect(motion.wireScrollBehavior).toBe("auto");
        expect(motion.agentTransitionMs).toBeLessThanOrEqual(0.01);
        expect(motion.sendTransitionMs).toBeLessThanOrEqual(0.01);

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
});
