import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  createCatalystsClient,
  type CatalystsApiClient,
  type RoomCatalystsResponse,
} from "../src/api/catalysts";
import {
  CatalystsPanel,
  type CatalystsPanelData,
} from "../src/components/CatalystsPanel";
import { RoomInspector } from "../src/components/RoomInspector";
import { useCatalysts } from "../src/hooks/useCatalysts";

const TESTS_DIR = dirname(fileURLToPath(import.meta.url));
const GOLDEN_CATALYSTS_JSON = readFileSync(
  resolve(TESTS_DIR, "../../../contracts/examples/catalysts.json"),
  "utf8",
);
const GOLDEN_CATALYSTS_FIXTURE = JSON.parse(GOLDEN_CATALYSTS_JSON) as RoomCatalystsResponse;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const SAMPLE_PANEL_DATA: CatalystsPanelData = {
  room_id: "room_night_wire",
  mode: "synthetic",
  generated_at: "2026-12-31T22:15:00Z",
  horizon_days: 60,
  portfolio_grant_active: false,
  watched_tickers: ["NVDA"],
  items: [
    {
      catalyst_id: "cat_bls_cpi_202701",
      category: "bls_macro",
      title: "BLS Consumer Price Index (CPI) Release",
      ticker: null,
      ticker_origin: "macro_public",
      scheduled_at: "2027-01-13T13:30:00Z",
      window_start_at: null,
      window_end_at: null,
      confidence: "official_schedule",
      confidence_label: "Official BLS release schedule",
      source_provider_id: "bls",
      license_class: "open_government",
      attribution_text: "U.S. Bureau of Labor Statistics public release calendar.",
      source_url: "https://example.test/bls/schedule/cpi-2027-01",
      filing_cadence_basis: null,
      recommended_workflow: "macro",
    },
    {
      catalyst_id: "cat_fomc_202701",
      category: "fomc",
      title: "Federal Reserve FOMC Policy Statement",
      ticker: null,
      ticker_origin: "macro_public",
      scheduled_at: "2027-01-27T19:00:00Z",
      window_start_at: null,
      window_end_at: null,
      confidence: "official_schedule",
      confidence_label: "Official Federal Reserve schedule",
      source_provider_id: "fred",
      license_class: "open_government",
      attribution_text: "Board of Governors of the Federal Reserve System public FOMC calendar.",
      source_url: "https://example.test/fed/fomc/2027-01",
      filing_cadence_basis: null,
      recommended_workflow: "macro",
    },
    {
      catalyst_id: "cat_sec_nvda_2027q4",
      category: "sec_filing_window",
      title: "NVDA Estimated Next Form 10-K Filing Window",
      ticker: "NVDA",
      ticker_origin: "room_watched",
      scheduled_at: "2027-02-24T21:00:00Z",
      window_start_at: "2027-02-22T00:00:00Z",
      window_end_at: "2027-02-26T23:59:59Z",
      confidence: "estimated_from_filing_history",
      confidence_label: "Estimated from historical SEC filing cadence",
      source_provider_id: "sec_edgar",
      license_class: "open_government",
      attribution_text:
        "Estimated from prior SEC EDGAR 10-Q/10-K filing timestamps; not a confirmed issuer earnings date.",
      source_url: "https://example.test/sec/edgar/nvda-filings",
      filing_cadence_basis: "Median 91-day interval across 4 prior SEC 10-Q/10-K filings.",
      recommended_workflow: "earnings",
    },
    {
      catalyst_id: "cat_byo_aapl_2027q1",
      category: "earnings_byo",
      title: "AAPL Investor Calendar Earnings Call (BYO)",
      ticker: "AAPL",
      ticker_origin: "portfolio_granted",
      scheduled_at: "2027-01-29T21:30:00Z",
      window_start_at: null,
      window_end_at: null,
      confidence: "user_supplied",
      confidence_label: "User-supplied BYO calendar",
      source_provider_id: "byo_calendar",
      license_class: "user_supplied",
      attribution_text: "Imported from local opt-in BYO catalyst calendar.",
      source_url: null,
      filing_cadence_basis: null,
      recommended_workflow: "earnings",
    },
  ],
  total: 4,
  disclaimers: [
    "SEC filing windows marked estimated_from_filing_history are statistical cadence estimates, not confirmed issuer announcement dates.",
    "Portfolio-held tickers are omitted unless the room portfolio bot-read grant is explicitly enabled.",
  ],
};

