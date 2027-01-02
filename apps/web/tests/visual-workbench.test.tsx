import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MarketChartButton } from "../src/components/MarketChart";
import type { MarketCompareResponse, YieldCurveResponse } from "../src/api/visualWorkbench";

const COMPARE_FIXTURE: MarketCompareResponse = {
  mode: "synthetic",
  symbols: ["NVDA", "AMD"],
  range: "3mo",
  base_index: 100,
  aligned_sessions: ["2026-12-28", "2026-12-29", "2026-12-30", "2026-12-31"],
  omitted_sessions_count: 1,
  series: [
    {
      symbol: "NVDA",
      name: "NVIDIA Corp.",
      currency: "USD",
      points: [
        { date: "2026-12-28", normalized_index: 100, close: "134.00" },
        { date: "2026-12-29", normalized_index: 101.49, close: "136.00" },
        { date: "2026-12-30", normalized_index: 102.24, close: "137.00" },
        { date: "2026-12-31", normalized_index: 102.99, close: "138.00" },
      ],
      return_pct: 2.99,
      return_display: "+2.99%",
      status: "ok",
    },
    {
      symbol: "AMD",
      name: "Advanced Micro Devices Inc.",
      currency: "USD",
      points: [
        { date: "2026-12-28", normalized_index: 100, close: "120.00" },
        { date: "2026-12-29", normalized_index: 99.17, close: "119.00" },
        { date: "2026-12-30", normalized_index: 100.83, close: "121.00" },
        { date: "2026-12-31", normalized_index: 101.67, close: "122.00" },
      ],
      return_pct: 1.67,
      return_display: "+1.67%",
      status: "ok",
    },
  ],
  risk_summary: {
    status: "ok",
    benchmark_symbol: null,
    risk_free_rate_pct: 4.25,
    metrics: [
      {
        symbol: "NVDA",
        annualized_volatility_pct: 12.4,
        annualized_volatility_display: "12.40%",
        max_drawdown_pct: 0,
        max_drawdown_display: "0.00%",
        sharpe_ratio: null,
        sortino_ratio: null,
        beta_vs_benchmark: null,
        observations: 4,
        status: "insufficient_data",
      },
      {
        symbol: "AMD",
        annualized_volatility_pct: 19.8,
        annualized_volatility_display: "19.80%",
        max_drawdown_pct: -0.83,
        max_drawdown_display: "-0.83%",
        sharpe_ratio: null,
        sortino_ratio: null,
        beta_vs_benchmark: null,
        observations: 4,
        status: "insufficient_data",
      },
    ],
    correlation_matrix: [
      { row_symbol: "NVDA", col_symbol: "AMD", correlation: -0.15, correlation_display: "-0.15", status: "ok" },
    ],
  },
  formula_id: "tq.compare.base100.v1",
  currency: "USD",
  price_return_disclaimer:
    "Price-return comparison excludes dividends and splits not reflected in adjusted closes. Aligned strictly on intersecting sessions.",
  source_attributions: [
    {
      provider_id: "market_quotes",
      license_class: "open_reference",
      redistribution_allowed: true,
      attribution_text: "Synthetic fixture tape for offline reproducible comparison.",
      source_url: "https://example.test/synthetic/market-compare",
      observed_at: "2026-12-31T22:00:00Z",
    },
  ],
  as_of: "2026-12-31T22:00:00Z",
};

const YIELD_CURVE_FIXTURE: YieldCurveResponse = {
  mode: "synthetic",
  as_of: "2026-12-31T22:00:00Z",
  nominal_today: {
    label: "Today",
    as_of_date: "2026-12-31",
    tenors: [
      { tenor_label: "2Y", maturity_months: 24, yield_pct: 4.24, yield_display: "4.24%", status: "ok" },
      { tenor_label: "5Y", maturity_months: 60, yield_pct: 4.38, yield_display: "4.38%", status: "ok" },
      { tenor_label: "10Y", maturity_months: 120, yield_pct: 4.57, yield_display: "4.57%", status: "ok" },
    ],
  },
  nominal_1m_ago: {
    label: "1M Ago",
    as_of_date: "2026-11-30",
    tenors: [
      { tenor_label: "2Y", maturity_months: 24, yield_pct: 4.18, yield_display: "4.18%", status: "ok" },
      { tenor_label: "5Y", maturity_months: 60, yield_pct: 4.29, yield_display: "4.29%", status: "ok" },
      { tenor_label: "10Y", maturity_months: 120, yield_pct: 4.42, yield_display: "4.42%", status: "ok" },
    ],
  },
  nominal_1y_ago: {
    label: "1Y Ago",
    as_of_date: "2025-12-31",
    tenors: [
      { tenor_label: "2Y", maturity_months: 24, yield_pct: 4.25, yield_display: "4.25%", status: "ok" },
      { tenor_label: "5Y", maturity_months: 60, yield_pct: 4.02, yield_display: "4.02%", status: "ok" },
      { tenor_label: "10Y", maturity_months: 120, yield_pct: 3.98, yield_display: "3.98%", status: "ok" },
    ],
  },
  tips_real: {
    label: "TIPS Real",
    as_of_date: "2026-12-31",
    tenors: [
      { tenor_label: "5Y", maturity_months: 60, yield_pct: 2.04, yield_display: "2.04%", status: "ok" },
      { tenor_label: "10Y", maturity_months: 120, yield_pct: 2.21, yield_display: "2.21%", status: "ok" },
    ],
  },
  breakeven_inflation: [
    {
      tenor_label: "2Y",
      maturity_months: 24,
      nominal_pct: 4.24,
      tips_real_pct: null,
      breakeven_pct: null,
      breakeven_display: "Unavailable",
      status: "unavailable",
    },
    {
      tenor_label: "5Y",
      maturity_months: 60,
      nominal_pct: 4.38,
      tips_real_pct: 2.04,
      breakeven_pct: 2.34,
      breakeven_display: "2.34%",
      status: "ok",
    },
  ],
  recent_macro_prints: [
    {
      series_id: "CPIAUCSL",
      label: "CPI All Items (YoY)",
      value_display: "2.7%",
      delta_display: "+0.1 pp",
      period_label: "Nov 2026",
      released_at: "2026-12-10T13:30:00Z",
      source_name: "FRED / BLS (Synthetic fixture)",
      status: "ok",
    },
  ],
  formula_id: "tq.macro.breakeven.v1",
  source_attributions: [
    {
      provider_id: "fred_macro",
      license_class: "open_government",
      redistribution_allowed: true,
      attribution_text: "Public-domain U.S. Treasury and FRED benchmark fixture series.",
      source_url: "https://fred.stlouisfed.org/",
      observed_at: "2026-12-31T22:00:00Z",
    },
  ],
};

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "Content-Type": "application/json", "Cache-Control": "no-store" },
  });
}

