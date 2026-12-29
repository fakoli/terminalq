import AxeBuilder from "@axe-core/playwright";
import type { Locator, Page } from "@playwright/test";

import { expect, openAuthenticatedQualificationPage, test } from "./fixtures";

const WCAG_22_AA_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

async function expectZeroAxeViolations(page: Page, contextLabel: string): Promise<void> {
  const results = await new AxeBuilder({ page }).withTags(WCAG_22_AA_TAGS).analyze();
  const formatted = results.violations.map((violation) => ({
    id: violation.id,
    impact: violation.impact,
    help: violation.help,
    nodes: violation.nodes.map((node) => ({
      target: node.target,
      failureSummary: node.failureSummary,
    })),
  }));
  expect(
    formatted,
    `Expected zero WCAG 2.2 AA axe violations (${contextLabel})`,
  ).toEqual([]);
}

async function expectVisibleFocusIndicator(locator: Locator, label: string): Promise<void> {
  await expect(locator, `${label} should be focused`).toBeFocused();
  const focusMetrics = await locator.evaluate((element) => {
    const style = getComputedStyle(element);
    const rect = element.getBoundingClientRect();
    return {
      isFocus: element.matches(":focus"),
      isFocusVisible: element.matches(":focus-visible"),
      activeTag: document.activeElement?.tagName ?? null,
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

  expect(
    focusMetrics.outlineStyle,
    `${label} must render a visible outline style (${JSON.stringify(focusMetrics)})`,
  ).not.toBe("none");
  expect(
    focusMetrics.outlineWidthPx,
    `${label} focus outline should be at least 2px wide`,
  ).toBeGreaterThanOrEqual(2);
  expect(focusMetrics.outlineColor, `${label} focus outline must not be transparent`).not.toBe(
    "rgba(0, 0, 0, 0)",
  );
  expect(focusMetrics.inViewport, `${label} must be visible inside the viewport when focused`).toBe(
    true,
  );
}

test.describe("TerminalQ browser accessibility qualification (WCAG 2.2 AA)", () => {
  test("passes axe-core WCAG 2.2 AA checks and landmark structure at desktop and mobile viewports", async ({
    browser,
    qualificationSession,
  }) => {
    const desktop = await openAuthenticatedQualificationPage(browser, qualificationSession, {
      viewport: { width: 1440, height: 900 },
    });
    try {
      const { page } = desktop;

      // Verify landmark structure and heading hierarchy.
      await expect(page.locator("header.nw-masthead")).toBeVisible();
      await expect(page.locator("main#night-wire-main")).toBeVisible();
      await expect(page.locator('aside[aria-label="The desk"]')).toBeVisible();
      await expect(page.locator('aside[aria-label="Mandate, portfolio, watchlist and ledger"]')).toBeVisible();
      await expect(page.locator("h1")).toHaveCount(1);

      await expectZeroAxeViolations(page, "desktop 1440x900 ready room");

      // Also verify filtered empty-dispatch state remains free of axe violations.
      const riskDeskButton = page
        .locator(".nw-desk-rail button.nw-agent-row")
        .filter({ hasText: "Risk Desk" });
      await riskDeskButton.click();
      await expect(riskDeskButton).toHaveAttribute("aria-pressed", "true");
      await expectZeroAxeViolations(page, "desktop 1440x900 filtered participant state");
    } finally {
      await desktop.context.close();
    }

    const mobile = await openAuthenticatedQualificationPage(browser, qualificationSession, {
      viewport: { width: 390, height: 844 },
    });
    try {
      await expectZeroAxeViolations(mobile.page, "mobile 390x844 ready room");
    } finally {
      await mobile.context.close();
    }
  });

  test("supports full keyboard operation, visible focus indicators, and preserves focus across updates", async ({
    browser,
    qualificationSession,
  }) => {
    const { context, page } = await openAuthenticatedQualificationPage(
      browser,
      qualificationSession,
      { viewport: { width: 1440, height: 900 } },
    );
    try {
      // 1. First Tab reaches the skip link and reveals it on screen with visible focus.
      await page.bringToFront();
      const skipLink = page.locator("a.nw-skip-link");
      await page.keyboard.press("Tab");
      await expectVisibleFocusIndicator(skipLink, "skip link");

      // 2. Next Tab reaches the visible masthead PRIVACY button; Enter opens the 4-tab drawer
      //    and Escape closes it while restoring focus directly to the masthead trigger.
      const privacyButton = page.getByTestId("masthead-privacy-button");
      await page.keyboard.press("Tab");
      await expectVisibleFocusIndicator(privacyButton, "masthead PRIVACY button");
      await page.keyboard.press("Enter");
      const privacyDrawer = page.getByTestId("privacy-drawer");
      await expect(privacyDrawer).toBeVisible();
      await expect(privacyDrawer.getByRole("tab", { name: /^SERVICES/i })).toBeVisible();
      await expect(privacyDrawer.getByRole("tab", { name: /^MEMORY/i })).toBeVisible();
      await expect(privacyDrawer.getByRole("tab", { name: /^ROOM PRIVACY/i })).toBeVisible();
      await expect(privacyDrawer.getByRole("tab", { name: /^EXPORTS & DELETION/i })).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(privacyDrawer).toHaveCount(0);
      await expectVisibleFocusIndicator(privacyButton, "masthead PRIVACY button after Escape");

      // 3. Subsequent Tabs move through the desk roster filter buttons with visible focus.
      const rosterButtons = page.locator(".nw-desk-rail button.nw-agent-row");
      const allButton = rosterButtons.nth(0);
      const firstParticipantButton = rosterButtons.nth(1);
      const secondParticipantButton = rosterButtons.nth(2);

      await page.keyboard.press("Tab");
      await expectVisibleFocusIndicator(allButton, "all dispatches filter button");

      await page.keyboard.press("Tab");
      await expectVisibleFocusIndicator(firstParticipantButton, "first participant filter button");

      // Activate participant filter with Enter and verify focus is preserved on the button.
      await page.keyboard.press("Enter");
      await expect(firstParticipantButton).toHaveAttribute("aria-pressed", "true");
      await expect(allButton).toHaveAttribute("aria-pressed", "false");
      await expectVisibleFocusIndicator(
        firstParticipantButton,
        "first participant button after Enter update",
      );
      await expect(page.locator('main#night-wire-main [aria-live="polite"]')).toContainText(
        "Showing contributions from",
      );

      // Move to the next participant button and activate with Space; focus must stay on it.
      await page.keyboard.press("Tab");
      await expectVisibleFocusIndicator(secondParticipantButton, "second participant filter button");
      await page.keyboard.press("Space");
      await expect(secondParticipantButton).toHaveAttribute("aria-pressed", "true");
      await expect(firstParticipantButton).toHaveAttribute("aria-pressed", "false");
      await expectVisibleFocusIndicator(
        secondParticipantButton,
        "second participant button after Space update",
      );

      // Pressing Escape clears the filter while preserving focus on the active button.
      await page.keyboard.press("Escape");
      await expect(allButton).toHaveAttribute("aria-pressed", "true");
      await expect(secondParticipantButton).toHaveAttribute("aria-pressed", "false");
      await expect(page.locator(".nw-wire-filter-label")).toHaveCount(0);
      await expectVisibleFocusIndicator(
        secondParticipantButton,
        "second participant button after Escape filter reset",
      );

      // 3. Pressing '/' jumps focus directly into the Ask the desk input with visible focus.
      const askInput = page.locator("#night-wire-ask-input");
      await page.keyboard.press("/");
      await expectVisibleFocusIndicator(askInput, "ask the desk input");

      // 4. Tabbing from the Ask input reaches the File submit button with visible focus.
      const fileButton = page.locator("button.nw-file-button");
      await page.keyboard.press("Tab");
      await expectVisibleFocusIndicator(fileButton, "file submit button");
    } finally {
      await context.close();
    }
  });

  test("honors prefers-reduced-motion: reduce by disabling animations and transitions", async ({
    browser,
    qualificationSession,
  }) => {
    const { context, page } = await openAuthenticatedQualificationPage(
      browser,
      qualificationSession,
      {
        viewport: { width: 1440, height: 900 },
        reducedMotion: "reduce",
      },
    );
    try {
      const motionReport = await page.evaluate(() => {
        const reducedMatches = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
        const selectors = [
          ".nw-dispatch-card",
          ".nw-dot-reading",
          ".nw-agent-row",
          ".nw-file-button",
        ];
        const elements = selectors.map((selector) => {
          const el = document.querySelector(selector);
          if (!el) {
            return { selector, found: false, animationName: "", transitionDuration: "" };
          }
          const style = getComputedStyle(el);
          return {
            selector,
            found: true,
            animationName: style.animationName,
            transitionDuration: style.transitionDuration,
          };
        });
        return { reducedMatches, elements };
      });

      expect(motionReport.reducedMatches).toBe(true);
      for (const entry of motionReport.elements) {
        expect(entry.found, `expected ${entry.selector} to exist`).toBe(true);
        expect(
          entry.animationName,
          `${entry.selector} should not animate under reduced motion`,
        ).toBe("none");
        expect(
          entry.transitionDuration,
          `${entry.selector} should not transition under reduced motion`,
        ).toBe("0s");
      }
    } finally {
      await context.close();
    }
  });

  test("meets WCAG 2.2 AA color contrast ratios across primary Night Wire surfaces", async ({
    browser,
    qualificationSession,
  }) => {
    const { context, page } = await openAuthenticatedQualificationPage(
      browser,
      qualificationSession,
      { viewport: { width: 1440, height: 900 } },
    );
    try {
      const contrastResults = await page.evaluate(() => {
        interface Rgba {
          r: number;
          g: number;
          b: number;
          a: number;
        }

        function parseColor(value: string): Rgba {
          const match = value.match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)/);
          if (!match) {
            throw new Error(`Unsupported computed color format: ${value}`);
          }
          return {
            r: Number(match[1]),
            g: Number(match[2]),
            b: Number(match[3]),
            a: match[4] === undefined ? 1 : Number(match[4]),
          };
        }

        function compositeOver(fg: Rgba, bg: Rgba): Rgba {
          const alpha = fg.a + bg.a * (1 - fg.a);
          if (alpha === 0) {
            return { r: 0, g: 0, b: 0, a: 0 };
          }
          return {
            r: (fg.r * fg.a + bg.r * bg.a * (1 - fg.a)) / alpha,
            g: (fg.g * fg.a + bg.g * bg.a * (1 - fg.a)) / alpha,
            b: (fg.b * fg.a + bg.b * bg.a * (1 - fg.a)) / alpha,
            a: alpha,
          };
        }

        function effectiveBackground(el: Element): Rgba {
          const layers: Rgba[] = [];
          let current: Element | null = el;
          while (current) {
            const bg = parseColor(getComputedStyle(current).backgroundColor);
            if (bg.a > 0) {
              layers.push(bg);
              if (bg.a >= 1) {
                break;
              }
            }
            current = current.parentElement;
          }
          let result: Rgba = { r: 255, g: 255, b: 255, a: 1 };
          for (let i = layers.length - 1; i >= 0; i -= 1) {
            result = compositeOver(layers[i]!, result);
          }
          return result;
        }

        function relativeLuminance(color: Rgba): number {
          const toLinear = (channel: number): number => {
            const srgb = channel / 255;
            return srgb <= 0.03928 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
          };
          return (
            0.2126 * toLinear(color.r) +
            0.7152 * toLinear(color.g) +
            0.0722 * toLinear(color.b)
          );
        }

        function contrastRatio(fg: Rgba, bg: Rgba): number {
          const l1 = relativeLuminance(fg);
          const l2 = relativeLuminance(bg);
          const lighter = Math.max(l1, l2);
          const darker = Math.min(l1, l2);
          return (lighter + 0.05) / (darker + 0.05);
        }

        const targets = [
          ".nw-wordmark",
          ".nw-mode-badge",
          ".nw-agent-callsign",
          ".nw-room-title",
          ".nw-lede-headline",
          ".nightwire-lede-body",
          ".nw-dissent-tag",
          ".nw-dissent-text",
          ".nw-dispatch-author",
          ".nw-dispatch-body",
          ".nw-evidence-title",
          ".nw-file-button",
          ".nw-side-title",
          ".nw-side-note",
          ".nw-ledger-note",
        ];

        return targets.map((selector) => {
          const el = document.querySelector(selector);
          if (!el) {
            return { selector, found: false, ratio: 0, threshold: 4.5 };
          }
          const style = getComputedStyle(el);
          const fontSizePx = Number.parseFloat(style.fontSize);
          const fontWeight = Number.parseInt(style.fontWeight, 10) || 400;
          const isLargeText = fontSizePx >= 24 || (fontSizePx >= 18.67 && fontWeight >= 700);
          const bg = effectiveBackground(el);
          const fgRaw = parseColor(style.color);
          const fg = fgRaw.a < 1 ? compositeOver(fgRaw, bg) : fgRaw;
          return {
            selector,
            found: true,
            ratio: Number(contrastRatio(fg, bg).toFixed(2)),
            threshold: isLargeText ? 3.0 : 4.5,
          };
        });
      });

      for (const item of contrastResults) {
        expect(item.found, `expected ${item.selector} to be rendered for contrast check`).toBe(
          true,
        );
        expect(
          item.ratio,
          `${item.selector} contrast ratio ${item.ratio}:1 must meet WCAG 2.2 AA (${item.threshold}:1)`,
        ).toBeGreaterThanOrEqual(item.threshold);
      }
    } finally {
      await context.close();
    }
  });
});
