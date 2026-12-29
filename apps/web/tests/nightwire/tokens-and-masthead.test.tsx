import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { Masthead } from "../../src/nightwire/Masthead";
import { DeskRail } from "../../src/nightwire/DeskRail";
import { formatOpenedUtc } from "../../src/nightwire/mentions";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const PUBLIC_ROOT = resolve(WEB_ROOT, "public");
const EMBEDDED_FONTS_ROOT = resolve(REPO_ROOT, "crates/terminalq-api/assets/web");
const MANIFEST_PATH = resolve(PUBLIC_ROOT, "fonts/nightwire/manifest.json");
const FONTS_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/fonts.css");
const TOKENS_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/tokens.css");
const LAYOUT_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/layout.css");
const SERVER_RS_PATH = resolve(REPO_ROOT, "crates/terminalq-api/src/server.rs");

interface FontManifestFace {
  readonly family: string;
  readonly style: "normal" | "italic";
  readonly weight: string;
  readonly weights: readonly number[];
  readonly file: string;
  readonly public_path: string;
  readonly url: string;
  readonly format: string;
  readonly bytes: number;
  readonly sha256: string;
  readonly license: string;
}

interface FontManifest {
  readonly schema_version: string;
  readonly profile: string;
  readonly license: string;
  readonly remote_requests_allowed: boolean;
  readonly faces: readonly FontManifestFace[];
}

interface ParsedFontFace {
  readonly family: string;
  readonly style: string;
  readonly weight: string;
  readonly display: string;
  readonly url: string;
  readonly format: string;
}

function parseFontFaceBlocks(css: string): ParsedFontFace[] {
  const blocks: ParsedFontFace[] = [];
  const blockPattern = /@font-face\s*\{([^}]+)\}/g;
  for (const match of css.matchAll(blockPattern)) {
    const body = match[1] ?? "";
    const family = /font-family:\s*"([^"]+)"\s*;/.exec(body)?.[1] ?? "";
    const style = /font-style:\s*([^;]+)\s*;/.exec(body)?.[1]?.trim() ?? "";
    const weight = /font-weight:\s*([^;]+)\s*;/.exec(body)?.[1]?.trim() ?? "";
    const display = /font-display:\s*([^;]+)\s*;/.exec(body)?.[1]?.trim() ?? "";
    const srcMatch = /src:\s*url\("([^"]+)"\)\s*format\("([^"]+)"\)\s*;/.exec(body);
    blocks.push({
      family,
      style,
      weight,
      display,
      url: srcMatch?.[1] ?? "",
      format: srcMatch?.[2] ?? "",
    });
  }
  return blocks;
}

function hexToRgb(hex: string): [number, number, number] {
  const clean = hex.replace("#", "");
  const r = Number.parseInt(clean.slice(0, 2), 16);
  const g = Number.parseInt(clean.slice(2, 4), 16);
  const b = Number.parseInt(clean.slice(4, 6), 16);
  return [r, g, b];
}

