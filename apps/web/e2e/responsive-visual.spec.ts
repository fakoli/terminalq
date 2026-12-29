import {
  MAX_PERCEPTUAL_DIFF_PIXEL_RATIO,
  REFLOW_WIDTH_CSS_PX,
  RESPONSIVE_VISUAL_WIDTHS,
} from "../playwright.config";
import { expect, openAuthenticatedQualificationPage, test } from "./fixtures";

const RESPONSIVE_VIEWPORTS: ReadonlyArray<{
  readonly width: (typeof RESPONSIVE_VISUAL_WIDTHS)[number];
  readonly height: number;
  readonly layout: "three-column" | "stacked";
}> = [
  { width: 1440, height: 900, layout: "three-column" },
  { width: 960, height: 800, layout: "three-column" },
  { width: 390, height: 844, layout: "stacked" },
];

test.describe("TerminalQ responsive visual and reflow qualification", () => {
  for (const viewport of RESPONSIVE_VIEWPORTS) {
    test(`matches visual baseline within 0.5% perceptual diff at ${viewport.width}px CSS width`, async ({
      browser,
      qualificationSession,
    }) => {
      const { context, page } = await openAuthenticatedQualificationPage(
        browser,
        qualificationSession,
        {
          viewport: { width: viewport.width, height: viewport.height },
          reducedMotion: "reduce",
        },
      );
      try {
        // Optional unmasked full-window captures for review/timeline evidence.
        if (viewport.width === 1440 && process.env.TERMINALQ_E2E_DESKTOP_SCREENSHOT_PATH) {
          await page.screenshot({ path: process.env.TERMINALQ_E2E_DESKTOP_SCREENSHOT_PATH });
        }
        if (viewport.width === 390 && process.env.TERMINALQ_E2E_MOBILE_SCREENSHOT_PATH) {
          await page.screenshot({ path: process.env.TERMINALQ_E2E_MOBILE_SCREENSHOT_PATH });
        }

        const geometry = await page.evaluate(() => {
          const doc = document.documentElement;
          const desk = document.querySelector("aside.nw-desk-rail")?.getBoundingClientRect();
          const wire = document.querySelector("main#night-wire-main")?.getBoundingClientRect();
          const side = document.querySelector("aside.nw-side-rail")?.getBoundingClientRect();
          const mastheadMark = document.querySelector(".nw-masthead .tq-mark");
          return {
            scrollWidth: doc.scrollWidth,
            clientWidth: doc.clientWidth,
            desk: desk ? { x: desk.x, y: desk.y, width: desk.width } : null,
            wire: wire ? { x: wire.x, y: wire.y, width: wire.width } : null,
            side: side ? { x: side.x, y: side.y, width: side.width } : null,
            mastheadMarkDisplay: mastheadMark ? getComputedStyle(mastheadMark).display : "",
          };
        });

        expect(
          geometry.scrollWidth,
          `zero horizontal overflow required at ${viewport.width}px`,
        ).toBeLessThanOrEqual(geometry.clientWidth);
        expect(geometry.desk).not.toBeNull();
        expect(geometry.wire).not.toBeNull();
        expect(geometry.side).not.toBeNull();

        if (viewport.layout === "three-column") {
          expect(geometry.desk!.x).toBeLessThan(geometry.wire!.x);
          expect(geometry.wire!.x).toBeLessThan(geometry.side!.x);
        } else {
          // Conversation-first mobile reflow: wire -> desk -> side.
          expect(geometry.wire!.y).toBeLessThan(geometry.desk!.y);
          expect(geometry.desk!.y).toBeLessThan(geometry.side!.y);
          expect(geometry.mastheadMarkDisplay).toBe("none");
        }

        await expect(page).toHaveScreenshot(`night-wire-${viewport.width}.png`, {
          maxDiffPixelRatio: MAX_PERCEPTUAL_DIFF_PIXEL_RATIO,
          animations: "disabled",
          caret: "hide",
        });
      } finally {
        await context.close();
      }
    });
  }

  test(`reflows cleanly at ${REFLOW_WIDTH_CSS_PX}px CSS width with zero horizontal scrolling (WCAG 1.4.10)`, async ({
    browser,
    qualificationSession,
  }) => {
    const { context, page } = await openAuthenticatedQualificationPage(
      browser,
      qualificationSession,
      {
        viewport: { width: REFLOW_WIDTH_CSS_PX, height: 640 },
        reducedMotion: "reduce",
      },
    );
    try {
      const reflow = await page.evaluate(() => {
        const doc = document.documentElement;
        const selectors = [
          "header.nw-masthead",
          "main#night-wire-main",
          "aside.nw-desk-rail",
          "aside.nw-side-rail",
          "#night-wire-ask-input",
          "button.nw-file-button",
        ];
        const boxes = selectors.map((selector) => {
          const el = document.querySelector(selector);
          const rect = el?.getBoundingClientRect();
          return {
            selector,
            found: Boolean(el),
            right: rect ? Math.round(rect.right) : -1,
            width: rect ? Math.round(rect.width) : 0,
          };
        });
        return {
          scrollWidth: doc.scrollWidth,
          clientWidth: doc.clientWidth,
          boxes,
        };
      });

      expect(reflow.scrollWidth).toBeLessThanOrEqual(reflow.clientWidth);
      for (const box of reflow.boxes) {
        expect(box.found, `expected ${box.selector} at 320px reflow`).toBe(true);
        expect(box.width, `${box.selector} should have non-zero width at 320px`).toBeGreaterThan(0);
        expect(
          box.right,
          `${box.selector} must stay within the 320px viewport without horizontal clipping`,
        ).toBeLessThanOrEqual(REFLOW_WIDTH_CSS_PX + 1);
      }

      await expect(page.getByRole("heading", { name: "Saved briefing" })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Dispatches filed" })).toBeVisible();
      const fullText = page.locator(".nightwire-lede-body");
      await expect(fullText).toBeHidden();
      await page.getByRole("button", { name: "Read full analysis" }).click();
      await expect(fullText).toBeVisible();
      await expect(page.locator("#night-wire-ask-input")).toBeVisible();
      await expect(page.locator("button.nw-file-button")).toHaveAttribute("aria-disabled", "true");
      await expect(page.locator(".nw-ask-hint")).toContainText("Draft only");
      await expect(page.locator("button.nw-file-button")).toBeVisible();
    } finally {
      await context.close();
    }
  });
});
