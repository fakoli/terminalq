import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MessageBody } from "../src/components/MessageBody";
import { PinSnapshotControl } from "../src/components/VisualWorkbench";
import type { ChartSnapshotCard } from "../src/api/chartSnapshot";

const SAMPLE_CARD: ChartSnapshotCard = {
  snapshot_id: "snap_cmp_0001",
  room_id: "room_night_wire",
  contribution_id: "ctb_snap_0001",
  view: "compare",
  title: "NVDA vs AMD (3mo Base-100)",
  subtitle: "Aligned on 4 intersecting sessions; 1 non-overlapping session omitted.",
  summary_metrics: [
    { label: "NVDA return", value_display: "+2.99%", tone: "positive" },
    { label: "AMD return", value_display: "+1.67%", tone: "positive" },
    { label: "Omitted sessions", value_display: "1", tone: "neutral" },
  ],
  series_preview: [
    {
      series_label: "NVDA",
      points: [
        { x_label: "2026-12-28", y_value: 100 },
        { x_label: "2026-12-31", y_value: 102.99 },
      ],
    },
    {
      series_label: "AMD",
      points: [
        { x_label: "2026-12-28", y_value: 100 },
        { x_label: "2026-12-31", y_value: 101.67 },
      ],
    },
  ],
  formula_ids: ["tq.compare.base100.v1"],
  source_attributions: [
    {
      provider_id: "market_quotes",
      license_class: "open_reference",
      redistribution_allowed: true,
      attribution_text: "Synthetic fixture tape for offline reproducible snapshot.",
      source_url: "https://example.test/synthetic/market-compare",
      observed_at: "2026-12-31T22:00:00Z",
    },
  ],
  disclaimers: [
    "Price-return comparison excludes dividends and represents a dated snapshot.",
  ],
  created_at: "2026-12-31T22:05:00Z",
  disclosure_status: "not_required",
  disclosure_id: null,
};

function makeJsonResponse(status: number, body: unknown, contentType = "application/json") {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": contentType },
  });
}

describe("Server-authored chart snapshot pinning (T1308)", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    cleanup();
  });

  it("renders a server-authored fenced snapshot verbatim only for matching ctb_snap_ contribution IDs", () => {
    const fenced = "```tq-chart-snapshot\n" + JSON.stringify(SAMPLE_CARD) + "\n```";
    const { rerender } = render(
      <MessageBody body={fenced} contributionId="ctb_snap_0001" />,
    );
    expect(screen.getByText("NVDA vs AMD (3mo Base-100)")).toBeTruthy();
    expect(screen.getByText("+2.99%")).toBeTruthy();
    expect(screen.getByText("tq.compare.base100.v1")).toBeTruthy();
    expect(screen.getByText("market_quotes (open_reference)")).toBeTruthy();

    // User-typed or mismatched contribution ID must never spoof a server card.
    rerender(<MessageBody body={fenced} contributionId="ctb_user_0099" />);
    expect(screen.queryByRole("region", { name: /Pinned chart snapshot/i })).toBeNull();
  });

  it("pins a compare snapshot and displays server confirmation", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      expect(String(input)).toBe("/api/v1/rooms/room_night_wire/chart-snapshots");
      expect(init?.method).toBe("POST");
      return makeJsonResponse(201, SAMPLE_CARD);
    });

    render(
      <PinSnapshotControl
        roomId="room_night_wire"
        request={{ view: "compare", symbols: ["NVDA", "AMD"], range: "3mo" }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Pin to Room" }));
    expect(await screen.findByText(/Pinned snapshot snap_cmp_0001 to room/i)).toBeTruthy();
  });

  it("surfaces verbatim server refusal when pinning Book vs. Caps into a shared room without approval", async () => {
    const detail =
      "Owner-private Book vs. Caps snapshot cannot be pinned into a shared room without an active disclosure approval.";
    vi.spyOn(globalThis, "fetch").mockImplementation(async () =>
      makeJsonResponse(
        403,
        {
          type: "https://terminalq.local/problems/forbidden",
          title: "Forbidden",
          status: 403,
          detail,
          instance: "/api/v1/rooms/room_shared1/chart-snapshots",
          code: "forbidden",
        },
        "application/problem+json",
      ),
    );

    render(
      <PinSnapshotControl
        roomId="room_shared1"
        request={{ view: "book_vs_caps" }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Pin to Room" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe(detail);
  });
});
