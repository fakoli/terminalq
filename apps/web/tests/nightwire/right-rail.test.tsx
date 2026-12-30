import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { components } from "../../src/api/schema";
import { AskZone } from "../../src/nightwire/AskZone";
import {
  BookPanel,
  buildBookPrefillPrompt,
  formatBookAsOfUtc,
} from "../../src/nightwire/BookPanel";
import {
  LedgerPanel,
  formatLedgerHeaderCounts,
  orderLedgerConflictFirst,
} from "../../src/nightwire/LedgerPanel";
import { MandatePanel, type MandateUpdatePatch } from "../../src/nightwire/MandatePanel";

type RoomSnapshot = components["schemas"]["RoomSnapshot"];
type MandateArtifact = components["schemas"]["MandateArtifact"];
type MandateUpdateResult = components["schemas"]["MandateUpdateResult"];
type BookArtifact = components["schemas"]["BookArtifact"];
type LedgerArtifact = components["schemas"]["LedgerArtifact"];
type Problem = components["schemas"]["Problem"];

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const SIDE_RAIL_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/side-rail.css");
const SNAPSHOT_FIXTURE_PATH = resolve(REPO_ROOT, "contracts/examples/night-wire-snapshot.json");
const MANDATE_UPDATE_FIXTURE_PATH = resolve(REPO_ROOT, "contracts/examples/mandate-update.json");

const SNAPSHOT_FIXTURE = JSON.parse(readFileSync(SNAPSHOT_FIXTURE_PATH, "utf8")) as RoomSnapshot;
const MANDATE_UPDATE_FIXTURE = JSON.parse(
  readFileSync(MANDATE_UPDATE_FIXTURE_PATH, "utf8"),
) as MandateUpdateResult;

const BASE_MANDATE = SNAPSHOT_FIXTURE.artifacts.find(
  (artifact): artifact is MandateArtifact => artifact.kind === "mandate",
)!;

const BASE_BOOK = SNAPSHOT_FIXTURE.artifacts.find(
  (artifact): artifact is BookArtifact => artifact.kind === "book",
)!;

const BASE_LEDGER = SNAPSHOT_FIXTURE.artifacts.find(
  (artifact): artifact is LedgerArtifact => artifact.kind === "ledger",
)!;

const VALIDATION_PROBLEM: Problem = {
  type: "https://terminalq.local/problems/validation-error",
  title: "Validation failed",
  status: 400,
  detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
  code: "validation_error",
  instance: "/api/v1/rooms/room_night_wire/mandate",
  errors: [
    {
      field: "risk_band",
      code: "invalid_option",
      message: "risk_band must be a server-declared option",
    },
  ],
};

const CONFLICT_PROBLEM: Problem = {
  type: "https://terminalq.local/problems/mandate-conflict",
  title: "Conflict",
  status: 409,
  detail: "The mandate update could not be accepted because of a conflict.",
  code: "stale_revision",
  instance: "/api/v1/rooms/room_night_wire/mandate",
};

function mockReducedMotion(reduced: boolean) {
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    configurable: true,
    value: vi.fn().mockImplementation((query: string) => ({
      matches: query === "(prefers-reduced-motion: reduce)" ? reduced : false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  });
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  delete (window as { matchMedia?: unknown }).matchMedia;
});

