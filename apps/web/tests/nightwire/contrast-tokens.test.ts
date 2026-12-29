import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import nightWireConfig, {
  NIGHT_WIRE_BASELINE_STATES,
  NIGHT_WIRE_EPHEMERAL_MASK_SELECTORS,
  NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO,
  NIGHT_WIRE_PARITY_VIEWPORTS,
  NIGHT_WIRE_REFLOW_WIDTH_PX,
} from "../../e2e/night-wire.playwright.config";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const DESIGN_MD_PATH = resolve(REPO_ROOT, "DESIGN.md");
const NIGHTWIRE_CSS_DIR = resolve(WEB_ROOT, "src/nightwire");
const TOKENS_CSS_PATH = resolve(NIGHTWIRE_CSS_DIR, "tokens.css");
const BASELINES_DIR = resolve(WEB_ROOT, "e2e/night-wire-baselines");
const BASELINES_MANIFEST_PATH = resolve(BASELINES_DIR, "manifest.json");
const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

interface RgbaColor {
  readonly r: number;
  readonly g: number;
  readonly b: number;
  readonly a: number;
}

interface BaselineEntry {
  readonly id: string;
  readonly file: string;
  readonly viewport: { readonly width: number; readonly height: number };
  readonly layout: "desktop" | "medium" | "mobile";
  readonly state?: string;
  readonly bytes: number;
  readonly sha256: string;
  readonly scenario: string;
  readonly risk_band: string;
}

interface BaselineManifest {
  readonly schema_version: string;
  readonly profile: string;
  readonly max_diff_pixel_ratio: number;
  readonly update_snapshots: string;
  readonly reflow_width_css_px: number;
  readonly masked_ephemeral_selectors: readonly string[];
  readonly baselines: readonly BaselineEntry[];
}

function parseDesignMdColors(markdown: string): ReadonlyMap<string, string> {
  const fmMatch = /^---\n([\s\S]*?)\n---/m.exec(markdown);
  if (!fmMatch) {
    throw new Error("DESIGN.md is missing YAML frontmatter");
  }
  const frontmatter = fmMatch[1]!;
  const colorsBlockMatch = /^colors:\n((?:  [^\n]+\n?)+)/m.exec(frontmatter);
  if (!colorsBlockMatch) {
    throw new Error("DESIGN.md frontmatter is missing colors section");
  }

  const map = new Map<string, string>();
  for (const line of colorsBlockMatch[1]!.split("\n")) {
    const entryMatch = /^\s{2}([a-z0-9-]+):\s*"([^"]+)"\s*$/.exec(line);
    if (entryMatch) {
      map.set(entryMatch[1]!, entryMatch[2]!);
    }
  }
  return map;
}

function parseCssCustomProperties(css: string): ReadonlyMap<string, string> {
  const map = new Map<string, string>();
  const propPattern = /(--nw-[a-z0-9-]+)\s*:\s*([^;]+);/g;
  for (const match of css.matchAll(propPattern)) {
    map.set(match[1]!, match[2]!.trim());
  }
  return map;
}

function normalizeColorString(value: string): string {
  return value.trim().toLowerCase().replace(/\s+/g, " ");
}

function parseColor(value: string): RgbaColor {
  const trimmed = value.trim();
  const hexMatch = /^#([0-9a-fA-F]{6})$/.exec(trimmed);
  if (hexMatch) {
    const hex = hexMatch[1]!;
    return {
      r: Number.parseInt(hex.slice(0, 2), 16),
      g: Number.parseInt(hex.slice(2, 4), 16),
      b: Number.parseInt(hex.slice(4, 6), 16),
      a: 1,
    };
  }
  const rgbaMatch =
    /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)$/.exec(trimmed);
  if (rgbaMatch) {
    return {
      r: Number(rgbaMatch[1]),
      g: Number(rgbaMatch[2]),
      b: Number(rgbaMatch[3]),
      a: rgbaMatch[4] === undefined ? 1 : Number(rgbaMatch[4]),
    };
  }
  throw new Error(`Unsupported color literal: ${value}`);
}

