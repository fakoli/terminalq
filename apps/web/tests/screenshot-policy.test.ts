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

export interface BaselineChangeApproval {
  readonly reviewer: string;
  readonly reason: string;
}

export interface PerceptualDiffDecision {
  readonly passed: boolean;
  readonly requiresApproval: boolean;
  readonly reason: string;
}

export function evaluatePerceptualDiffPolicy(
  diffPixelRatio: number,
  approval?: BaselineChangeApproval,
): PerceptualDiffDecision {
  if (!Number.isFinite(diffPixelRatio) || diffPixelRatio < 0) {
    return {
      passed: false,
      requiresApproval: true,
      reason: "Perceptual diff ratio must be a non-negative finite number.",
    };
  }
  if (diffPixelRatio <= MAX_PERCEPTUAL_DIFF_PIXEL_RATIO) {
    return {
      passed: true,
      requiresApproval: false,
      reason: `Perceptual diff ${(diffPixelRatio * 100).toFixed(3)}% is within the 0.5% threshold.`,
    };
  }
  const hasExplicitApproval = Boolean(
    approval && approval.reviewer.trim().length > 0 && approval.reason.trim().length > 0,
  );
  if (hasExplicitApproval) {
    return {
      passed: true,
      requiresApproval: true,
      reason: `Perceptual diff ${(diffPixelRatio * 100).toFixed(3)}% approved for baseline update by ${approval!.reviewer.trim()}.`,
    };
  }
  return {
    passed: false,
    requiresApproval: true,
    reason: `Perceptual diff ${(diffPixelRatio * 100).toFixed(3)}% exceeds the 0.5% threshold without explicit reviewer approval.`,
  };
}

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

  it("enforces fail-closed 0.5% perceptual diff ceiling unless a reviewer explicitly approves baseline changes", () => {
    expect(evaluatePerceptualDiffPolicy(0).passed).toBe(true);
    expect(evaluatePerceptualDiffPolicy(0.0049).passed).toBe(true);
    expect(evaluatePerceptualDiffPolicy(0.005).passed).toBe(true);

    const overThreshold = evaluatePerceptualDiffPolicy(0.0051);
    expect(overThreshold.passed).toBe(false);
    expect(overThreshold.requiresApproval).toBe(true);

    const blankReviewer = evaluatePerceptualDiffPolicy(0.01, {
      reviewer: "   ",
      reason: "Updated typography",
    });
    expect(blankReviewer.passed).toBe(false);

    const blankReason = evaluatePerceptualDiffPolicy(0.01, {
      reviewer: "design-reviewer",
      reason: "   ",
    });
    expect(blankReason.passed).toBe(false);

    const approved = evaluatePerceptualDiffPolicy(0.012, {
      reviewer: "design-reviewer",
      reason: "Approved Night Wire masthead spacing refinement",
    });
    expect(approved.passed).toBe(true);
    expect(approved.requiresApproval).toBe(true);

    expect(evaluatePerceptualDiffPolicy(-0.001).passed).toBe(false);
    expect(evaluatePerceptualDiffPolicy(Number.NaN).passed).toBe(false);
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