describe("Night Wire Right Rail CSS & architectural invariants (R011 / R015 / D009)", () => {
  it("enforces quiet fields, tabular numbers, semantic colors and flat surfaces", () => {
    const css = readFileSync(SIDE_RAIL_CSS_PATH, "utf8");

    expect(css).not.toMatch(/box-shadow|text-shadow|drop-shadow/i);
    expect(css).not.toMatch(/(?:linear|radial|conic)-gradient\s*\(/i);
    expect(css).not.toMatch(/backdrop-filter/i);
    expect(css).not.toMatch(/https?:\/\//i);

    expect(css).toContain("border-radius: 6px;");
    expect(css).toContain("font-variant-numeric: tabular-nums;");
    expect(css).toContain("animation: nightwire-flash 600ms ease-out;");
    expect(css).toContain(".nightwire-book-flag.is-warn { color: var(--nw-dissent-red); }");
    expect(css).toContain(".nightwire-book-flag.is-ok { color: var(--nw-positive-green); }");
    expect(css).toContain(".nightwire-ledger-tag.is-ok svg { color: var(--nw-positive-green); }");
    expect(css).toContain(".nightwire-ledger-tag:is(.is-flag, .is-warn)");
  });

  it.each(["loading", "empty", "populated"])("names each %s region directly from its visible heading", (state) => {
    const loading = state === "loading";
    const populated = state === "populated";
    render(
      <>
        <MandatePanel mandate={populated ? BASE_MANDATE : null} isLoading={loading} />
        <BookPanel book={populated ? BASE_BOOK : null} isLoading={loading} />
        <LedgerPanel ledger={populated ? BASE_LEDGER : null} isLoading={loading} />
      </>,
    );

    for (const name of ["Mandate", "Portfolio", "Sources"]) {
      const region = screen.getByRole("region", { name });
      const heading = within(region).getByRole("heading", { level: 2, name });
      expect(region.getAttribute("aria-label")).toBe(heading.textContent);
      expect(region.hasAttribute("aria-labelledby")).toBe(false);
    }
  });

  it("never calls fetch or EventSource from any Right Rail component", () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const eventSourceSpy = vi.fn();
    vi.stubGlobal("EventSource", eventSourceSpy);

    for (const relPath of [
      "src/nightwire/MandatePanel.tsx",
      "src/nightwire/BookPanel.tsx",
      "src/nightwire/LedgerPanel.tsx",
    ]) {
      const source = readFileSync(resolve(WEB_ROOT, relPath), "utf8");
      expect(source).not.toMatch(/\bfetch\s*\(|\bnew\s+EventSource\b/);
    }

    render(
      <aside className="nightwire-side" aria-label="Mandate, book and ledger">
        <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={vi.fn()} />
        <BookPanel book={BASE_BOOK} onSelectSymbol={vi.fn()} />
        <LedgerPanel ledger={BASE_LEDGER} />
      </aside>,
    );

    expect(fetchSpy).not.toHaveBeenCalled();
    expect(eventSourceSpy).not.toHaveBeenCalled();
  });
});

describe("MandatePanel (R015 / AC 1)", () => {
  it("renders RISK BAND, HORIZON, and COVERAGE options exclusively from MandateArtifact.options with verbatim summary", () => {
    const customMandate: MandateArtifact = {
      ...BASE_MANDATE,
      risk_band: "custom_core",
      horizon: "7y",
      coverage: "eu_only",
      summary: "Custom Core · 12.5% cap · 7Y · EU",
      options: {
        risk_bands: [
          { value: "custom_core", label: "Custom Core", short: "CC", cap_pct: 12.5 },
          { value: "custom_growth", label: "Custom Growth", short: "CG", cap_pct: 18 },
        ],
        horizons: [
          { value: "3y", label: "3 years", short: "3Y" },
          { value: "7y", label: "7 years", short: "7Y" },
        ],
        coverages: [
          { value: "eu_only", label: "Europe only", short: "EU" },
          { value: "apac", label: "APAC", short: "APAC" },
        ],
      },
    };

    render(<MandatePanel mandate={customMandate} onUpdateMandate={vi.fn()} />);

    expect(screen.getByRole("heading", { level: 2, name: "Mandate" })).toBeTruthy();
    expect(screen.getByText("Custom Core · 12.5%")).toBeTruthy();
    expect(screen.getByText("Changes request a new brief.")).toBeTruthy();
    expect(screen.getByText("Custom Core · 12.5% cap · 7Y · EU")).toBeTruthy();

    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    const horizonSelect = screen.getByLabelText("Horizon") as HTMLSelectElement;
    const coverageSelect = screen.getByLabelText("Coverage") as HTMLSelectElement;

    expect(Array.from(riskSelect.options).map((o) => [o.value, o.textContent])).toEqual([
      ["custom_core", "Custom Core · 12.5%"],
      ["custom_growth", "Custom Growth · 18%"],
    ]);
    expect(Array.from(horizonSelect.options).map((o) => [o.value, o.textContent])).toEqual([
      ["3y", "3 years"],
      ["7y", "7 years"],
    ]);
    expect(Array.from(coverageSelect.options).map((o) => [o.value, o.textContent])).toEqual([
      ["eu_only", "Europe only"],
      ["apac", "APAC"],
    ]);

    expect(riskSelect.value).toBe("custom_core");
    expect(horizonSelect.value).toBe("7y");
    expect(coverageSelect.value).toBe("eu_only");
  });

  it("allows selecting option index 0 via a disabled placeholder when optional horizon or coverage is absent", () => {
    const onUpdateMandate = vi.fn();
    const unsetHorizonMandate: MandateArtifact = {
      ...BASE_MANDATE,
      horizon: undefined,
      coverage: undefined,
    };

    render(<MandatePanel mandate={unsetHorizonMandate} onUpdateMandate={onUpdateMandate} />);

    const horizonSelect = screen.getByLabelText("Horizon") as HTMLSelectElement;
    expect(horizonSelect.value).toBe("");
    expect(horizonSelect.options[0]?.disabled).toBe(true);
    expect(horizonSelect.options[0]?.value).toBe("");
    expect(horizonSelect.options[1]?.value).toBe("5y");

    fireEvent.change(horizonSelect, { target: { value: "5y" } });
    expect(onUpdateMandate).toHaveBeenCalledWith({ horizon: "5y" });
  });

  it("disables selects during in-flight PATCH, invokes onUpdateMandate with changed field only, flashes summary amber on success, and restores focus", async () => {
    vi.useFakeTimers();
    mockReducedMotion(false);

    let resolvePatch!: () => void;
    const patches: MandateUpdatePatch[] = [];

    function Harness() {
      const [mandate, setMandate] = useState<MandateArtifact>(BASE_MANDATE);
      const handleUpdate = (patch: MandateUpdatePatch) => {
        patches.push(patch);
        return new Promise<void>((resolve) => {
          resolvePatch = () => {
            setMandate(MANDATE_UPDATE_FIXTURE.mandate);
            resolve();
          };
        });
      };
      return <MandatePanel mandate={mandate} onUpdateMandate={handleUpdate} />;
    }

    const { container } = render(<Harness />);

    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    const horizonSelect = screen.getByLabelText("Horizon") as HTMLSelectElement;
    const coverageSelect = screen.getByLabelText("Coverage") as HTMLSelectElement;

    // No flash on initial mount.
    expect(container.querySelector(".nightwire-mandate-status.is-flash")).toBeNull();
    const busyNotice = container.querySelector('.nightwire-mandate-status-wrap [aria-live="polite"]');
    expect(busyNotice?.textContent).toBe("");

    riskSelect.focus();
    fireEvent.change(riskSelect, { target: { value: "conservative" } });

    expect(patches).toEqual([{ risk_band: "conservative" }]);
    expect(riskSelect.disabled).toBe(true);
    expect(horizonSelect.disabled).toBe(true);
    expect(coverageSelect.disabled).toBe(true);
    expect(riskSelect.getAttribute("aria-busy")).toBe("true");
    expect(screen.getByText("Updating mandate…")).toBe(busyNotice);

    await act(async () => {
      resolvePatch();
      await Promise.resolve();
    });

    expect(riskSelect.disabled).toBe(false);
    expect(riskSelect.value).toBe("conservative");
    expect(busyNotice?.textContent).toBe("");
    expect(document.activeElement).toBe(riskSelect);
    expect(screen.getByText("Conservative · 10%")).toBeTruthy();
    expect(screen.getByText("Conservative · 10% cap · 10Y · US+DM")).toBeTruthy();

    const statusEl = container.querySelector(".nightwire-mandate-status");
    expect(statusEl?.classList.contains("is-flash")).toBe(true);

    // Flash clears after 700ms.
    act(() => {
      vi.advanceTimersByTime(700);
    });
    expect(container.querySelector(".nightwire-mandate-status")?.classList.contains("is-flash")).toBe(
      false,
    );
  });

  it("keeps pendingSelection stable while external isUpdating is true for void-returning handlers", () => {
    function SyncParentHarness() {
      const [isUpdating, setIsUpdating] = useState(false);
      const [mandate, setMandate] = useState<MandateArtifact>(BASE_MANDATE);

      const handleUpdate = (_patch: MandateUpdatePatch): void => {
        setIsUpdating(true);
      };

      return (
        <>
          <MandatePanel
            mandate={mandate}
            isUpdating={isUpdating}
            onUpdateMandate={handleUpdate}
          />
          <button
            type="button"
            onClick={() => {
              setMandate(MANDATE_UPDATE_FIXTURE.mandate);
              setIsUpdating(false);
            }}
          >
            finish
          </button>
        </>
      );
    }

    render(<SyncParentHarness />);

    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    fireEvent.change(riskSelect, { target: { value: "conservative" } });

    expect(riskSelect.disabled).toBe(true);
    expect(riskSelect.value).toBe("conservative");

    fireEvent.click(screen.getByRole("button", { name: "finish" }));
    expect(riskSelect.disabled).toBe(false);
    expect(riskSelect.value).toBe("conservative");
  });

  it("suppresses the summary amber flash when prefers-reduced-motion is active", () => {
    mockReducedMotion(true);

    const { container, rerender } = render(
      <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={vi.fn()} />,
    );

    rerender(
      <MandatePanel mandate={MANDATE_UPDATE_FIXTURE.mandate} onUpdateMandate={vi.fn()} />,
    );

    const statusEl = container.querySelector(".nightwire-mandate-status");
    expect(statusEl?.textContent).toBe("Conservative · 10% cap · 10Y · US+DM");
    expect(statusEl?.classList.contains("is-flash")).toBe(false);
  });

  it("ignores stale PATCH settlements and suppresses flash across room switches", async () => {
    mockReducedMotion(false);

    let rejectRoom1!: (err: unknown) => void;
    const onUpdateMandate = vi.fn(
      () =>
        new Promise<void>((_resolve, reject) => {
          rejectRoom1 = reject;
        }),
    );

    const room2Mandate: MandateArtifact = {
      ...MANDATE_UPDATE_FIXTURE.mandate,
      room_id: "room_other_desk",
      artifact_id: "mandate_other_0001",
      summary: "Conservative · 10% cap · 5Y · US",
    };

    const { container, rerender } = render(
      <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={onUpdateMandate} />,
    );

    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    riskSelect.focus();
    fireEvent.change(riskSelect, { target: { value: "active" } });
    expect(riskSelect.disabled).toBe(true);

    // Navigate to a different room while Room 1's PATCH is still in flight.
    rerender(<MandatePanel mandate={room2Mandate} onUpdateMandate={onUpdateMandate} />);

    expect(riskSelect.disabled).toBe(false);
    expect(riskSelect.value).toBe("conservative");
    expect(container.querySelector(".nightwire-mandate-status.is-flash")).toBeNull();

    // Room 1's stale rejection must not bleed an error or steal focus into Room 2.
    await act(async () => {
      rejectRoom1(CONFLICT_PROBLEM);
      await Promise.resolve();
    });

    expect(screen.queryByRole("alert")).toBeNull();
    expect(riskSelect.disabled).toBe(false);
    expect(riskSelect.value).toBe("conservative");
  });

  it("reverts the select, renders the inline RFC 9457 Problem, and preserves keyboard focus on PATCH error", async () => {
    let rejectPatch!: (err: unknown) => void;
    const onUpdateMandate = vi.fn(
      () =>
        new Promise<void>((_resolve, reject) => {
          rejectPatch = reject;
        }),
    );

    const { container } = render(
      <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={onUpdateMandate} />,
    );

    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    riskSelect.focus();
    expect(document.activeElement).toBe(riskSelect);

    fireEvent.change(riskSelect, { target: { value: "active" } });

    expect(riskSelect.disabled).toBe(true);
    expect(riskSelect.value).toBe("active");

    await act(async () => {
      rejectPatch({ problem: VALIDATION_PROBLEM });
      await Promise.resolve();
    });

    await waitFor(() => {
      expect(riskSelect.disabled).toBe(false);
    });

    // Reverted to server-authoritative value.
    expect(riskSelect.value).toBe("balanced");
    // Keyboard focus preserved on the select.
    expect(document.activeElement).toBe(riskSelect);
    // Inline RFC 9457 Problem displayed with role="alert" and field errors.
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain(VALIDATION_PROBLEM.title);
    expect(alert.textContent).toContain(VALIDATION_PROBLEM.detail);
    expect(alert.textContent).toContain("risk_band: risk_band must be a server-declared option");
    expect(riskSelect.getAttribute("aria-invalid")).toBe("true");
    expect(riskSelect.getAttribute("aria-describedby")).toBe(alert.id);
    // No amber flash on error.
    expect(container.querySelector(".nightwire-mandate-status.is-flash")).toBeNull();
  });

  it("handles malformed error payloads without crashing and clears local errors when parent error prop resets", async () => {
    const malformedPayload = {
      type: "https://terminalq.local/problems/bad",
      title: "Bad payload",
      status: 400,
      detail: "Malformed errors field",
      code: "validation_error",
      instance: "/api/v1/rooms/room_night_wire/mandate",
      errors: "not-an-array",
    };

    const onUpdateMandate = vi.fn(() => Promise.reject(malformedPayload));

    const { rerender } = render(
      <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={onUpdateMandate} error={null} />,
    );

    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    fireEvent.change(riskSelect, { target: { value: "active" } });

    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toContain("Mandate update failed");
    });
    expect(riskSelect.value).toBe("balanced");
    expect(riskSelect.getAttribute("aria-invalid")).toBe("true");

    // Parent replacing local risk_band failure with an unrelated non-null error must clear aria-invalid on risk_band.
    rerender(
      <MandatePanel
        mandate={BASE_MANDATE}
        onUpdateMandate={onUpdateMandate}
        error={CONFLICT_PROBLEM}
      />,
    );
    expect(screen.getByRole("alert").textContent).toContain(CONFLICT_PROBLEM.detail);
    expect(riskSelect.getAttribute("aria-invalid")).toBeNull();

    // Parent clearing its error prop must not resurrect stale local errors.
    rerender(
      <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={onUpdateMandate} error={null} />,
    );
    expect(screen.queryByRole("alert")).toBeNull();

    // Explicit { ok: false, problem } outcome with malformed problem must still surface a fallback alert (never fail silently).
    const onMalformedOutcome = vi.fn(
      () =>
        Promise.resolve({
          ok: false as const,
          problem: malformedPayload as unknown as Problem,
        }),
    );
    rerender(
      <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={onMalformedOutcome} error={null} />,
    );
    fireEvent.change(riskSelect, { target: { value: "conservative" } });
    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toContain("Mandate update failed");
    });
    expect(riskSelect.value).toBe("balanced");
  });

  it("also reverts and preserves focus on HTTP 409 MandateConflictProblem and renders loading/empty states", async () => {
    const onUpdateMandate = vi.fn(() => Promise.reject(CONFLICT_PROBLEM));
    const onRetry = vi.fn();

    const { rerender } = render(
      <MandatePanel mandate={BASE_MANDATE} onUpdateMandate={onUpdateMandate} />,
    );

    const horizonSelect = screen.getByLabelText("Horizon") as HTMLSelectElement;
    horizonSelect.focus();
    fireEvent.change(horizonSelect, { target: { value: "5y" } });

    await waitFor(() => {
      expect(horizonSelect.disabled).toBe(false);
      expect(screen.getByRole("alert").textContent).toContain(CONFLICT_PROBLEM.detail);
    });

    expect(horizonSelect.value).toBe("10y");
    expect(document.activeElement).toBe(horizonSelect);

    rerender(<MandatePanel mandate={null} isLoading />);
    expect(document.querySelector(".nightwire-side-skeleton")).not.toBeNull();

    rerender(<MandatePanel mandate={null} error={CONFLICT_PROBLEM} onRetry={onRetry} />);
    expect(screen.getByRole("status").textContent).toContain(CONFLICT_PROBLEM.detail);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledTimes(1);

    rerender(<MandatePanel mandate={null} />);
    expect(screen.getByText("Mandate not configured.")).toBeTruthy();
  });
});

