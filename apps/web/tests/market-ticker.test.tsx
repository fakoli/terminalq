import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MarketTickerRibbonView } from "../src/components/MarketTickerRibbon";
import type { MarketTickerResponse } from "../src/api/marketTicker";

afterEach(() => {
  cleanup();
});

const SAMPLE_DATA: MarketTickerResponse = {
  mode: "synthetic",
  source_label: "Synthetic tape",
  delayed: false,
  fetched_at: "2027-01-01T00:00:00Z",
  room_aware_applied: true,
  default_symbols: ["NVDA", "AAPL"],
  quotes: [
    {
      symbol: "NVDA",
      name: "NVIDIA Corp.",
      currency: "USD",
      price_display: "138.42",
      change_pct_display: "+2.41%",
      direction: "up",
      origin: "default",
      status: "ok",
      observed_at: "2027-01-01T00:00:00Z",
    },
    {
      symbol: "AAPL",
      name: "Apple Inc.",
      currency: "USD",
      price_display: "229.15",
      change_pct_display: "-0.38%",
      direction: "down",
      origin: "room",
      status: "ok",
      observed_at: "2027-01-01T00:00:00Z",
    },
  ],
};

function baseProps(overrides: Partial<Parameters<typeof MarketTickerRibbonView>[0]> = {}) {
  return {
    data: SAMPLE_DATA,
    loading: false,
    error: null,
    paused: false,
    hidden: false,
    roomAware: true,
    customSymbols: [],
    mode: "synthetic" as const,
    canOpenChart: true,
    customizeOpen: false,
    inputValue: "",
    inputError: null,
    popoverId: "ticker-popover-test",
    onTogglePaused: vi.fn(),
    onToggleHidden: vi.fn(),
    onToggleRoomAware: vi.fn(),
    onToggleCustomize: vi.fn(),
    onCloseCustomize: vi.fn(),
    onInputChange: vi.fn(),
    onSubmitSymbol: vi.fn(),
    onRemoveSymbol: vi.fn(),
    onResetSymbols: vi.fn(),
    ...overrides,
  };
}

describe("MarketTickerRibbonView", () => {
  it("renders server-formatted quotes verbatim and hides duplicate track from screen readers", () => {
    const onSelectSymbol = vi.fn();
    const { container } = render(
      <MarketTickerRibbonView {...baseProps({ onSelectSymbol })} />,
    );

    const ribbon = screen.getByTestId("market-ticker-ribbon");
    expect(ribbon.getAttribute("aria-live")).toBe("off");
    expect(ribbon.getAttribute("data-paused")).toBe("false");

    const dupTrack = container.querySelector(".tq-ticker-sequence--dup");
    expect(dupTrack?.getAttribute("aria-hidden")).toBe("true");

    expect(screen.getAllByText("138.42").length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText("+2.41%").length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText("-0.38%").length).toBeGreaterThanOrEqual(1);

    fireEvent.click(screen.getAllByRole("button", { name: /NVDA/i })[0]!);
    expect(onSelectSymbol).toHaveBeenCalledWith("NVDA");
  });

  it("supports pause, room-aware toggle, adding symbols, and hiding/restoring the tape", () => {
    const onTogglePaused = vi.fn();
    const onToggleHidden = vi.fn();
    const onToggleRoomAware = vi.fn();
    const onToggleCustomize = vi.fn();
    const onCloseCustomize = vi.fn();
    const onInputChange = vi.fn();
    const onSubmitSymbol = vi.fn();

    const { rerender } = render(
      <MarketTickerRibbonView
        {...baseProps({
          mode: "live",
          customizeOpen: true,
          inputValue: "AMD",
          onTogglePaused,
          onToggleHidden,
          onToggleRoomAware,
          onToggleCustomize,
          onCloseCustomize,
          onInputChange,
          onSubmitSymbol,
        })}
      />,
    );

    fireEvent.click(screen.getByTestId("ticker-pause-btn"));
    expect(onTogglePaused).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByTestId("ticker-customize-btn"));
    expect(onToggleCustomize).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("ticker-customize-popover")).toBeTruthy();

    const roomToggle = screen.getByTestId("ticker-room-aware-toggle") as HTMLInputElement;
    expect(roomToggle.checked).toBe(true);
    fireEvent.click(roomToggle);
    expect(onToggleRoomAware).toHaveBeenCalledTimes(1);

    fireEvent.change(screen.getByTestId("ticker-add-input"), { target: { value: "NVDA" } });
    expect(onInputChange).toHaveBeenCalledWith("NVDA");
    fireEvent.click(screen.getByTestId("ticker-add-btn"));
    expect(onSubmitSymbol).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByTestId("ticker-hide-btn"));
    expect(onCloseCustomize).toHaveBeenCalledTimes(1);
    expect(onToggleHidden).toHaveBeenCalledTimes(1);

    rerender(<MarketTickerRibbonView {...baseProps({ hidden: true, mode: "live" })} />);
    expect(screen.getByTestId("ticker-restore-btn")).toBeTruthy();
  });

  it("shows stale indicator on polling failure and disables clicking '=' and '^' symbols", () => {
    const onSelectSymbol = vi.fn();
    const fxData: MarketTickerResponse = {
      ...SAMPLE_DATA,
      quotes: [
        ...SAMPLE_DATA.quotes,
        {
          symbol: "EURUSD=X",
          name: "EUR/USD",
          currency: "USD",
          price_display: "1.0842",
          change_pct_display: "+0.12%",
          direction: "up",
          origin: "custom",
          status: "ok",
          observed_at: "2027-01-01T00:00:00Z",
        },
        {
          symbol: "^VIX",
          name: "CBOE Volatility Index",
          currency: "USD",
          price_display: "17.50",
          change_pct_display: "+2.00%",
          direction: "up",
          origin: "default",
          status: "ok",
          observed_at: "2027-01-01T00:00:00Z",
        },
      ],
    };
    const { container } = render(
      <MarketTickerRibbonView
        {...baseProps({
          data: fxData,
          error: "Market tape temporarily unavailable.",
          onSelectSymbol,
        })}
      />,
    );

    expect(screen.getByTestId("ticker-stale-badge").textContent).toBe("Stale");
    expect(screen.queryByRole("button", { name: /EURUSD=X/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /\^VIX/i })).toBeNull();

    // Primary and duplicate sequences must render identical separator counts.
    const [primary, dup] = Array.from(container.querySelectorAll(".tq-ticker-sequence"));
    expect(primary!.querySelectorAll(".tq-ticker-sep").length).toBe(
      dup!.querySelectorAll(".tq-ticker-sep").length,
    );
  });
});
