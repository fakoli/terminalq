import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import snapshot from "../../../contracts/examples/room-snapshot.json";
import { App } from "../src/App";
import { NightWireShell } from "../src/components/NightWireShell";
import { useLastRoom } from "../src/hooks/useLastRoom";

vi.mock("../src/hooks/useLastRoom", () => ({
  useLastRoom: vi.fn(),
}));

const useLastRoomMock = vi.mocked(useLastRoom);
const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");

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
  useLastRoomMock.mockReset();
  Reflect.deleteProperty(document, "fonts");
});

describe("Night Wire visual shell and first paint (T128)", () => {
  it("defines exact Night Wire tokens, flat geometry, responsive grid rules, and valid self-hosted woff2 fonts", () => {
    const imports = readFileSync(resolve(WEB_ROOT, "src/styles/tokens.css"), "utf8");
    expect(imports).toContain('@import "../nightwire/tokens.css";');
    expect(imports).toContain('@import "../nightwire/fonts.css";');
    const tokensCss = readFileSync(resolve(WEB_ROOT, "src/nightwire/tokens.css"), "utf8");
    const fontsCss = readFileSync(resolve(WEB_ROOT, "src/nightwire/fonts.css"), "utf8");
    const globalCss = readFileSync(resolve(WEB_ROOT, "src/styles/global.css"), "utf8");

    for (const token of [
      "--nw-canvas: #FFFFFF;",
      "--nw-rail-bg: #F1F4F8;",
      "--nw-panel-bg: #FCFDFF;",
      "--nw-card-bg: #FFFFFF;",
      "--nw-masthead: #FFFFFF;",
      "--nw-masthead-ink: #192941;",
      "--nw-accent: #2851AA;",
      "--nw-ink: #192941;",
      "--nw-copy: #2D3E53;",
      "--nw-dim: #506177;",
      "--nw-micro: #52657B;",
      "--nw-positive-green: #146A51;",
      "--nw-dissent-red: #9E383B;",
      "--nw-system-blue: #2851AA;",
      "--nw-radius: 8px;",
      "--nw-col-desk: clamp(225px, 17vw, 274px);",
      "--nw-col-side: clamp(314px, 24.1vw, 402px);",
    ]) {
      expect(tokensCss).toContain(token);
    }

    expect(globalCss).toContain('grid-template-areas: "desk wire side";');
    expect(tokensCss).toContain("@media (max-width: 1120px)");
    expect(globalCss).toContain("@media (max-width: 880px)");
    expect(globalCss).toContain('"wire"\n      "desk"\n      "side"');
    expect(globalCss).toContain("@media (max-width: 560px)");
    expect(globalCss).toContain("@media (prefers-reduced-motion: reduce)");
    expect(globalCss).toContain("outline: 2px solid var(--nw-accent);");

    const fontFiles = [
      "lato-400-latin.woff2",
      "lato-700-latin.woff2",
      "spectral-600-italic-latin.woff2",
      "spectral-400-latin.woff2",
      "spectral-500-latin.woff2",
      "spectral-600-latin.woff2",
      "spectral-400-italic-latin.woff2",
      "spectral-500-italic-latin.woff2",
      "archivo-latin.woff2",
      "azeret-mono-latin.woff2",
    ];

    for (const fontFile of fontFiles) {
      expect(fontsCss).toContain(`/fonts/${fontFile}`);
      const fullPath = resolve(WEB_ROOT, "public/fonts", fontFile);
      expect(existsSync(fullPath)).toBe(true);
      const header = readFileSync(fullPath).subarray(0, 4).toString("ascii");
      expect(header).toBe("wOF2");
    }

    const tokenPairs: ReadonlyArray<readonly [string, string]> = [
      ["#192941", "#FFFFFF"],
      ["#2D3E53", "#FFFFFF"],
      ["#52657B", "#F1F4F8"],
      ["#506177", "#FCFDFF"],
      ["#5A6B80", "#FFFFFF"],
      ["#2851AA", "#FFFFFF"],
      ["#192941", "#FFFFFF"],
      ["#52657B", "#FFFFFF"],
      ["#FFFFFF", "#146A51"],
      ["#733034", "#FFFFFF"],
    ];

    for (const [fg, bg] of tokenPairs) {
      expect(contrastRatio(fg, bg)).toBeGreaterThanOrEqual(4.5);
    }
  });

  it("renders masthead, landmarks, and accessible loading placeholders independently of data readiness (AC 1)", () => {
    render(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "loading", roomId: null, snapshot: null, notice: null }}
      />,
    );

    expect(screen.getByRole("link", { name: "Skip to the wire" }).getAttribute("href")).toBe(
      "#night-wire-main",
    );
    expect(screen.getByRole("heading", { level: 1, name: "TerminalQ" })).toBeTruthy();
    expect(document.querySelector(".nw-masthead .tq-mark")).toBeTruthy();

    const desk = screen.getByRole("complementary", { name: "The desk" });
    const wire = screen.getByRole("main", { name: "The wire" });
    const side = screen.getByRole("complementary", { name: "Mandate, portfolio, watchlist and ledger" });

    expect(desk.getAttribute("aria-busy")).toBe("true");
    expect(wire.getAttribute("aria-busy")).toBe("true");
    expect(wire.getAttribute("data-room-state")).toBe("loading");
    expect(side.getAttribute("aria-busy")).toBe("true");

    expect(screen.getByText("Restoring your saved room…")).toBeTruthy();
    expect(screen.getByText("Loading brief…")).toBeTruthy();
    expect(screen.getByText("Loading desk roster…")).toBeTruthy();
    expect(screen.getByLabelText("Ask the desk").hasAttribute("disabled")).toBe(true);
  });

  it("remains usable and reports failed fonts or shell assets without blocking reading content (AC 2)", () => {
    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot,
          notice: null,
        }}
        assetState={{
          status: "degraded",
          failures: [
            {
              kind: "font",
              name: "Spectral",
              detail: "Self-hosted webfont failed to load; system fallback typography is active.",
            },
            {
              kind: "asset",
              name: "global.css",
              detail: "Stylesheet failed to load.",
            },
          ],
        }}
      />,
    );

    const notice = screen.getByRole("status", { name: "Shell asset notice" });
    expect(notice.getAttribute("data-asset-status")).toBe("degraded");
    expect(notice.textContent).toContain("Spectral");
    expect(notice.textContent).toContain("global.css");
    expect(notice.textContent).toContain("reading surface remains usable");

    expect(screen.getByRole("main", { name: "The wire" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy();
    expect(screen.getByText("brief_0001")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByRole("status", { name: "Shell asset notice" })).toBeNull();
    expect(screen.getByText("brief_0001")).toBeTruthy();
  });

  it("detects runtime font loadingerror, rejected fonts.ready, stylesheet, script, and image errors while ignoring non-shell links and unrelated fonts", async () => {
    useLastRoomMock.mockReturnValue({
      status: "ready",
      roomId: "room_night_wire",
      snapshot,
      notice: null,
    });

    const listeners = new Map<string, Set<EventListener>>();
    const erroredFace = { family: '"Azeret Mono"', status: "error" } as unknown as FontFace;
    const fakeFontSet = {
      forEach(callback: (face: FontFace) => void) {
        callback(erroredFace);
      },
      ready: Promise.resolve(),
      addEventListener(type: string, listener: EventListener) {
        const set = listeners.get(type) ?? new Set<EventListener>();
        set.add(listener);
        listeners.set(type, set);
      },
      removeEventListener(type: string, listener: EventListener) {
        listeners.get(type)?.delete(listener);
      },
    };
    Object.defineProperty(document, "fonts", {
      configurable: true,
      value: fakeFontSet,
    });

    render(<App productName="TerminalQ" />);

    await waitFor(() => {
      const notice = screen.getByRole("status", { name: "Shell asset notice" });
      expect(notice.textContent).toContain("Azeret Mono");
    });

    act(() => {
      const fontErrEvent = new Event("loadingerror") as Event & { fontfaces?: readonly FontFace[] };
      fontErrEvent.fontfaces = [
        { family: '"Spectral"', status: "error" } as unknown as FontFace,
        { family: '"Unrelated Font"', status: "error" } as unknown as FontFace,
      ];
      for (const listener of listeners.get("loadingerror") ?? []) {
        listener(fontErrEvent);
      }
    });

    await waitFor(() => {
      const notice = screen.getByRole("status", { name: "Shell asset notice" });
      expect(notice.textContent).toContain("Spectral");
      expect(notice.textContent).not.toContain("Unrelated Font");
    });

    const iconLink = document.createElement("link");
    iconLink.rel = "icon";
    iconLink.setAttribute("href", "/favicon.ico");
    const failedLink = document.createElement("link");
    failedLink.rel = "stylesheet";
    failedLink.setAttribute("href", "/assets/night-wire.css?v=1");
    const failedScript = document.createElement("script");
    failedScript.setAttribute("src", "/assets/extra.js");
    const failedImg = document.createElement("img");
    failedImg.setAttribute("src", "/assets/mark.svg");
    document.head.append(iconLink, failedLink, failedScript, failedImg);
    try {
      act(() => {
        iconLink.dispatchEvent(new Event("error"));
        failedLink.dispatchEvent(new Event("error"));
        failedScript.dispatchEvent(new Event("error"));
        failedImg.dispatchEvent(new Event("error"));
      });
      await waitFor(() => {
        const notice = screen.getByRole("status", { name: "Shell asset notice" });
        expect(notice.textContent).not.toContain("favicon.ico");
        expect(notice.textContent).toContain("night-wire.css");
        expect(notice.textContent).toContain("extra.js");
        expect(notice.textContent).toContain("mark.svg");
      });
    } finally {
      iconLink.remove();
      failedLink.remove();
      failedScript.remove();
      failedImg.remove();
    }

    expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy();
    expect(screen.getByText("brief_0001")).toBeTruthy();
  });

  it("reports rejected document.fonts.ready without blocking the shell", async () => {
    useLastRoomMock.mockReturnValue({
      status: "loading",
      roomId: null,
      snapshot: null,
      notice: null,
    });

    const rejectedReady = Promise.reject(new Error("font subsystem unavailable"));
    rejectedReady.catch(() => {});
    Object.defineProperty(document, "fonts", {
      configurable: true,
      value: {
        forEach() {},
        ready: rejectedReady,
        addEventListener() {},
        removeEventListener() {},
      },
    });

    render(<App productName="TerminalQ" />);

    await waitFor(() => {
      const notice = screen.getByRole("status", { name: "Shell asset notice" });
      expect(notice.textContent).toContain("Spectral, Archivo, Azeret Mono");
    });
    expect(screen.getByText("Restoring your saved room…")).toBeTruthy();
  });

  it("renders server-authoritative stances, participant statuses, dissent labels, mandate fields, all book warnings, and presentation-only filtering (R014/R015)", () => {
    const multiWarningSnapshot = {
      ...snapshot,
      artifacts: snapshot.artifacts.map((artifact) =>
        artifact.kind === "book"
          ? {
              ...artifact,
              warnings: [
                "Synthetic fixture values are for demonstration only.",
                "Second server-provided book warning.",
              ],
            }
          : artifact,
      ),
    };

    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: multiWarningSnapshot,
          notice: null,
        }}
      />,
    );

    expect(screen.getByText("Synthetic demo")).toBeTruthy();
    expect(screen.getByText("3 filed · 1 dissent")).toBeTruthy();
    expect(screen.getByText("1 cited · 1 room total")).toBeTruthy();
    expect(screen.getByText("Synthetic filing pulse")).toBeTruthy();
    expect(screen.getByText("Measured watch posture")).toBeTruthy();

    // F03: server participant status and contribution stance are not overridden client-side
    const riskButton = screen.getByRole("button", { name: /Risk Desk/i });
    expect(riskButton.textContent).toContain("ready");
    expect(riskButton.textContent).not.toContain("dissent");
    const ctb3 = document.querySelector('[data-contribution-id="ctb_0003"]');
    expect(ctb3?.classList.contains("nw-dispatch-card-dissent")).toBe(false);

    // F04: verdict dissent tag renders server DissentItem.label verbatim
    expect(screen.getByText("challenge")).toBeTruthy();

    // F06: all book warnings render
    expect(screen.getByText("Synthetic fixture values are for demonstration only.")).toBeTruthy();
    expect(screen.getByText("Second server-provided book warning.")).toBeTruthy();

    // F07: mandate renders cap_status, max_weight_pct, and targets verbatim
    expect(screen.getByText("within_cap")).toBeTruthy();
    expect(screen.getByText(/20% max/)).toBeTruthy();
    expect(screen.getByText("Synthetic equity allocation")).toBeTruthy();
    expect(screen.getByText("60.0%")).toBeTruthy();
    expect(screen.getByText("On target")).toBeTruthy();

    fireEvent.click(riskButton);

    expect(riskButton.getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByText("Participant filter · Risk Desk")).toBeTruthy();
    expect(screen.getByText("3 filed · 1 dissent")).toBeTruthy();
    expect(screen.getByText("Measured watch posture")).toBeTruthy();
    expect(screen.queryByText("Synthetic filing pulse")).toBeNull();

    const shell = document.querySelector(".nw-shell");
    expect(shell).not.toBeNull();
    fireEvent.keyDown(shell!, { key: "Escape" });

    expect(riskButton.getAttribute("aria-pressed")).toBe("false");
    expect(document.querySelector(".nw-wire-filter-label")).toBeNull();
    expect(screen.getByRole("button", { name: /All dispatches/i }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByText("Synthetic filing pulse")).toBeTruthy();

    fireEvent.keyDown(shell!, { key: "/" });
    expect(document.activeElement).toBe(screen.getByLabelText("Ask the desk"));
  });

  it("distinguishes empty, unavailable, unauthorized, and error states with optional retry", () => {
    const onRetry = vi.fn();
    const { rerender } = render(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "empty", roomId: null, snapshot: null, notice: null }}
        onRetry={onRetry}
      />,
    );

    expect(screen.getByRole("heading", { name: "No saved room is selected." })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    expect(onRetry).toHaveBeenCalledTimes(1);

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "unavailable",
          roomId: null,
          snapshot: null,
          notice: "The saved room is no longer available.",
        }}
        onRetry={onRetry}
      />,
    );

    expect(screen.getByRole("heading", { name: "Saved room unavailable" })).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe("The saved room is no longer available.");
    fireEvent.click(screen.getByRole("button", { name: "Retry restore" }));
    expect(onRetry).toHaveBeenCalledTimes(2);

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "unauthorized",
          roomId: null,
          snapshot: null,
          notice: "Sign in to reopen your saved room.",
        }}
        onRetry={onRetry}
      />,
    );

    expect(screen.getByRole("heading", { name: "Session authorization required" })).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe("Sign in to reopen your saved room.");
    fireEvent.click(screen.getByRole("button", { name: "Retry restore" }));
    expect(onRetry).toHaveBeenCalledTimes(3);

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "error",
          roomId: null,
          snapshot: null,
          notice: "Check your connection and try opening the room again.",
        }}
        onRetry={onRetry}
      />,
    );

    expect(screen.getByRole("heading", { name: "Could not restore saved room" })).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe("Check your connection and try opening the room again.");
    fireEvent.click(screen.getByRole("button", { name: "Retry restore" }));
    expect(onRetry).toHaveBeenCalledTimes(4);
  });
});