function relativeLuminance(hex: string): number {
  const channels = hexToRgb(hex).map((channel) => {
    const normalized = channel / 255;
    return normalized <= 0.03928
      ? normalized / 12.92
      : ((normalized + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * channels[0]! + 0.7152 * channels[1]! + 0.0722 * channels[2]!;
}

function contrastRatio(foreground: string, background: string): number {
  const l1 = relativeLuminance(foreground);
  const l2 = relativeLuminance(background);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("Night Wire self-hosted typography and asset manifest (AC 1 / R011 / D009)", () => {
  it("resolves every Lato, Spectral, Archivo, and Azeret Mono woff2 face locally with verified SHA-256 digests and zero remote URLs", () => {
    const manifestRaw = readFileSync(MANIFEST_PATH, "utf8");
    const fontsCss = readFileSync(FONTS_CSS_PATH, "utf8");

    expect(manifestRaw).not.toMatch(/https?:\/\/|fonts\.googleapis|fonts\.gstatic/i);
    expect(fontsCss).not.toMatch(/https?:\/\/|fonts\.googleapis|fonts\.gstatic|url\(\s*['"]?\/\//i);

    const manifest = JSON.parse(manifestRaw) as FontManifest;
    const serverRs = readFileSync(SERVER_RS_PATH, "utf8");
    expect(manifest.schema_version).toBe("1.0");
    expect(manifest.profile).toBe("night-wire");
    expect(manifest.remote_requests_allowed).toBe(false);
    expect(manifest.faces).toHaveLength(10);

    const cssFaces = parseFontFaceBlocks(fontsCss);
    expect(cssFaces).toHaveLength(manifest.faces.length);

    const manifestByUrl = new Map(manifest.faces.map((face) => [face.url, face]));
    const cssUrls = new Set(cssFaces.map((face) => face.url));
    expect(cssUrls.size).toBe(manifest.faces.length);

    for (const cssFace of cssFaces) {
      expect(cssFace.format).toBe("woff2");
      expect(cssFace.display).toBe("swap");
      expect(cssFace.url.startsWith("/fonts/")).toBe(true);

      const entry = manifestByUrl.get(cssFace.url);
      expect(entry, `Missing manifest entry for ${cssFace.url}`).toBeDefined();
      expect(cssFace.family).toBe(entry!.family);
      expect(cssFace.style).toBe(entry!.style);
      expect(cssFace.weight).toBe(entry!.weight);
    }

    for (const face of manifest.faces) {
      expect(face.format).toBe("woff2");
      expect(face.license).toBe("OFL-1.1");
      expect(face.url).toBe(`/${face.public_path}`);

      const assetPath = resolve(PUBLIC_ROOT, face.public_path);
      expect(existsSync(assetPath), `Missing local font asset: ${assetPath}`).toBe(true);

      const bytes = readFileSync(assetPath);
      expect(bytes.subarray(0, 4).toString("ascii")).toBe("wOF2");
      expect(bytes.byteLength).toBe(face.bytes);

      const digest = createHash("sha256").update(bytes).digest("hex");
      expect(digest).toBe(face.sha256);

      // Verify identical embedded asset and server allowlist entry in terminalq-api.
      const embeddedPath = resolve(EMBEDDED_FONTS_ROOT, face.public_path);
      expect(existsSync(embeddedPath), `Missing embedded font asset: ${embeddedPath}`).toBe(true);
      const embeddedBytes = readFileSync(embeddedPath);
      expect(createHash("sha256").update(embeddedBytes).digest("hex")).toBe(face.sha256);
      expect(serverRs).toContain(`"${face.file}" => Some(`);
    }

    // Confirm required family/weight/style coverage: Spectral 400/500/600 normal & italic,
    // Archivo 400/500, and Azeret Mono 400/500.
    const hasCoverage = (family: string, style: "normal" | "italic", weight: number): boolean =>
      manifest.faces.some(
        (face) =>
          face.family === family && face.style === style && face.weights.includes(weight),
      );

    expect(hasCoverage("Lato", "normal", 400)).toBe(true);
    expect(hasCoverage("Lato", "normal", 700)).toBe(true);
    expect(hasCoverage("Spectral", "normal", 400)).toBe(true);
    expect(hasCoverage("Spectral", "normal", 500)).toBe(true);
    expect(hasCoverage("Spectral", "normal", 600)).toBe(true);
    expect(hasCoverage("Spectral", "italic", 400)).toBe(true);
    expect(hasCoverage("Spectral", "italic", 500)).toBe(true);
    expect(hasCoverage("Spectral", "italic", 600)).toBe(true);
    expect(hasCoverage("Archivo", "normal", 400)).toBe(true);
    expect(hasCoverage("Archivo", "normal", 500)).toBe(true);
    expect(hasCoverage("Azeret Mono", "normal", 400)).toBe(true);
    expect(hasCoverage("Azeret Mono", "normal", 500)).toBe(true);
  });
});

describe("Night Wire Impeccable tokens, flat geometry, contrast, and responsive shell grid (AC 2 / R011 / R012)", () => {
  it("declares exact DESIGN.md tokens, quiet surfaces and hairlines, zero shadows/gradients, and verbatim breakpoints", () => {
    const tokensCss = readFileSync(TOKENS_CSS_PATH, "utf8");
    const layoutCss = readFileSync(LAYOUT_CSS_PATH, "utf8");

    for (const requiredToken of [
      "--nw-canvas: #FFFFFF;",
      "--nw-rail-bg: #F1F4F8;",
      "--nw-panel-bg: #FCFDFF;",
      "--nw-card-bg: #FFFFFF;",
      "--nw-masthead: #FFFFFF;",
      "--nw-masthead-ink: #192941;",
      "--nw-mast-rule: #DFE5EC;",
      "--nw-mast-ink-dim: #52657B;",
      "--nw-mast-badge-rule: #BDCCE0;",
      "--nw-mast-ink-soft: #2D3E53;",
      "--nw-accent: #2851AA;",
      "--nw-accent-dim: #345591;",
      "--nw-ink: #192941;",
      "--nw-copy: #2D3E53;",
      "--nw-dim: #506177;",
      "--nw-micro: #52657B;",
      "--nw-dim-strong: #344762;",
      "--nw-placeholder: #5A6B80;",
      "--nw-positive-green: #146A51;",
      "--nw-positive-green-hover: #0F573F;",
      "--nw-positive-border: #80B4A2;",
      "--nw-action-ink: #FFFFFF;",
      "--nw-dissent-red: #9E383B;",
      "--nw-dissent-ink: #733034;",
      "--nw-system-blue: #2851AA;",
      "--nw-watching: #52657B;",
      "--nw-agent-selected-bg: #DEE8FA;",
      "--nw-scroll-thumb: #7F90A3;",
      "--nw-hairline: #DFE5EC;",
      "--nw-hairline-subtle: #E8EDF3;",
      "--nw-hairline-accent: #A5BBE3;",
      "--nw-radius: 8px;",
    ]) {
      expect(tokensCss).toContain(requiredToken);
    }

    expect(tokensCss).toContain('--nw-font-ui: "Lato", system-ui');
    expect(tokensCss).toContain("--nw-size-label: 13px;");
    expect(tokensCss).toContain("--nw-size-body: 17px;");
    expect(tokensCss).toContain("--nw-size-lede: 25px;");
    for (const css of [tokensCss, layoutCss]) {
      expect(css).not.toMatch(/box-shadow|text-shadow|drop-shadow/i);
      expect(css).not.toMatch(/(?:linear|radial|conic)-gradient\s*\(/i);
      expect(css).not.toMatch(/backdrop-filter/i);
    }

    // Filing blur-in exception stays <= 3px.
    for (const blurMatch of layoutCss.matchAll(/blur\(\s*(\d+(?:\.\d+)?)px\s*\)/g)) {
      expect(Number(blurMatch[1])).toBeLessThanOrEqual(3);
    }

    expect(layoutCss).toContain("grid-template-columns: var(--nw-col-desk) minmax(0, 1fr) var(--nw-col-side);");
    expect(layoutCss).toContain("min-height: var(--nw-masthead-height);");
    expect(layoutCss).toContain("outline: 2px solid var(--nw-accent);");
    expect(layoutCss).toContain("@media (prefers-reduced-motion: reduce)");
    const tablet = tokensCss.indexOf("@media (max-width: 1120px)");
    const phone = tokensCss.indexOf("@media (max-width: 880px)");
    expect(tablet).toBeGreaterThan(0);
    expect(phone).toBeGreaterThan(tablet);
    expect(tokensCss.slice(0, tablet)).toContain("--nw-masthead-height: 68px;");
    expect(tokensCss.slice(0, tablet)).toContain("--nw-masthead-height-narrow: 54px;");
    expect(tokensCss.slice(0, tablet)).toContain("--nw-col-desk: clamp(225px, 17vw, 274px);");
    expect(tokensCss.slice(0, tablet)).toContain("--nw-col-side: clamp(314px, 24.1vw, 402px);");
    expect(tokensCss.slice(tablet, phone)).toContain("--nw-col-desk: 207px;");
    expect(tokensCss.slice(tablet, phone)).toContain("--nw-col-side: 268px;");
    expect(tokensCss.slice(phone)).toContain("--nw-masthead-height: var(--nw-masthead-height-narrow);");
    expect(tokensCss.slice(phone)).toContain("--nw-gutter: 16px;");
    expect(tokensCss.slice(phone)).toContain("--nw-size-body: 16px;");
    const narrow = layoutCss.slice(layoutCss.indexOf("@media (max-width: 880px)"));
    expect(narrow).toContain(".nightwire-grid { grid-template-columns: 100%; }");
    for (const panel of ["wire", "desk", "side"]) {
      expect(narrow).toContain(`[data-mobile-panel="${panel}"]`);
    }
    expect(narrow).toContain(".nightwire-menu-toggle { display: flex;");
  });

  it("meets WCAG 2.2 AA (>= 4.5:1) contrast on every Night Wire text/ground pair", () => {
    const dissentCardBg = "#FFF5F3";
    const pairs: ReadonlyArray<readonly [string, string, string]> = [
      ["ink on canvas", "#192941", "#FFFFFF"],
      ["copy on card", "#2D3E53", "#FFFFFF"],
      ["micro on rail", "#52657B", "#F1F4F8"],
      ["dim on panel", "#506177", "#FCFDFF"],
      ["dim on input", "#506177", "#FFFFFF"],
      ["placeholder on input", "#5A6B80", "#FFFFFF"],
      ["accent on card", "#2851AA", "#FFFFFF"],
      ["masthead ink on masthead", "#192941", "#FFFFFF"],
      ["masthead dim ink on masthead", "#52657B", "#FFFFFF"],
      ["masthead soft ink on masthead", "#2D3E53", "#FFFFFF"],
      ["dissent ink on dissent card tint", "#733034", dissentCardBg],
      ["dissent red on card", "#9E383B", "#FFFFFF"],
      ["dissent detent ink on dissent red", "#FFFFFF", "#9E383B"],
      ["action ink on positive green", "#FFFFFF", "#146A51"],
      ["positive green on rail", "#146A51", "#F1F4F8"],
      ["system blue on canvas", "#2851AA", "#FFFFFF"],
    ];

    for (const [label, fg, bg] of pairs) {
      const ratio = contrastRatio(fg, bg);
      expect(ratio, `${label} (${fg} on ${bg}) contrast ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(
        4.5,
      );
    }
  });
});

describe("Night Wire Masthead component (AC 3 / R012)", () => {
  it("renders mode in the masthead and session details once in the desk", () => {
    render(
      <>
        <Masthead mode="synthetic" panel="wire" onChangePanel={vi.fn()} />
        <DeskRail participants={[]} filedCount={0} selectedAgentId={null} onSelectAgent={vi.fn()}
          sessionId="04-C7A" openedAt="2026-12-22T22:41:18Z" />
      </>,
    );

    const banner = screen.getByRole("banner");
    expect(banner.getAttribute("data-mode")).toBe("synthetic");
    expect(screen.getByRole("heading", { level: 1, name: "TerminalQ" })).toBeTruthy();
    expect(screen.getByText("Session details").closest("details")?.open).toBe(false);
    expect(screen.getByText("Synthetic demo")).toBeTruthy();
    expect(screen.getByText("Session details").closest("details")?.textContent).toContain("04-C7A · opened");

    const timeEl = screen.getByText("opened 22:41 UTC");
    expect(timeEl.tagName).toBe("TIME");
    expect(timeEl.getAttribute("datetime")).toBe("2026-12-22T22:41:18Z");
  });

  it("renders live mode with Live badge and normalizes offset RFC 3339 timestamps to UTC", () => {
    render(
      <>
        <Masthead mode="live" panel="wire" onChangePanel={vi.fn()} />
        <DeskRail participants={[]} filedCount={0} selectedAgentId={null} onSelectAgent={vi.fn()}
          sessionId="LIVE-91" openedAt="2026-12-22T17:41:00-05:00" />
      </>,
    );

    const banner = screen.getByRole("banner");
    expect(banner.getAttribute("data-mode")).toBe("live");
    expect(screen.getByText("Live")).toBeTruthy();
    expect(screen.queryByText("Synthetic demo")).toBeNull();
    expect(screen.getByText("Session details").closest("details")?.textContent).toContain("LIVE-91 · opened");
    expect(screen.getByText("opened 22:41 UTC")).toBeTruthy();
  });

  it("never schedules client clock ticks or makes network calls", () => {
    vi.useFakeTimers();
    const intervalSpy = vi.spyOn(globalThis, "setInterval");
    const timeoutSpy = vi.spyOn(globalThis, "setTimeout");
    const fetchSpy = vi.spyOn(globalThis, "fetch");

    render(
      <>
        <Masthead mode="synthetic" panel="wire" onChangePanel={vi.fn()} />
        <DeskRail participants={[]} filedCount={0} selectedAgentId={null} onSelectAgent={vi.fn()}
          sessionId="04-C7A" openedAt="2026-12-22T22:41:00Z" />
      </>,
    );

    act(() => {
      vi.advanceTimersByTime(5 * 60 * 1000);
    });

    expect(screen.getByText("opened 22:41 UTC")).toBeTruthy();
    expect(intervalSpy).not.toHaveBeenCalled();
    expect(timeoutSpy).not.toHaveBeenCalled();
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("degrades safely for invalid timestamps or blank session identifiers without throwing", () => {
    expect(formatOpenedUtc("2026-02-30T12:00:00Z")).toBe("opened — UTC");
    expect(formatOpenedUtc("not-a-timestamp")).toBe("opened — UTC");
    expect(formatOpenedUtc("2026-12-22T07:05:59Z")).toBe("opened 07:05 UTC");

    render(<>
        <Masthead mode="synthetic" panel="wire" onChangePanel={vi.fn()} />
        <DeskRail participants={[]} filedCount={0} selectedAgentId={null} onSelectAgent={vi.fn()}
          sessionId="   " openedAt="invalid" />
      </>);

    expect(screen.getByText("Session details").closest("details")?.textContent).toContain("— · opened");
    const timeEl = screen.getByText("opened — UTC");
    expect(timeEl.getAttribute("datetime")).toBeNull();
  });
});