beforeEach(() => {
  if (!HTMLDialogElement.prototype.showModal) {
    HTMLDialogElement.prototype.showModal = function showModal(this: HTMLDialogElement) {
      this.setAttribute("open", "");
    };
  }
  if (!HTMLDialogElement.prototype.close) {
    HTMLDialogElement.prototype.close = function close(this: HTMLDialogElement) {
      this.removeAttribute("open");
    };
  }
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Tabbed flat Visual Workbench (T1307)", () => {
  it("supports keyboard tab switching (ArrowRight, ArrowLeft, Home, End) and renders Compare & Yield Curve views verbatim", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input);
      if (url.includes("/api/v1/market/compare")) return jsonResponse(COMPARE_FIXTURE);
      if (url.includes("/api/v1/macro/yield-curve")) return jsonResponse(YIELD_CURVE_FIXTURE);
      return jsonResponse({});
    });

    render(<MarketChartButton compact={false} roomId="room_night_wire" isOwner />);
    fireEvent.click(screen.getByRole("button", { name: "Market chart" }));

    const tabPrice = screen.getByRole("tab", { name: "Price & Technicals" });
    const tabCompare = screen.getByRole("tab", { name: "Compare" });
    const tabYield = screen.getByRole("tab", { name: "Yield Curve & Macro" });
    const tabBook = screen.getByRole("tab", { name: "Book vs. Caps" });

    expect(tabPrice.getAttribute("aria-selected")).toBe("true");
    expect(tabPrice.getAttribute("aria-controls")).toBeTruthy();
    expect(tabCompare.getAttribute("aria-controls")).toBeNull();

    fireEvent.keyDown(tabPrice, { key: "ArrowRight" });
    expect(tabCompare.getAttribute("aria-selected")).toBe("true");
    expect(tabCompare.getAttribute("aria-controls")).toBeTruthy();
    expect(tabPrice.getAttribute("aria-controls")).toBeNull();
    expect(document.activeElement).toBe(tabCompare);
    expect(await screen.findByText("Omitted sessions: 1")).toBeTruthy();
    expect(screen.getByText("+2.99%")).toBeTruthy();
    expect(screen.getByText("12.40%")).toBeTruthy();
    expect(screen.getByText("-0.15")).toBeTruthy();
    expect(screen.getByText("Comparison data table")).toBeTruthy();

    fireEvent.keyDown(tabCompare, { key: "ArrowRight" });
    expect(tabYield.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(tabYield);
    expect(await screen.findByText("2.34%")).toBeTruthy();
    expect(screen.getAllByText("Unavailable").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("CPI All Items (YoY)")).toBeTruthy();
    expect(screen.getByText("Yield curve data table")).toBeTruthy();

    fireEvent.keyDown(tabYield, { key: "End" });
    expect(tabBook.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(tabBook);

    fireEvent.keyDown(tabBook, { key: "Home" });
    expect(tabPrice.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(tabPrice);

    fireEvent.keyDown(tabPrice, { key: "ArrowLeft" });
    expect(tabBook.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(tabBook);
  });

  it("hides Book vs. Caps tab and fires zero portfolio requests for non-owners", () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValue(jsonResponse({}));
    render(<MarketChartButton compact={false} roomId="room_night_wire" isOwner={false} />);
    fireEvent.click(screen.getByRole("button", { name: "Market chart" }));

    expect(screen.queryByRole("tab", { name: "Book vs. Caps" })).toBeNull();
    const portfolioCalls = fetchSpy.mock.calls.filter(([url]) =>
      String(url).includes("/api/v1/portfolio"),
    );
    expect(portfolioCalls).toHaveLength(0);
  });

  it("introduces zero box-shadow, text-shadow, drop-shadow, or gradient rules in dialogs.css", () => {
    const css = readFileSync(resolve(process.cwd(), "src/nightwire/dialogs.css"), "utf8");
    const marker = css.indexOf("/* Owner-only Portfolio & Caps desk");
    expect(marker).toBeGreaterThan(0);
    const addedCss = css.slice(marker);
    expect(addedCss).not.toMatch(/box-shadow|text-shadow|drop-shadow|gradient\(/i);
  });
});