function HookHarness({
  roomId,
  enabled = true,
  client,
  locale = "en-US",
}: {
  readonly roomId: string | null;
  readonly enabled?: boolean;
  readonly client: CatalystsApiClient;
  readonly locale?: string;
}) {
  const catalysts = useCatalysts({ roomId, enabled, client });
  return (
    <CatalystsPanel
      data={catalysts.data}
      loading={catalysts.loading}
      error={catalysts.error}
      selectedCategory={catalysts.selectedCategory}
      onSelectCategory={catalysts.setSelectedCategory}
      onRefresh={catalysts.refresh}
      locale={locale}
    />
  );
}

describe("CatalystsPanel", () => {
  it("renders official FOMC/BLS releases, estimated SEC filing windows verbatim, and BYO catalyst dates", () => {
    render(
      <CatalystsPanel
        data={SAMPLE_PANEL_DATA}
        loading={false}
        error={null}
        locale="en-US"
      />,
    );

    const panel = screen.getByTestId("catalysts-panel");
    expect(panel).toBeTruthy();
    expect(screen.getByTestId("catalysts-summary-meta").textContent).toContain("4 events");
    expect(screen.getByTestId("catalysts-summary-meta").textContent).toContain("60d window");

    // Official BLS & FOMC items
    expect(screen.getByText("BLS Consumer Price Index (CPI) Release")).toBeTruthy();
    expect(screen.getByTestId("catalyst-confidence-cat_bls_cpi_202701").textContent).toBe(
      "Official BLS release schedule",
    );
    expect(screen.getByText("Federal Reserve FOMC Policy Statement")).toBeTruthy();
    expect(screen.getByTestId("catalyst-confidence-cat_fomc_202701").textContent).toBe(
      "Official Federal Reserve schedule",
    );

    // Estimated SEC filing-cadence window carries server estimate label verbatim
    const secCard = panel.querySelector('[data-catalyst-id="cat_sec_nvda_2027q4"]');
    expect(secCard?.getAttribute("data-confidence")).toBe("estimated_from_filing_history");
    expect(screen.getByTestId("catalyst-confidence-cat_sec_nvda_2027q4").textContent).toBe(
      "Estimated from historical SEC filing cadence",
    );
    expect(
      screen.getByText("Median 91-day interval across 4 prior SEC 10-Q/10-K filings."),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Estimated from prior SEC EDGAR 10-Q/10-K filing timestamps; not a confirmed issuer earnings date.",
      ),
    ).toBeTruthy();
    expect(screen.getByTestId("catalyst-window-cat_sec_nvda_2027q4")).toBeTruthy();

    // Optional BYO catalyst date
    const byoCard = panel.querySelector('[data-catalyst-id="cat_byo_aapl_2027q1"]');
    expect(byoCard?.getAttribute("data-confidence")).toBe("user_supplied");
    expect(screen.getByTestId("catalyst-confidence-cat_byo_aapl_2027q1").textContent).toBe(
      "User-supplied BYO calendar",
    );

    // Disclaimers rendered verbatim
    expect(
      screen.getByText(
        "SEC filing windows marked estimated_from_filing_history are statistical cadence estimates, not confirmed issuer announcement dates.",
      ),
    ).toBeTruthy();
  });

  it("formats RFC3339 UTC timestamps in the user's locale while preserving UTC dateTime attributes", () => {
    const expectedUs = new Intl.DateTimeFormat("en-US", {
      dateStyle: "medium",
      timeStyle: "short",
    }).format(new Date("2027-01-13T13:30:00Z"));
    const expectedDe = new Intl.DateTimeFormat("de-DE", {
      dateStyle: "medium",
      timeStyle: "short",
    }).format(new Date("2027-01-13T13:30:00Z"));

    const { rerender } = render(
      <CatalystsPanel
        data={SAMPLE_PANEL_DATA}
        loading={false}
        error={null}
        locale="en-US"
      />,
    );

    const timeEl = screen.getByTestId("catalyst-time-cat_bls_cpi_202701");
    expect(timeEl.getAttribute("dateTime")).toBe("2027-01-13T13:30:00Z");
    expect(timeEl.textContent).toBe(expectedUs);

    rerender(
      <CatalystsPanel
        data={SAMPLE_PANEL_DATA}
        loading={false}
        error={null}
        locale="de-DE"
      />,
    );

    expect(screen.getByTestId("catalyst-time-cat_bls_cpi_202701").textContent).toBe(expectedDe);
  });

  it("renders an honest empty state with zero invented dates when no catalysts are available", () => {
    const emptyData: CatalystsPanelData = {
      room_id: "room_empty",
      mode: "synthetic",
      generated_at: "2026-12-31T22:15:00Z",
      horizon_days: 60,
      portfolio_grant_active: false,
      watched_tickers: [],
      items: [],
      total: 0,
      disclaimers: [
        "Portfolio-held tickers are omitted unless the room portfolio bot-read grant is explicitly enabled.",
      ],
    };

    render(<CatalystsPanel data={emptyData} loading={false} error={null} locale="en-US" />);

    expect(screen.getByTestId("catalysts-empty")).toBeTruthy();
    expect(
      screen.getByText("No upcoming catalysts are scheduled in this window."),
    ).toBeTruthy();
    expect(screen.queryByRole("list", { name: "Upcoming catalyst events" })).toBeNull();
  });

  it("renders explicit loading and error states with retry action", () => {
    const onRefresh = vi.fn();
    const { rerender } = render(
      <CatalystsPanel data={null} loading={true} error={null} onRefresh={onRefresh} />,
    );

    expect(screen.getByTestId("catalysts-loading").getAttribute("role")).toBe("status");
    expect(screen.getByText("Loading upcoming catalysts…")).toBeTruthy();

    rerender(
      <CatalystsPanel
        data={null}
        loading={false}
        error="Upstream schedule unavailable."
        onRefresh={onRefresh}
      />,
    );

    const alert = screen.getByTestId("catalysts-error");
    expect(alert.getAttribute("role")).toBe("alert");
    expect(within(alert).getByText("Upstream schedule unavailable.")).toBeTruthy();

    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(onRefresh).toHaveBeenCalledTimes(1);
  });

  it("never renders unsafe non-http(s) source URLs as links", () => {
    const unsafeData: CatalystsPanelData = {
      ...SAMPLE_PANEL_DATA,
      items: [
        {
          ...SAMPLE_PANEL_DATA.items[0]!,
          source_url: "javascript:alert(1)",
        },
      ],
      total: 1,
    };

    render(<CatalystsPanel data={unsafeData} loading={false} error={null} />);
    expect(screen.queryByRole("link", { name: "Source calendar" })).toBeNull();
  });
});

