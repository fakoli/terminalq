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
    const focusSurface = element.matches(".nightwire-ask-input") ? element.closest(".nightwire-ask")! : element;
    const style = getComputedStyle(focusSurface);
    const rect = focusSurface.getBoundingClientRect();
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

async function expectPhoneBrief(page: Page): Promise<void> {
  const toggle = page.getByRole("button", { name: "Read full analysis" });
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await expect(page.locator(".nightwire-lede-body")).toBeHidden();
  const composer = await page.locator(".nightwire-ask-zone").boundingBox();
  expect(composer!.height).toBeLessThanOrEqual(MOBILE_COMPOSER_MAX_HEIGHT_PX);
  expect(composer!.y + composer!.height).toBeLessThanOrEqual(page.viewportSize()!.height + 1);
  for (const selector of [".nightwire-verdict", ".nightwire-analysis-toggle", ".nightwire-dissent-line",
    ".nightwire-lede .nightwire-src-chip", ".nightwire-thread-bar"]) {
    const items = page.locator(selector);
    await expect(items.first()).toBeVisible();
    for (const item of await items.all()) {
      const box = await item.boundingBox();
      expect(box!.y, selector).toBeGreaterThanOrEqual(0);
      expect(box!.y + box!.height, selector).toBeLessThanOrEqual(composer!.y);
      if (await item.evaluate(el => el.tagName === "BUTTON")) {
        expect(box!.height, selector).toBeGreaterThanOrEqual(MOBILE_TOUCH_TARGET_MIN_PX);
      }
    }
  }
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

        const unexpectedRadii: string[] = [];
        const boxShadows: string[] = [];
        const gradients: string[] = [];
        const backdropFilters: string[] = [];

        const root = document.querySelector(".nightwire-app");
        const allNodes = root ? [root, ...root.querySelectorAll("*")] : [];
        for (const el of allNodes) {
          const style = getComputedStyle(el);
          const radii = [style.borderTopLeftRadius, style.borderTopRightRadius, style.borderBottomRightRadius, style.borderBottomLeftRadius];
          if (radii.some(radius => !["0px", "4px", "6px", "8px", "12px", "50%"].includes(radius))) {
            unexpectedRadii.push(`${el.tagName}.${el.className}: ${style.borderRadius}`);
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
          bookFont: bookTable ? getComputedStyle(bookTable).fontFamily : "",
          questionBox: toBox(questionRect),
          ledeBox: toBox(ledeRect),
          threadToggleBox: toBox(threadToggleRect),
          askZoneBox: toBox(askZoneRect),
          mandateSummaryBox: toBox(mandateStatusRect),
          mandateSummaryWhiteSpace: mandateStatus ? getComputedStyle(mandateStatus).whiteSpace : "",
          ledgerRowBoxes: ledgerRows.map((row) => toBox(row.getBoundingClientRect())),
          ledgerToggleBox: toBox(ledgerToggleRect),
          disclaimerBox: toBox(disclaimerRect),
          unexpectedRadii,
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

      // Masthead flush at y === 0, 68px tall, white with dark ink.
      expect(audit.mastheadBox?.y, "Masthead must sit flush at y = 0").toBe(0);
      expect(audit.mastheadBox?.h, "Desktop masthead must be 68px tall").toBe(68);
      expect(audit.appBg).toBe("rgb(255, 255, 255)");
      expect(audit.mastheadBg).toBe("rgb(255, 255, 255)");
      expect(audit.mastheadColor).toBe("rgb(25, 41, 65)");
      expect(audit.ledeBg).toBe("rgba(0, 0, 0, 0)");
      expect(audit.askSendBg).toBe("rgb(40, 81, 170)");

      // The desktop privacy action stays inside the header.
      expect(audit.privacyBox).not.toBeNull();
      expect(audit.privacyBox!.x).toBeGreaterThanOrEqual(0);
      expect(audit.privacyBox!.y).toBeGreaterThanOrEqual(0);
      expect(audit.privacyBox!.right).toBeLessThanOrEqual(1440);
      expect(audit.privacyBox!.bottom).toBeLessThanOrEqual(68);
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
      expect(audit.mandateSummaryWhiteSpace).toBe("normal");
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

      // Self-hosted type, approved radii and flat surfaces.
      expect(audit.loadedFamilies).toEqual(
        expect.arrayContaining(["Lato"]),
      );
      expect(audit.wordmarkFont).toContain("Lato");
      expect(audit.bookFont).toContain("Lato");
      expect(audit.unexpectedRadii, "Only approved corner radii and round portraits or dots").toEqual([]);
      expect(audit.boxShadows, "Zero box-shadows allowed in Night Wire").toEqual([]);
      expect(audit.gradients, "Zero CSS gradients allowed in Night Wire").toEqual([]);
      expect(audit.backdropFilters, "Zero backdrop-filter/glass allowed in Night Wire").toEqual([]);

      // Clicking the thread bar expands inline specialist dispatches cleanly and confirms Lato body font.
      await threadToggle.click();
      await expect(threadToggle).toHaveAttribute("aria-expanded", "true");
      await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
      const dispatchFont = await page
        .locator(".nightwire-dispatch-text")
        .first()
        .evaluate((el) => getComputedStyle(el).fontFamily);
      expect(dispatchFont).toContain("Lato");

      // Masthead PRIVACY button opens room-scoped 4-tab drawer and restores focus on Escape.
      const privacyButton = page.getByTestId("masthead-privacy-button");
      await privacyButton.click();
      const drawer = page.getByTestId("privacy-drawer");
      await expect(drawer).toBeVisible();
      await expect(drawer).toHaveAttribute("data-scoped-room-id", NIGHT_WIRE_ROOM_ID);
      await expect(page.getByTestId("privacy-scope-banner")).toContainText(NIGHT_WIRE_ROOM_ID);
      for (const tabName of [/^SERVICES/i, /^MEMORY/i, /^ROOM PRIVACY/i, /^EXPORTS & DELETION/i]) {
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
        await expect(page.locator(".nightwire-session-meta")).toContainText(nightWireSession.sessionId);
        await expect(page.locator(".nightwire-session-meta")).toHaveText(
          /^ses_[0-9a-f]+ · opened \d{2}:\d{2} UTC$/,
        );

        if (baseline.state === "thread-expanded") {
          const toggle = page.getByTestId("nightwire-thread-toggle");
          await expect(toggle).toHaveAttribute("aria-expanded", "false");
          await toggle.click();
          await expect(toggle).toHaveAttribute("aria-expanded", "true");
          await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
          // Capture exactly where opening the thread takes a reader.
          await expect(page.locator(".nightwire-dispatch").first()).toBeInViewport();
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
          const privacyRect = document
            .querySelector('[data-testid="masthead-privacy-button"]')
            ?.getBoundingClientRect();
          const desk = document.querySelector("aside.nightwire-desk")?.getBoundingClientRect();
          const wire = document.querySelector("main#night-wire-main")?.getBoundingClientRect();
          const side = document.querySelector("aside.nightwire-side")?.getBoundingClientRect();
          const askInput = document.querySelector("#nightwire-ask-input")?.getBoundingClientRect();
          const askSend = document.querySelector(".nightwire-ask-send")?.getBoundingClientRect();
          const firstChip = document.querySelector(".nightwire-chip")?.getBoundingClientRect();
          const ledeHead = document.querySelector(".nightwire-lede-head");
          return {
            scrollWidth: doc.scrollWidth,
            clientWidth: doc.clientWidth,
            mastheadY: mastheadRect ? Math.round(mastheadRect.y) : -1,
            mastheadHeight: mastheadRect ? Math.round(mastheadRect.height) : 0,
            privacyHeight: privacyRect ? Math.round(privacyRect.height) : 0,
            privacyRight: privacyRect ? Math.round(privacyRect.right) : -1,
            ledeFontSize: ledeHead ? getComputedStyle(ledeHead).fontSize : "",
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

        if (baseline.layout !== "mobile") {
          expect(geometry.desk!.x).toBeLessThan(geometry.wire!.x);
          expect(geometry.wire!.x).toBeLessThan(geometry.side!.x);
          expect(geometry.desk!.w).toBe(baseline.layout === "desktop" ? 245 : 207);
          expect(geometry.side!.w).toBe(baseline.layout === "desktop" ? 347 : 268);
          expect(geometry.mastheadHeight).toBe(68);
          expect(geometry.ledeFontSize).toBe("25px");
          expect(geometry.privacyHeight).toBeGreaterThanOrEqual(MOBILE_TOUCH_TARGET_MIN_PX);
          await expect(page.locator(".nightwire-lede-body")).toBeVisible();
          await expect(page.locator(".nightwire-analysis-toggle")).toBeHidden();
          if (baseline.state === "default") {
            await expect(page.locator(".nightwire-synth-note")).toBeInViewport({ ratio: 1 });
            await expect(page.getByTestId("nightwire-thread-toggle")).toBeInViewport({ ratio: 1 });
          }
        } else {
          expect(geometry.desk!.w).toBe(0);
          expect(geometry.side!.w).toBe(0);
          expect(geometry.wire!.w).toBe(baseline.width);
          expect(geometry.mastheadHeight).toBe(102);
          expect(geometry.ledeFontSize).toBe("23px");
          expect(geometry.privacyHeight).toBe(0);
          await expectPhoneBrief(page);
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
      expect(compactMetrics.deskW).toBe(207);
      expect(compactMetrics.sideW).toBe(268);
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
      const assertZeroPageOverflow = async (state: string, ...selectors: string[]) => {
        const width = await page.evaluate(() => document.documentElement.scrollWidth);
        expect(width, state).toBeLessThanOrEqual(NIGHT_WIRE_REFLOW_WIDTH_PX);
        for (const selector of ["header.nightwire-masthead", ...selectors]) {
          const item = page.locator(selector).first();
          await expect(item, state).toBeVisible();
          const box = await item.boundingBox();
          expect(box!.x, selector).toBeGreaterThanOrEqual(0);
          expect(box!.x + box!.width, selector).toBeLessThanOrEqual(NIGHT_WIRE_REFLOW_WIDTH_PX + 1);
          expect(await item.evaluate(el => el.scrollWidth - el.clientWidth), selector).toBeLessThanOrEqual(1);
        }
      };

      const wire = ["main#night-wire-main", ".nightwire-wire-scroll", "#nightwire-ask-input", "button.nightwire-ask-send"];
      await assertZeroPageOverflow("ready state", ...wire);
      await expectPhoneBrief(page);
      const analysis = page.locator(".nightwire-analysis-toggle");
      await analysis.focus();
      await page.keyboard.press("Enter");
      await expect(analysis).toHaveAttribute("aria-expanded", "true");
      await expect(page.locator(".nightwire-lede-body")).toBeVisible();
      await assertZeroPageOverflow("full analysis", ...wire, ".nightwire-lede-body");
      await page.keyboard.press("Space");
      await expect(analysis).toHaveAttribute("aria-expanded", "false");

      await page.getByTestId("nightwire-thread-toggle").click();
      await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);
      await expect(page.locator(".nightwire-dispatch").first()).toBeInViewport();
      await page.locator(".nightwire-lede .nightwire-src-chip").first().click();
      await page.locator(".nightwire-query-toggle").first().click();
      await expect(page.locator("pre.nightwire-query-block").first()).toBeVisible();
      await assertZeroPageOverflow("expanded thread, citation and query", ...wire, ".nightwire-src-details");

      await page.getByRole("button", { name: "Open desk and rooms" }).click();
      await assertZeroPageOverflow("desk and rooms", "aside.nightwire-desk");
      await page.getByRole("button", { name: "Inspector" }).click();
      await page.locator(".nightwire-ledger-toggle").click();
      await assertZeroPageOverflow("full ledger", "aside.nightwire-side", ".nightwire-book-table", ".nightwire-ledger-list");

      // Open room-scoped Privacy Drawer at 320px and verify drawer + page stay <= 320px with zero overflow.
      const privacyButton = page.getByTestId("masthead-privacy-button");
      expect((await privacyButton.boundingBox())!.height).toBeGreaterThanOrEqual(MOBILE_TOUCH_TARGET_MIN_PX);
      await privacyButton.click();
      const drawer = page.getByTestId("privacy-drawer");
      await expect(drawer).toBeVisible();
      await assertZeroPageOverflow("privacy drawer open", ".tq-privacy");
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
      for (const [tab, action, formName] of [
        ["services", "Connect service", "Connect read-only service"],
        ["memory", "Save memory", "Save explicit memory"],
      ] as const) {
        await drawer.locator(`[data-privacy-tab="${tab}"]`).click();
        const trigger = drawer.getByRole("button", { name: action, exact: true });
        await trigger.press("Enter");
        const form = drawer.getByRole("form", { name: formName });
        await expect(form).toBeVisible();
        await expectZeroAxeViolations(page, `320px ${action}`);
        await assertZeroPageOverflow(action, ".tq-privacy");
        await page.keyboard.press("Escape");
        await expect(form).toBeHidden();
        await expectVisibleFocusIndicator(trigger, action);
      }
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
      await expect(page.locator('aside[aria-label="Mandate, portfolio and sources"]')).toBeVisible();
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
        await page.locator(".nightwire-scope summary").press("Enter");
        await expect(page.locator(".nightwire-scope details")).toHaveAttribute("open", "");
        await expectZeroAxeViolations(page, "320px expanded scope explanation");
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

  test("the first synthetic question is an editable draft until sent at 320px", async ({ browser }) => {
    const session = await launchNightWireSyntheticSession(browser, { label: "first-question", seedScenario: false });
    try {
      const { context, page, externalRequests, pageErrors } = await openNightWirePage(
        browser, session, { viewport: { width: NIGHT_WIRE_REFLOW_WIDTH_PX, height: 844 } }, "idle",
      );
      try {
        await expectZeroAxeViolations(page, "320px empty desk");
        await page.getByRole("button", { name: /Try a draft/ }).press("Enter");
        const input = page.locator("#nightwire-ask-input");
        await expect(input).toHaveValue("How exposed am I to AAPL earnings?");
        await expect(input).toBeFocused();
        await expect(page.locator('[data-nightwire-state="idle"]')).toBeVisible();
        const announcements = page.locator('[data-nightwire-live-region="workspace"]');
        await expect(announcements).toBeAttached();
        await page.keyboard.press("Tab");
        const send = page.getByRole("button", { name: "Send", exact: true });
        await expect(send).toBeFocused();
        await page.keyboard.press("Enter");
        await expect(page.locator(".nightwire-verdict")).toContainText("HOLD & TRIM");
        await expect(announcements).toContainText("Briefing v1 published: HOLD & TRIM.");
        await expect(send).toBeFocused();
        await expect(page.locator(".nightwire-lede[aria-live]")).toHaveCount(0);
        await expectPhoneBrief(page);
        expect(externalRequests).toEqual([]);
        expect(pageErrors).toEqual([]);
      } finally {
        await context.close();
      }
    } finally {
      await session.stop();
    }
  });

  test("room chat, inspector and bot settings remain keyboard accessible on desktop and at 320px", async ({ browser }) => {
    const session = await launchNightWireSyntheticSession(browser, { label: "room-controls" });
    try {
      const { context, page, externalRequests, pageErrors } = await openNightWirePage(browser, session);
      try {
        await page.locator(".nightwire-rail-new-btn").press("Enter");
        const createRoom = page.getByRole("dialog", { name: /Create room/i });
        await createRoom.getByRole("radio", { name: /Temporary room/ }).check();
        await expect(createRoom.getByTestId("create-room-submit")).toBeDisabled();
        await createRoom.getByRole("button", { name: "Close dialog" }).press("Shift+Tab");
        await expect(createRoom.getByRole("button", { name: "Cancel" })).toBeFocused();
        await createRoom.getByRole("radio", { name: "Persistent room" }).check();
        await createRoom.getByLabel(/Room title/i).fill("Earnings research");
        await createRoom.getByRole("button", { name: /Create room/i }).press("Enter");
        await page.getByTestId("open-add-bot-button").first().press("Enter");
        await page.getByTestId("open-character-creator-tab").press("Enter");
        await page.getByTestId("archetype-risk_sentinel").press("Enter");
        await page.getByTestId("sheet-bot-name").fill("Sentinel");
        await page.getByTestId("sheet-save-button").press("Enter");
        const settings = page.getByTestId("bot-character-sheet-modal");
        await expect(settings).toBeHidden();
        const composer = page.locator(".tq-rooms-composer-dock textarea");
        const question = "Which assumptions should we revisit?";
        await composer.fill(question);
        await expect(page.getByRole("button", { name: "Send", exact: true })).toBeEnabled();
        await composer.press("Control+Enter");
        await expect(page.getByRole("article").filter({ hasText: question })).toBeVisible();
        await expect(page.getByRole("heading", { name: "Room overview" })).toBeVisible();
        const botGroup = page.locator('[data-principal-kind="human"][aria-expanded]');
        await expect(botGroup).toHaveAttribute("aria-expanded", "false");
        await botGroup.press("Enter");
        await expect(botGroup).toHaveAttribute("aria-expanded", "true");
        await page.getByRole("button", { name: "Inspect Sentinel bot details" }).press("Enter");
        await expect(page.getByRole("tab", { name: "Bot details" })).toHaveAttribute("aria-selected", "true");
        await expectZeroAxeViolations(page, "desktop chat with bot inspector");
        const configure = page.getByRole("button", { name: "Configure Sentinel settings" });
        await configure.press("Enter");
        await expect(settings).toBeVisible();
        const close = settings.getByRole("button", { name: "Close bot settings" });
        const save = settings.getByTestId("sheet-save-button");
        await expect(save).toBeEnabled();
        await expect(close).toBeFocused();
        await page.keyboard.press("Shift+Tab");
        await expect(save).toBeFocused();
        await page.keyboard.press("Tab");
        await expect(close).toBeFocused();
        await expectZeroAxeViolations(page, "desktop bot profile");
        await page.keyboard.press("Escape");
        await expectVisibleFocusIndicator(configure, "configure bot");

        await page.setViewportSize({ width: NIGHT_WIRE_REFLOW_WIDTH_PX, height: 844 });
        const menu = page.getByTestId("mobile-menu-button");
        await menu.press("Enter");
        await expect(page.getByRole("button", { name: /^Rooms \d/ })).toBeFocused();
        await page.keyboard.press("Enter");
        await expect(botGroup).toHaveAttribute("aria-expanded", "false");
        await botGroup.press("Enter");
        await expect(botGroup).toHaveAttribute("aria-expanded", "true");
        await configure.press("Enter");
        await expect(settings).toBeVisible();
        await page.getByTestId("sheet-tab-identity").focus();
        for (const name of ["internet", "loadout", "plugins"]) {
          await page.keyboard.press("ArrowRight");
          await expectVisibleFocusIndicator(page.getByTestId(`sheet-tab-${name}`), name);
        }
        const controls = settings.getByRole("checkbox");
        await expect(controls).toHaveCount(5);
        for (const control of await controls.all()) await expect(control).toHaveAccessibleName(/\S/);
        await expectZeroAxeViolations(page, "320px plugin and MCP controls");
        expect(await settings.evaluate(element => element.scrollWidth - element.clientWidth)).toBeLessThanOrEqual(1);
        await page.keyboard.press("Escape");
        await expect(configure).toBeHidden();
        await expectVisibleFocusIndicator(menu, "mobile room menu");
        await expect(page.locator('[data-stream-status="open"]')).toBeAttached();
        await expectZeroAxeViolations(page, "320px chat");
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(NIGHT_WIRE_REFLOW_WIDTH_PX);
        expect(externalRequests).toEqual([]);
        expect(pageErrors).toEqual([]);
      } finally {
        await context.close();
      }
    } finally {
      await session.stop();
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
        //    Skip link -> pinned brief -> Privacy -> DESK tab -> + NEW -> ALL DISPATCHES -> ATLAS -> ATLAS SPEC -> MARA -> Escape -> '/'.
        await page.bringToFront();

        const skipLink = page.locator("a.nightwire-skip-link");
        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(skipLink, "skip link");

        await page.keyboard.press("Tab");
        await expectVisibleFocusIndicator(page.getByTestId("nightwire-pin-pill"), "pinned brief");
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
        const announcements = page.locator('[data-nightwire-live-region="workspace"]');
        await expect(announcements).toHaveText("Filtered dispatches to ATLAS.");
        await expect(page.locator(".nightwire-dispatch-stack[aria-live]")).toHaveCount(0);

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
        await expect(announcements).toHaveText("Filtered dispatches to MARA.");
        await expectVisibleFocusIndicator(maraButton, "MARA button after Space filter update");

        // Escape resets filter while preserving focus on MARA button.
        await page.keyboard.press("Escape");
        await expect(allButton).toHaveAttribute("aria-pressed", "true");
        await expect(announcements).toHaveText("Showing all dispatches.");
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