function compositeOver(fg: RgbaColor, bg: RgbaColor): RgbaColor {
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

function relativeLuminance(color: RgbaColor): number {
  const linearize = (channel: number): number => {
    const srgb = channel / 255;
    return srgb <= 0.03928 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
  };
  return (
    0.2126 * linearize(color.r) +
    0.7152 * linearize(color.g) +
    0.0722 * linearize(color.b)
  );
}

function contrastRatio(fg: RgbaColor, bg: RgbaColor): number {
  const effectiveFg = fg.a < 1 ? compositeOver(fg, bg) : fg;
  const l1 = relativeLuminance(effectiveFg);
  const l2 = relativeLuminance(bg);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

function readPngDimensions(filePath: string): { width: number; height: number; bytes: number; sha256: string } {
  const buf = readFileSync(filePath);
  expect(buf.byteLength, `${filePath} must be a valid PNG`).toBeGreaterThanOrEqual(24);
  expect(buf.subarray(0, 8).equals(PNG_MAGIC), `${filePath} must start with PNG magic bytes`).toBe(
    true,
  );
  return {
    width: buf.readUInt32BE(16),
    height: buf.readUInt32BE(20),
    bytes: buf.byteLength,
    sha256: createHash("sha256").update(buf).digest("hex"),
  };
}

describe("Night Wire DESIGN.md token parity and WCAG 2.2 AA contrast ratios (R017 / D009)", () => {
  const designMd = readFileSync(DESIGN_MD_PATH, "utf8");
  const designColors = parseDesignMdColors(designMd);
  const tokensCss = readFileSync(TOKENS_CSS_PATH, "utf8");
  const cssTokens = parseCssCustomProperties(tokensCss);

  it("mirrors every DESIGN.md color token verbatim in apps/web/src/nightwire/tokens.css", () => {
    expect(designColors.size).toBeGreaterThanOrEqual(25);
    for (const [name, expectedHex] of designColors.entries()) {
      const cssVar = `--nw-${name}`;
      const actual = cssTokens.get(cssVar);
      expect(actual, `Missing CSS custom property ${cssVar} from DESIGN.md`).toBeDefined();
      expect(
        normalizeColorString(actual!),
        `Token ${cssVar} drifted from DESIGN.md (${expectedHex})`,
      ).toBe(normalizeColorString(expectedHex));
    }
    expect(cssTokens.get("--nw-radius")).toBe("8px");
  });

  it("proves every DESIGN.md foreground/background text pair meets >= 4.5:1 WCAG 2.2 AA contrast", () => {
    const color = (token: string): RgbaColor => {
      const val = cssTokens.get(`--nw-${token}`) ?? designColors.get(token);
      if (!val) {
        throw new Error(`Unknown Night Wire color token: ${token}`);
      }
      return parseColor(val);
    };

    const canvas = color("canvas");
    const railBg = color("rail-bg");
    const panelBg = color("panel-bg");
    const cardBg = color("card-bg");
    const askBg = color("ask-bg");
    const inputBg = color("input-bg");
    const hoverBg = color("hover-bg");
    const agentSelectedBg = color("agent-selected-bg");
    const masthead = color("masthead");
    const accent = color("accent");
    const positiveGreen = color("positive-green");
    const positiveGreenHover = color("positive-green-hover");
    const dissentRed = color("dissent-red");
    const dissentTintOnCard = compositeOver(color("dissent-tint"), cardBg);
    const dissentTintOnRail = compositeOver(color("dissent-tint"), railBg);
    const dissentCardOnCanvas = compositeOver(color("dissent-card-tint"), canvas);
    const dissentCardHoverOnCanvas = compositeOver(color("dissent-card-hover"), canvas);

    const textPairs: ReadonlyArray<readonly [string, RgbaColor, RgbaColor]> = [
      // Primary and secondary ink on all reading surfaces
      ["ink on canvas", color("ink"), canvas],
      ["ink on rail-bg", color("ink"), railBg],
      ["ink on panel-bg", color("ink"), panelBg],
      ["ink on card-bg", color("ink"), cardBg],
      ["ink on hover-bg", color("ink"), hoverBg],
      ["ink on agent-selected-bg", color("ink"), agentSelectedBg],
      ["ink on input-bg", color("ink"), inputBg],
      ["copy on canvas", color("copy"), canvas],
      ["copy on rail-bg", color("copy"), railBg],
      ["copy on panel-bg", color("copy"), panelBg],
      ["copy on card-bg", color("copy"), cardBg],
      ["copy on input-bg", color("copy"), inputBg],
      ["copy on dissent-card-tint", color("copy"), dissentCardOnCanvas],
      ["copy on dissent-card-hover", color("copy"), dissentCardHoverOnCanvas],

      // Apparatus dim, micro, and placeholder inks
      ["dim on canvas", color("dim"), canvas],
      ["dim on rail-bg", color("dim"), railBg],
      ["dim on panel-bg", color("dim"), panelBg],
      ["dim on card-bg", color("dim"), cardBg],
      ["dim on agent-selected-bg", color("dim"), agentSelectedBg],
      ["micro on canvas", color("micro"), canvas],
      ["micro on rail-bg", color("micro"), railBg],
      ["micro on panel-bg", color("micro"), panelBg],
      ["micro on card-bg", color("micro"), cardBg],
      ["micro on ask-bg", color("micro"), askBg],
      ["muted on canvas", color("muted"), canvas],
      ["muted on rail-bg", color("muted"), railBg],
      ["muted on card-bg", color("muted"), cardBg],
      ["muted on agent-selected-bg", color("muted"), agentSelectedBg],
      ["placeholder on input-bg", color("placeholder"), inputBg],

      // Accent signal & masthead band pairs
      ["accent on canvas", accent, canvas],
      ["accent on rail-bg", accent, railBg],
      ["accent on panel-bg", accent, panelBg],
      ["accent on card-bg", accent, cardBg],
      ["accent-dim on canvas", color("accent-dim"), canvas],
      ["masthead-ink on masthead", color("masthead-ink"), masthead],
      ["mast-ink-dim on masthead", color("mast-ink-dim"), masthead],
      ["mast-ink-soft on masthead", color("mast-ink-soft"), masthead],
      ["action text on accent", color("action-ink"), accent],
      ["action text on hover", color("action-ink"), color("accent-hover")],
      ["accent on selected item", accent, agentSelectedBg],
      ["accent on profile", accent, color("profile-bg")],
      ["dim on profile", color("dim"), color("profile-bg")],

      // Semantic green, red, and system-blue text pairs
      ["positive-green on canvas", positiveGreen, canvas],
      ["positive-green on rail-bg", positiveGreen, railBg],
      ["positive-green on panel-bg", positiveGreen, panelBg],
      ["action-ink on positive-green", color("action-ink"), positiveGreen],
      ["action-ink on positive-green-hover", color("action-ink"), positiveGreenHover],
      ["dissent-red on canvas", dissentRed, canvas],
      ["dissent-red on rail-bg", dissentRed, railBg],
      ["dissent-red on card-bg", dissentRed, cardBg],
      ["dissent-red on dissent-tint/card-bg", dissentRed, dissentTintOnCard],
      ["dissent-red on dissent-card-tint/canvas", dissentRed, dissentCardOnCanvas],
      ["dissent-ink on dissent-tint/card-bg", color("dissent-ink"), dissentTintOnCard],
      ["dissent-ink on dissent-tint/rail-bg", color("dissent-ink"), dissentTintOnRail],
      ["dissent-detent-ink on dissent-red", color("dissent-detent-ink"), dissentRed],
      ["system-blue on canvas", color("system-blue"), canvas],
      ["system-blue on panel-bg", color("system-blue"), panelBg],
      ["system-blue on card-bg", color("system-blue"), cardBg],
    ];

    for (const [label, fg, bg] of textPairs) {
      const ratio = contrastRatio(fg, bg);
      expect(ratio, `${label} contrast ratio ${ratio.toFixed(2)}:1 must be >= 4.5:1`).toBeGreaterThanOrEqual(
        4.5,
      );
    }

    // Non-text 6x6 watching status dot meets WCAG 1.4.11 (>= 3.0:1) on rail-bg.
    expect(contrastRatio(color("field-edge"), inputBg)).toBeGreaterThanOrEqual(3);
    const watchingRatio = contrastRatio(color("watching"), railBg);
    expect(
      watchingRatio,
      `watching dot on rail-bg (${watchingRatio.toFixed(2)}:1) must be >= 3.0:1`,
    ).toBeGreaterThanOrEqual(3.0);
  });

  it("enforces flat ink-on-canvas geometry and zero remote font URLs across all Night Wire CSS modules", () => {
    const cssFiles = [
      "tokens.css",
      "fonts.css",
      "layout.css",
      "desk-rail.css",
      "wire.css",
      "side-rail.css",
      "rooms.css",
      "dialogs.css",
      "privacy.css",
    ];
    for (const file of cssFiles) {
      const content = readFileSync(resolve(NIGHTWIRE_CSS_DIR, file), "utf8");
      expect(content, `${file} must not declare shadows`).not.toMatch(
        /box-shadow|text-shadow|drop-shadow/i,
      );
      expect(content, `${file} must not declare CSS gradients`).not.toMatch(
        /(?:linear|radial|conic)-gradient\s*\(/i,
      );
      expect(content, `${file} must not declare backdrop-filter`).not.toMatch(/backdrop-filter/i);
      expect(content, `${file} must not load remote Google Fonts`).not.toMatch(
        /https?:\/\/|fonts\.googleapis|fonts\.gstatic/i,
      );
      for (const blurMatch of content.matchAll(/blur\(\s*(\d+(?:\.\d+)?)px\s*\)/g)) {
        expect(Number(blurMatch[1]), `${file} blur-in must stay <= 3px`).toBeLessThanOrEqual(3);
      }
    }
  });
});

describe("Night Wire Playwright visual baseline policy and committed manifest (R017)", () => {
  it("pins isolated Playwright config to <= 0.5% diff, updateSnapshots='none', trace='off', and all required viewports", () => {
    expect(NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO).toBe(0.005);
    expect(NIGHT_WIRE_REFLOW_WIDTH_PX).toBe(320);
    expect(nightWireConfig.expect?.toHaveScreenshot?.maxDiffPixelRatio).toBe(0.005);
    expect(nightWireConfig.expect?.toHaveScreenshot?.animations).toBe("disabled");
    expect(nightWireConfig.updateSnapshots).toBe("none");
    expect(nightWireConfig.use?.trace).toBe("off");
    expect(NIGHT_WIRE_PARITY_VIEWPORTS.map((v) => v.name)).toEqual([
      "1440x900",
      "1120x800",
      "960x720",
      "390x844",
    ]);
  });

  it("verifies night-wire-baselines/manifest.json matches all 5 unmasked PNG baselines on disk with zero masked selectors (D003)", () => {
    expect(existsSync(BASELINES_MANIFEST_PATH), "Missing night-wire-baselines/manifest.json").toBe(
      true,
    );
    const manifest = JSON.parse(readFileSync(BASELINES_MANIFEST_PATH, "utf8")) as BaselineManifest;

    expect(manifest.schema_version).toBe("1.0");
    expect(manifest.profile).toBe("night-wire");
    expect(manifest.max_diff_pixel_ratio).toBe(NIGHT_WIRE_MAX_DIFF_PIXEL_RATIO);
    expect(manifest.update_snapshots).toBe("none");
    expect(manifest.reflow_width_css_px).toBe(NIGHT_WIRE_REFLOW_WIDTH_PX);
    expect(NIGHT_WIRE_EPHEMERAL_MASK_SELECTORS).toEqual([]);
    expect([...manifest.masked_ephemeral_selectors]).toEqual([]);
    expect(manifest.baselines).toHaveLength(NIGHT_WIRE_BASELINE_STATES.length);
    expect(manifest.baselines).toHaveLength(5);

    for (const baseline of NIGHT_WIRE_BASELINE_STATES) {
      const entry = manifest.baselines.find((b) => b.id === baseline.id);
      expect(entry, `Missing manifest baseline entry for ${baseline.id}`).toBeDefined();
      expect(entry!.viewport).toEqual({ width: baseline.width, height: baseline.height });
      expect(entry!.layout).toBe(baseline.layout);

      const pngPath = resolve(BASELINES_DIR, entry!.file);
      expect(existsSync(pngPath), `Missing committed PNG baseline: ${pngPath}`).toBe(true);
      const png = readPngDimensions(pngPath);
      expect(png.width, `${entry!.file} width must equal ${baseline.width}`).toBe(baseline.width);
      expect(png.height, `${entry!.file} height must equal ${baseline.height}`).toBe(
        baseline.height,
      );
      expect(png.bytes, `${entry!.file} byte length must match manifest`).toBe(entry!.bytes);
      expect(png.sha256, `${entry!.file} SHA-256 digest must match manifest`).toBe(entry!.sha256);
    }
  });
});