describe("BookPanel (R015 / AC 2)", () => {
  it("renders Portfolio header, native semantic table rows with focusable symbol buttons, green positive, red negative, em-dash nulls, red/green cap flag, and verbatim target_mix_display", () => {
    const { rerender } = render(<BookPanel book={BASE_BOOK} onSelectSymbol={vi.fn()} />);

    expect(screen.getByRole("heading", { level: 2, name: "Portfolio" })).toBeTruthy();
    const asOfTime = screen.getByText("22 Dec");
    expect(asOfTime.tagName).toBe("TIME");
    expect(asOfTime.parentElement?.querySelector("strong")?.textContent).toBe("$121,890.05");

    const table = screen.getByRole("table", { name: "Holdings" });
    const headers = within(table).getAllByRole("columnheader");
    expect(headers.map((h) => h.textContent)).toEqual(["Symbol", "Weight", "Last", "Change"]);

    // Native table row semantics preserved: 1 header row + 7 data rows.
    const rows = within(table).getAllByRole("row");
    expect(rows).toHaveLength(8);

    // AAPL: positive green change + semantic native <button> inside symbol cell
    const aaplBtn = screen.getByRole("button", { name: "Brief the desk on AAPL" });
    expect(aaplBtn.tagName).toBe("BUTTON");
    const aaplRow = aaplBtn.closest("tr")!;
    expect(aaplRow.getAttribute("role")).toBeNull();
    const aaplCells = within(aaplRow).getAllByRole("cell");
    expect(aaplCells.map((c) => c.textContent)).toEqual(["AAPL", "22.1%", "224.18", "+0.84"]);
    expect(aaplCells[3]?.classList.contains("nightwire-book-up")).toBe(true);

    // MSFT: negative red change
    const msftRow = screen.getByRole("button", { name: "Brief the desk on MSFT" }).closest("tr")!;
    const msftCells = within(msftRow).getAllByRole("cell");
    expect(msftCells.map((c) => c.textContent)).toEqual(["MSFT", "14.9%", "412.55", "−0.42"]);
    expect(msftCells[3]?.classList.contains("nightwire-book-down")).toBe(true);

    // CASH: null last_price & change_pct -> em-dash with neutral tone
    const cashRow = screen.getByRole("button", { name: "Brief the desk on CASH" }).closest("tr")!;
    const cashCells = within(cashRow).getAllByRole("cell");
    expect(cashCells.map((c) => c.textContent)).toEqual(["CASH", "1.6%", "—", "—"]);
    expect(cashCells[3]?.classList.contains("nightwire-book-up")).toBe(false);
    expect(cashCells[3]?.classList.contains("nightwire-book-down")).toBe(false);

    // Cap flag: amber warn for status="over"
    const overFlag = screen.getByText("AAPL 22.1% — 7.1 pts over the 15% single-name cap");
    expect(overFlag.classList.contains("nightwire-book-flag")).toBe(true);
    expect(overFlag.classList.contains("is-warn")).toBe(true);
    expect(overFlag.getAttribute("data-cap-status")).toBe("over");

    // Verbatim target mix
    expect(screen.getByText("Target 84% eq · 15% FI · 1% cash")).toBeTruthy();

    // Missing-quote equity with undefined last_display/change_display + status="inside" green cap flag
    const insideBook: BookArtifact = {
      ...BASE_BOOK,
      positions: [
        {
          ...BASE_BOOK.positions[0]!,
          position_id: "pos_missing_quote",
          symbol: "ACME",
          last_price: null,
          last_display: undefined,
          change_pct: null,
          change_display: undefined,
        },
        {
          ...BASE_BOOK.positions[1]!,
          position_id: "pos_flat",
          symbol: "FLAT",
          change_pct: 0,
          change_display: "0.00%",
        },
      ],
      cap_status: {
        status: "inside",
        text: "AAPL 22.1% — inside the 22% single-name cap",
        symbol: "AAPL",
        weight_pct: 22.1,
        cap_pct: 22.0,
        over_pts: 0,
      },
      warnings: ["ACME quote unavailable at close."],
    };

    rerender(<BookPanel book={insideBook} onSelectSymbol={vi.fn()} />);

    const acmeRow = screen.getByRole("button", { name: "Brief the desk on ACME" }).closest("tr")!;
    const acmeCells = within(acmeRow).getAllByRole("cell");
    expect(acmeCells.map((c) => c.textContent)).toEqual(["ACME", "22.1%", "—", "—"]);

    const flatRow = screen.getByRole("button", { name: "Brief the desk on FLAT" }).closest("tr")!;
    const flatCells = within(flatRow).getAllByRole("cell");
    expect(flatCells[3]?.textContent).toBe("0.00%");
    expect(flatCells[3]?.classList.contains("nightwire-book-up")).toBe(false);
    expect(flatCells[3]?.classList.contains("nightwire-book-down")).toBe(false);

    const insideFlag = screen.getByText("AAPL 22.1% — inside the 22% single-name cap");
    expect(insideFlag.classList.contains("is-ok")).toBe(true);
    expect(insideFlag.getAttribute("data-cap-status")).toBe("inside");
    expect(screen.getByText("ACME quote unavailable at close.")).toBeTruthy();
  });

  it("populates AskZone input with 'Brief the desk on {SYMBOL}.' and focuses it on symbol button activation and row click delegation without double-firing or auto-submitting", () => {
    const onSubmit = vi.fn();
    const onSelectSpy = vi.fn();

    function BookAskHarness() {
      const [draft, setDraft] = useState("");
      const askInputRef = useRef<HTMLInputElement | null>(null);

      const handleSelectSymbol = (prompt: string, symbol: string) => {
        onSelectSpy(prompt, symbol);
        setDraft(prompt);
        askInputRef.current?.focus();
      };

      return (
        <>
          <BookPanel book={BASE_BOOK} onSelectSymbol={handleSelectSymbol} />
          <AskZone
            value={draft}
            onValueChange={setDraft}
            inputRef={askInputRef}
            onSubmit={onSubmit}
          />
        </>
      );
    }

    render(<BookAskHarness />);

    const askInput = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    const aaplBtn = screen.getByRole("button", { name: "Brief the desk on AAPL" });
    const nvdaRow = screen.getByRole("button", { name: "Brief the desk on NVDA" }).closest("tr")!;

    // Direct button click: fires exactly once (row delegation does not double-fire)
    fireEvent.click(aaplBtn);
    expect(askInput.value).toBe("Brief the desk on AAPL.");
    expect(document.activeElement).toBe(askInput);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(onSelectSpy).toHaveBeenCalledTimes(1);

    // Row click delegation on non-button cell (e.g. weight cell)
    const nvdaWeightCell = within(nvdaRow).getByText("8.0%");
    fireEvent.click(nvdaWeightCell);
    expect(askInput.value).toBe("Brief the desk on NVDA.");
    expect(document.activeElement).toBe(askInput);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(onSelectSpy).toHaveBeenCalledTimes(2);

    expect(buildBookPrefillPrompt("VTI")).toBe("Brief the desk on VTI.");
  });

  it("validates UTC as_of dates strictly and renders loading, RFC 9457 error.title, and empty states cleanly", () => {
    expect(formatBookAsOfUtc("2026-12-22T21:59:00Z")).toBe("22 Dec");
    expect(formatBookAsOfUtc("2026-12-22T23:30:00-02:00")).toBe("23 Dec");
    expect(formatBookAsOfUtc("2026-02-30T12:00:00Z")).toBeNull();
    expect(formatBookAsOfUtc("not-a-date")).toBeNull();

    const onRetry = vi.fn();
    const { rerender } = render(<BookPanel book={null} isLoading />);
    expect(document.querySelector(".nightwire-side-skeleton")).not.toBeNull();

    rerender(<BookPanel book={null} error={CONFLICT_PROBLEM} onRetry={onRetry} />);
    expect(screen.getByRole("status").textContent).toContain(CONFLICT_PROBLEM.title);
    expect(screen.getByRole("status").textContent).toContain(CONFLICT_PROBLEM.detail);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledTimes(1);

    rerender(<BookPanel book={null} />);
    expect(screen.getByText("No holdings recorded.")).toBeTruthy();
  });
});

