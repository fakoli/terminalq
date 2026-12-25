import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import playwrightConfig, {
  MAX_PERCEPTUAL_DIFF_PIXEL_RATIO,
  REFLOW_WIDTH_CSS_PX,
  RESPONSIVE_VISUAL_WIDTHS,
} from "../playwright.config";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const SNAPSHOT_DIR = resolve(WEB_ROOT, "e2e/responsive-visual.spec.ts-snapshots");
const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function readPngDimensions(filePath: string): { width: number; height: number } {
  const bytes = readFileSync(filePath);
  expect(bytes.length, `${filePath} must contain a valid PNG header`).toBeGreaterThanOrEqual(24);
  expect(bytes.subarray(0, 8).equals(PNG_SIGNATURE), `${filePath} must have PNG magic bytes`).toBe(
    true,
  );
  return {
    width: bytes.readUInt32BE(16),
    height: bytes.readUInt32BE(20),
  };
}

describe("responsive visual and screenshot baseline policy (D005 / R015)", () => {
  it("pins Playwright perceptual diff threshold to <= 0.5% and disables silent baseline updates", () => {
    expect(MAX_PERCEPTUAL_DIFF_PIXEL_RATIO).toBe(0.005);
    expect(playwrightConfig.expect?.toHaveScreenshot?.maxDiffPixelRatio).toBe(0.005);
    expect(playwrightConfig.expect?.toHaveScreenshot?.animations).toBe("disabled");
    expect(playwrightConfig.updateSnapshots).toBe("none");
    expect(playwrightConfig.use?.trace).toBe("off");
  });

  it("covers 1440, 960, and 390 CSS pixel visual baselines plus 320px reflow", () => {
    expect([...RESPONSIVE_VISUAL_WIDTHS]).toEqual([1440, 960, 390]);
    expect(REFLOW_WIDTH_CSS_PX).toBe(320);

    for (const width of RESPONSIVE_VISUAL_WIDTHS) {
      const snapshotPath = resolve(SNAPSHOT_DIR, `night-wire-${width}-chromium.png`);
      expect(
        existsSync(snapshotPath),
        `Committed visual baseline missing for ${width}px: ${snapshotPath}`,
      ).toBe(true);
      const dims = readPngDimensions(snapshotPath);
      expect(dims.width, `Baseline ${snapshotPath} width must match ${width}px`).toBe(width);
      expect(dims.height, `Baseline ${snapshotPath} height must be positive`).toBeGreaterThan(0);
    }
  });

  it("keeps accessibility and responsive-visual specs wired to required WCAG 2.2 AA and reflow checks", () => {
    const a11ySpec = readFileSync(resolve(WEB_ROOT, "e2e/accessibility.spec.ts"), "utf8");
    expect(a11ySpec).toContain("@axe-core/playwright");
    expect(a11ySpec).toContain("wcag22aa");
    expect(a11ySpec).toContain('reducedMotion: "reduce"');
    expect(a11ySpec).toContain("contrastRatio");

    const visualSpec = readFileSync(resolve(WEB_ROOT, "e2e/responsive-visual.spec.ts"), "utf8");
    expect(visualSpec).toContain("MAX_PERCEPTUAL_DIFF_PIXEL_RATIO");
    expect(visualSpec).toContain("REFLOW_WIDTH_CSS_PX");
    expect(visualSpec).toContain("toHaveScreenshot");
  });
});
