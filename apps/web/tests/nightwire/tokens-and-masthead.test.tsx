import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { Masthead, formatOpenedUtc } from "../../src/nightwire/Masthead";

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

function compositeOver(
  foregroundHex: string,
  alpha: number,
  backgroundHex: string,
): string {
  const [fr, fg, fb] = hexToRgb(foregroundHex);
  const [br, bg, bb] = hexToRgb(backgroundHex);
  const r = Math.round(fr * alpha + br * (1 - alpha));
  const g = Math.round(fg * alpha + bg * (1 - alpha));
  const b = Math.round(fb * alpha + bb * (1 - alpha));
  return `#${[r, g, b].map((c) => c.toString(16).padStart(2, "0")).join("")}`;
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
  it("resolves every Spectral, Archivo, and Azeret Mono woff2 face locally with verified SHA-256 digests and zero remote URLs", () => {
    const manifestRaw = readFileSync(MANIFEST_PATH, "utf8");
    const fontsCss = readFileSync(FONTS_CSS_PATH, "utf8");

    expect(manifestRaw).not.toMatch(/https?:\/\/|fonts\.googleapis|fonts\.gstatic/i);
    expect(fontsCss).not.toMatch(/https?:\/\/|fonts\.googleapis|fonts\.gstatic|url\(\s*['"]?\/\//i);

    const manifest = JSON.parse(manifestRaw) as FontManifest;
    const serverRs = readFileSync(SERVER_RS_PATH, "utf8");
    expect(manifest.schema_version).toBe("1.0");
    expect(manifest.profile).toBe("night-wire");
    expect(manifest.remote_requests_allowed).toBe(false);
    expect(manifest.faces).toHaveLength(8);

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
  it("declares exact DESIGN.md tokens, zero-radius flat hairlines, zero shadows/gradients, and verbatim breakpoints", () => {
    const tokensCss = readFileSync(TOKENS_CSS_PATH, "utf8");
    const layoutCss = readFileSync(LAYOUT_CSS_PATH, "utf8");

    for (const requiredToken of [
      "--nw-carbon: #0E0C09;",
      "--nw-rail-bg: #120F0B;",
      "--nw-panel-bg: #161208;",
      "--nw-card-bg: #19140C;",
      "--nw-masthead: #E89842;",
      "--nw-masthead-ink: #18110A;",
      "--nw-mast-rule: #6C4719;",
      "--nw-mast-ink-dim: #402A10;",
      "--nw-mast-badge-rule: #4F3313;",
      "--nw-mast-ink-soft: #241709;",
      "--nw-amber: #F0A44C;",
      "--nw-amber-dim: #B98647;",
      "--nw-bone: #E9DECB;",
      "--nw-bone-2: #D2C6B2;",
      "--nw-dim: #B6A790;",
      "--nw-micro: #B3A288;",
      "--nw-dim-strong: #5D5140;",
      "--nw-placeholder: #8B7C64;",
      "--nw-positive-green: #59C07F;",
      "--nw-positive-green-hover: #7EDBA4;",
      "--nw-positive-border: rgba(98, 201, 138, 0.4);",
      "--nw-action-ink: #0C1F14;",
      "--nw-dissent-red: #F07A64;",
      "--nw-dissent-ink: #E8C9BF;",
      "--nw-system-blue: #8FB2D6;",
      "--nw-watching: #7D725F;",
      "--nw-agent-selected-bg: #221B11;",
      "--nw-scroll-thumb: #6A4B28;",
      "--nw-hairline: rgba(233, 222, 203, 0.16);",
      "--nw-hairline-subtle: rgba(233, 222, 203, 0.09);",
      "--nw-hairline-amber: rgba(240, 164, 76, 0.42);",
      "--nw-radius: 0px;",
    ]) {
      expect(tokensCss).toContain(requiredToken);
    }

    // Flat geometry: border-radius: 0 and zero shadows, gradients, or glass effects.
    expect(layoutCss).toContain("border-radius: 0;");
    for (const css of [tokensCss, layoutCss]) {
      expect(css).not.toMatch(/box-shadow|text-shadow|drop-shadow/i);
      expect(css).not.toMatch(/(?:linear|radial|conic)-gradient\s*\(/i);
      expect(css).not.toMatch(/backdrop-filter/i);
    }

    // Filing blur-in exception stays <= 3px.
    for (const blurMatch of layoutCss.matchAll(/blur\(\s*(\d+(?:\.\d+)?)px\s*\)/g)) {
      expect(Number(blurMatch[1])).toBeLessThanOrEqual(3);
    }

    // Exact responsive grid, breakpoints, cascade ordering, and reduced-motion rules.
    expect(layoutCss).toContain("grid-template-columns: 236px minmax(0, 1fr) 290px;");
    expect(layoutCss).toContain('grid-template-areas: "desk wire side";');
    expect(layoutCss).toContain("height: 46px;");
    expect(layoutCss).toContain("outline: 2px solid var(--nw-amber);");

    const idx1120 = layoutCss.indexOf("@media (max-width: 1120px)");
    const idx880 = layoutCss.indexOf("@media (max-width: 880px)");
    const idx680 = layoutCss.indexOf("@media (max-width: 680px)");
    const idx560 = layoutCss.indexOf("@media (max-width: 560px)");
    const idx390 = layoutCss.indexOf("@media (max-width: 390px)");
    const idx350 = layoutCss.indexOf("@media (max-width: 350px)");
    const idxReduced = layoutCss.indexOf("@media (prefers-reduced-motion: reduce)");

    expect(idx1120).toBeGreaterThan(-1);
    expect(idx880).toBeGreaterThan(idx1120);
    expect(idx680).toBeGreaterThan(idx880);
    expect(idx560).toBeGreaterThan(idx680);
    expect(idx390).toBeGreaterThan(idx560);
    expect(idx350).toBeGreaterThan(idx390);
    expect(idxReduced).toBeGreaterThan(idx350);

    // Tablet widths (561-880px) must retain the 46px masthead, 21px wordmark, and PRIVATE WIRE subtitle.
    const block880To560 = layoutCss.slice(idx880, idx560);
    expect(block880To560).not.toMatch(/\.nightwire-masthead\s*\{[^}]*height:/);
    expect(block880To560).not.toContain(".nightwire-wordmark");
    expect(block880To560).not.toMatch(/\.nightwire-masthead-sub\s*\{[^}]*display:\s*none/);

    // Compact 40px single-line masthead and subtitle/session hiding apply at <= 560px.
    const block560To390 = layoutCss.slice(idx560, idx390);
    expect(block560To390).toContain("height: 40px;");
    expect(block560To390).toContain("font-size: var(--nw-size-dispatch-head);");
    expect(block560To390).toContain(".nightwire-masthead-sub,\n  .nightwire-session");
    expect(block560To390).toContain("display: none;");

    expect(layoutCss).toContain("grid-template-columns: 204px minmax(0, 1fr) 262px;");
    expect(layoutCss).toContain('"wire"\n      "desk"\n      "side"');
    expect(layoutCss).toContain("grid-template-columns: repeat(3, minmax(0, 1fr));");
    expect(layoutCss).toContain("padding-left: 52px;");
    expect(layoutCss).toContain("left: 23px;");
    expect(layoutCss).toContain("height: 40px;");
  });

  it("meets WCAG 2.2 AA (>= 4.5:1) contrast on every Night Wire text/ground pair", () => {
    const dissentCardBg = compositeOver("#F07A64", 0.06, "#19140C");
    const pairs: ReadonlyArray<readonly [string, string, string]> = [
      ["bone on carbon", "#E9DECB", "#0E0C09"],
      ["bone-2 on card", "#D2C6B2", "#19140C"],
      ["micro on rail", "#B3A288", "#120F0B"],
      ["dim on panel", "#B6A790", "#161208"],
      ["dim on input", "#B6A790", "#0B0906"],
      ["placeholder on input", "#8B7C64", "#0B0906"],
      ["amber on card", "#F0A44C", "#19140C"],
      ["masthead ink on masthead amber", "#18110A", "#E89842"],
      ["masthead dim ink on masthead amber", "#402A10", "#E89842"],
      ["masthead soft ink on masthead amber", "#241709", "#E89842"],
      ["dissent ink on dissent card tint", "#E8C9BF", dissentCardBg],
      ["dissent red on card", "#F07A64", "#19140C"],
      ["dissent detent ink on dissent red", "#1B0D09", "#F07A64"],
      ["action ink on positive green", "#0C1F14", "#59C07F"],
      ["positive green on rail", "#59C07F", "#120F0B"],
      ["system blue on carbon", "#8FB2D6", "#0E0C09"],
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
  it("renders synthetic mode with TerminalQ, PRIVATE WIRE, SYNTHETIC DEMO, SESS id, and static opened HH:MM UTC", () => {
    render(
      <Masthead
        sessionId="04-C7A"
        openedAt="2026-12-22T22:41:18Z"
        mode="synthetic"
      />,
    );

    const banner = screen.getByRole("banner");
    expect(banner.getAttribute("data-mode")).toBe("synthetic");
    expect(screen.getByRole("heading", { level: 1, name: "TerminalQ" })).toBeTruthy();
    expect(screen.getByText("PRIVATE WIRE")).toBeTruthy();
    expect(screen.getByText("SYNTHETIC DEMO")).toBeTruthy();
    expect(screen.getByText("SESS 04-C7A")).toBeTruthy();

    const timeEl = screen.getByText("opened 22:41 UTC");
    expect(timeEl.tagName).toBe("TIME");
    expect(timeEl.getAttribute("datetime")).toBe("2026-12-22T22:41:18Z");
  });

  it("renders live mode with LIVE badge and normalizes offset RFC 3339 timestamps to UTC", () => {
    render(
      <Masthead
        sessionId="LIVE-91"
        openedAt="2026-12-22T17:41:00-05:00"
        mode="live"
      />,
    );

    const banner = screen.getByRole("banner");
    expect(banner.getAttribute("data-mode")).toBe("live");
    expect(screen.getByText("LIVE")).toBeTruthy();
    expect(screen.queryByText("SYNTHETIC DEMO")).toBeNull();
    expect(screen.getByText("SESS LIVE-91")).toBeTruthy();
    expect(screen.getByText("opened 22:41 UTC")).toBeTruthy();
  });

  it("never schedules client clock ticks or makes network calls", () => {
    vi.useFakeTimers();
    const intervalSpy = vi.spyOn(globalThis, "setInterval");
    const timeoutSpy = vi.spyOn(globalThis, "setTimeout");
    const fetchSpy = vi.spyOn(globalThis, "fetch");

    render(
      <Masthead
        sessionId="04-C7A"
        openedAt="2026-12-22T22:41:00Z"
        mode="synthetic"
      />,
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

    render(<Masthead sessionId="   " openedAt="invalid" mode="synthetic" />);

    expect(screen.getByText("SESS —")).toBeTruthy();
    const timeEl = screen.getByText("opened — UTC");
    expect(timeEl.getAttribute("datetime")).toBeNull();
  });
});