describe("LedgerPanel (R015 / AC 3 / D005)", () => {
  it("renders pluralized header counts, conflict-first top 3 rows with ok/flag/warn tags, expandable toggle with aria-expanded, and verbatim note footer", () => {
    expect(formatLedgerHeaderCounts(12, 1)).toBe("12 sources · 1 conflict");
    expect(formatLedgerHeaderCounts(12, 0)).toBe("12 sources · 0 conflicts");
    expect(formatLedgerHeaderCounts(1, 2)).toBe("1 source · 2 conflicts");
    expect(formatLedgerHeaderCounts(1, 1)).toBe("1 source · 1 conflict");

    const ledgerWithWarn: LedgerArtifact = {
      ...BASE_LEDGER,
      source_count: 12,
      conflict_count: 1,
      provenance_entries: [
        BASE_LEDGER.provenance_entries![0]!,
        BASE_LEDGER.provenance_entries![1]!,
        {
          entry_id: "prov_fred_warn",
          tag: "FRED",
          text: "DGS10 · 2 estimates >30d",
          status: "warn",
        },
        BASE_LEDGER.provenance_entries![3]!,
      ],
    };

    render(<LedgerPanel ledger={ledgerWithWarn} />);

    expect(screen.getByRole("heading", { level: 2, name: "Sources" })).toBeTruthy();
    expect(screen.getByText("12 sources · 1 conflict")).toBeTruthy();

    const list = screen.getByRole("list");
    const initialRows = within(list).getAllByRole("listitem");
    expect(initialRows).toHaveLength(3);

    // Top 3 rows contain ok (green), flag (red), warning (red)
    const okTag = within(initialRows[0]!).getByText("LOCAL");
    expect(okTag.classList.contains("is-ok")).toBe(true);
    expect(within(initialRows[0]!).getByText("positions · 22 Dec close")).toBeTruthy();

    const flagTag = within(initialRows[1]!).getByText("FINNHUB");
    expect(flagTag.classList.contains("is-flag")).toBe(true);
    expect(within(initialRows[1]!).getByText("EPS differs $0.04")).toBeTruthy();

    const warnTag = within(initialRows[2]!).getByText("FRED");
    expect(warnTag.classList.contains("is-warn")).toBe(true);
    expect(within(initialRows[2]!).getByText("DGS10 · 2 estimates >30d")).toBeTruthy();

    // 4th row hidden until toggled
    expect(screen.queryByText("10-K FY2025 · filing 0000320193")).toBeNull();

    const toggle = screen.getByRole("button", { name: "Show full ledger" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.getAttribute("aria-controls")).toBe(list.id);

    // Expand
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(toggle.textContent?.trim()).toBe("Collapse ledger");
    expect(within(list).getAllByRole("listitem")).toHaveLength(4);
    expect(screen.getByText("10-K FY2025 · filing 0000320193")).toBeTruthy();

    // Collapse
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.textContent?.trim()).toBe("Show full ledger");
    expect(within(list).getAllByRole("listitem")).toHaveLength(3);
    expect(screen.queryByText("10-K FY2025 · filing 0000320193")).toBeNull();

    // Verbatim note closes the rail
    expect(screen.getByText("Synthetic demo · not advice.")).toBeTruthy();
  });

  it("defensively promotes late status='flag' conflict entries into the first 3 visible rows and resets expansion on thread switch", () => {
    const outOfOrderLedger: LedgerArtifact = {
      ...BASE_LEDGER,
      artifact_id: "ledger_thread_a",
      source_count: 5,
      conflict_count: 2,
      provenance_entries: [
        { entry_id: "p1", tag: "LOCAL", text: "positions", status: "ok" },
        { entry_id: "p2", tag: "SEC", text: "10-K FY2025", status: "ok" },
        { entry_id: "p3", tag: "FRED", text: "DGS10", status: "ok" },
        { entry_id: "p4", tag: "FINNHUB", text: "EPS conflict #1", status: "flag" },
        { entry_id: "p5", tag: "YAHOO", text: "Quote conflict #2", status: "flag" },
      ],
    };

    const ordered = orderLedgerConflictFirst(outOfOrderLedger.provenance_entries!);
    expect(ordered.slice(0, 3).filter((e) => e.status === "flag")).toHaveLength(2);

    const { rerender } = render(<LedgerPanel ledger={outOfOrderLedger} />);
    expect(screen.getByText("5 sources · 2 conflicts")).toBeTruthy();

    const rows = within(screen.getByRole("list")).getAllByRole("listitem");
    expect(rows).toHaveLength(3);
    expect(screen.getByText("EPS conflict #1")).toBeTruthy();
    expect(screen.getByText("Quote conflict #2")).toBeTruthy();

    // Expand then switch artifact_id -> resets to collapsed
    fireEvent.click(screen.getByRole("button", { name: "Show full ledger" }));
    expect(within(screen.getByRole("list")).getAllByRole("listitem")).toHaveLength(5);

    rerender(
      <LedgerPanel
        ledger={{
          ...outOfOrderLedger,
          artifact_id: "ledger_thread_b",
        }}
      />,
    );
    expect(within(screen.getByRole("list")).getAllByRole("listitem")).toHaveLength(3);
    expect(
      screen.getByRole("button", { name: "Show full ledger" }).getAttribute("aria-expanded"),
    ).toBe("false");
  });

  it("omits toggle when <= 3 rows and handles pending, loading, error, and empty states", () => {
    const shortLedger: LedgerArtifact = {
      ...BASE_LEDGER,
      source_count: 3,
      conflict_count: 0,
      provenance_entries: BASE_LEDGER.provenance_entries!.slice(0, 2),
    };

    const onRetry = vi.fn();
    const { rerender } = render(<LedgerPanel ledger={shortLedger} />);
    expect(screen.getByText("3 sources · 0 conflicts")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /ledger/i })).toBeNull();

    rerender(<LedgerPanel ledger={null} isPending />);
    expect(screen.getByText("Waiting for sources…")).toBeTruthy();

    rerender(<LedgerPanel ledger={null} isLoading />);
    expect(document.querySelector(".nightwire-side-skeleton")).not.toBeNull();

    rerender(<LedgerPanel ledger={null} error={CONFLICT_PROBLEM} onRetry={onRetry} />);
    expect(screen.getByRole("status").textContent).toContain(CONFLICT_PROBLEM.detail);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledTimes(1);

    rerender(<LedgerPanel ledger={null} error={{ ...CONFLICT_PROBLEM, title: "" }} />);
    expect(screen.getByRole("status").textContent).toContain("Ledger unavailable");

    rerender(
      <LedgerPanel
        ledger={{
          ...BASE_LEDGER,
          provenance_entries: [],
        }}
      />,
    );
    expect(screen.getByText("No sources recorded.")).toBeTruthy();
  });
});