describe("useCatalysts & strict API client", () => {
  it("parses the golden contracts/examples/catalysts.json payload strictly", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) =>
      new Response(GOLDEN_CATALYSTS_JSON, {
        status: 200,
        headers: {
          "Content-Type": "application/json",
          "Cache-Control": "no-store",
        },
      }),
    );

    const client = createCatalystsClient(fetchMock);
    const result = await client.list("room_night_wire", { horizonDays: 60 });

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(String(fetchMock.mock.calls[0]?.[0])).toBe(
      "/api/v1/rooms/room_night_wire/catalysts?horizon_days=60",
    );
    expect(result.room_id).toBe("room_night_wire");
    expect(result.items).toHaveLength(3);
    expect(result.items[2]?.confidence).toBe("estimated_from_filing_history");
  });

  it("aborts in-flight requests on room switch and never renders stale prior-room catalysts", async () => {
    const signals: AbortSignal[] = [];
    let resolveRoomA: ((value: RoomCatalystsResponse) => void) | null = null;
    let resolveRoomB: ((value: RoomCatalystsResponse) => void) | null = null;

    const client: CatalystsApiClient = {
      list: vi.fn((roomId, _query, signal) => {
        if (signal) signals.push(signal);
        return new Promise<RoomCatalystsResponse>((resolvePromise) => {
          if (roomId === "room_alpha") {
            resolveRoomA = resolvePromise;
          } else {
            resolveRoomB = resolvePromise;
          }
        });
      }),
    };

    const { rerender } = render(<HookHarness roomId="room_alpha" client={client} />);
    expect(screen.getByTestId("catalysts-loading")).toBeTruthy();
    expect(signals).toHaveLength(1);
    expect(signals[0]?.aborted).toBe(false);

    // Switch room before room_alpha settles
    rerender(<HookHarness roomId="room_beta" client={client} />);
    expect(signals[0]?.aborted).toBe(true);
    expect(signals).toHaveLength(2);

    // Resolve stale room_alpha response after switch — must be ignored
    await act(async () => {
      resolveRoomA?.({
        ...GOLDEN_CATALYSTS_FIXTURE,
        room_id: "room_alpha",
        items: [
          {
            ...GOLDEN_CATALYSTS_FIXTURE.items[0]!,
            title: "STALE ROOM ALPHA CATALYST",
          },
        ],
        total: 1,
      });
    });

    expect(screen.queryByText("STALE ROOM ALPHA CATALYST")).toBeNull();

    // Resolve room_beta response — renders cleanly
    await act(async () => {
      resolveRoomB?.({
        ...GOLDEN_CATALYSTS_FIXTURE,
        room_id: "room_beta",
        items: [
          {
            ...GOLDEN_CATALYSTS_FIXTURE.items[1]!,
            title: "ACTIVE ROOM BETA FOMC",
          },
        ],
        total: 1,
      });
    });

    await waitFor(() => {
      expect(screen.getByText("ACTIVE ROOM BETA FOMC")).toBeTruthy();
    });
    expect(screen.queryByText("STALE ROOM ALPHA CATALYST")).toBeNull();
  });

  it("surfaces RFC 9457 Problem detail cleanly on API failure", async () => {
    const fetchMock = vi.fn(async () =>
      new Response(
        JSON.stringify({
          type: "https://terminalq.example/problems/forbidden",
          title: "Forbidden",
          status: 403,
          detail: "Membership required for room catalysts.",
        }),
        {
          status: 403,
          headers: { "Content-Type": "application/problem+json" },
        },
      ),
    );
    const client = createCatalystsClient(fetchMock);

    render(<HookHarness roomId="room_night_wire" client={client} />);

    await waitFor(() => {
      expect(screen.getByTestId("catalysts-error")).toBeTruthy();
    });
    expect(
      screen.getByText("You do not have access to view catalysts for this room."),
    ).toBeTruthy();
  });

  it("clears stale prior-category items when switching category filters and on filtered fetch failure", async () => {
    let rejectFiltered: ((reason: Error) => void) | null = null;
    const client: CatalystsApiClient = {
      list: vi.fn((_roomId, query) => {
        if (!query?.category) {
          return Promise.resolve(GOLDEN_CATALYSTS_FIXTURE);
        }
        return new Promise<RoomCatalystsResponse>((_resolve, reject) => {
          rejectFiltered = reject;
        });
      }),
    };

    render(<HookHarness roomId="room_night_wire" client={client} />);

    await waitFor(() => {
      expect(screen.getByText("BLS Consumer Price Index (CPI) Release")).toBeTruthy();
    });

    // Switch filter to FOMC: stale BLS/SEC items must clear immediately and show loading state
    fireEvent.click(screen.getByRole("button", { name: "FOMC" }));
    expect(screen.queryByText("BLS Consumer Price Index (CPI) Release")).toBeNull();
    expect(screen.getByTestId("catalysts-loading")).toBeTruthy();

    // Filtered request fails: error renders without stale prior-category items
    await act(async () => {
      rejectFiltered?.(new Error("network down"));
    });

    await waitFor(() => {
      expect(screen.getByTestId("catalysts-error")).toBeTruthy();
    });
    expect(screen.queryByText("BLS Consumer Price Index (CPI) Release")).toBeNull();
  });

  it("clears loading state when disabled mid-flight so Refresh is not stuck disabled", async () => {
    const signals: AbortSignal[] = [];
    const client: CatalystsApiClient = {
      list: vi.fn((_roomId, _query, signal) => {
        if (signal) signals.push(signal);
        return new Promise<RoomCatalystsResponse>(() => {
          // intentionally unresolved
        });
      }),
    };

    const { rerender } = render(
      <HookHarness roomId="room_night_wire" enabled={true} client={client} />,
    );
    expect(screen.getByTestId("catalysts-loading")).toBeTruthy();
    const refreshBtn = screen.getByRole("button", { name: "Refresh catalysts" }) as HTMLButtonElement;
    expect(refreshBtn.disabled).toBe(true);

    // Disable mid-flight: request aborts and loading resets to false
    rerender(<HookHarness roomId="room_night_wire" enabled={false} client={client} />);
    expect(signals[0]?.aborted).toBe(true);
    expect(screen.queryByTestId("catalysts-loading")).toBeNull();
    expect(refreshBtn.disabled).toBe(false);
  });
});

describe("RoomInspector Catalysts tab integration & a11y", () => {
  it("renders an accessible icon-only Catalysts tab and displays CatalystsPanel when selected", () => {
    render(
      <RoomInspector
        roomProfile="night_wire"
        evidence={[]}
        catalystsProps={{
          data: SAMPLE_PANEL_DATA,
          loading: false,
          error: null,
          locale: "en-US",
        }}
      />,
    );

    const catalystsTab = screen.getByRole("tab", { name: "Catalysts (4)" });
    expect(catalystsTab.querySelector("svg")).toBeTruthy();
    expect(catalystsTab.getAttribute("title")).toBe("Catalysts (4)");
    expect(catalystsTab.textContent?.trim()).toBe("4");

    fireEvent.click(catalystsTab);
    expect(catalystsTab.getAttribute("aria-selected")).toBe("true");
    expect(screen.getByTestId("catalysts-panel")).toBeTruthy();
    expect(screen.getByText("NVDA Estimated Next Form 10-K Filing Window")).toBeTruthy();
  });
});
