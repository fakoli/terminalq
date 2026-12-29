import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { useLayoutEffect } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import rawSnapshot from "../../../contracts/examples/room-snapshot.json";
import type {
  BookArtifact,
  Contribution,
  EvidenceItem,
  LedgerArtifact,
  MandateArtifact,
  Participant,
  RoomSnapshot,
  SnapshotCounts,
  VerdictArtifact,
  WatchlistArtifact,
} from "../src/api/client";
import { DispatchCard } from "../src/components/DispatchCard";
import { EvidencePanel } from "../src/components/EvidencePanel";
import { NightWireShell } from "../src/components/NightWireShell";
import { RoomPanel, VerdictStrip } from "../src/components/RoomPanel";
import { Roster } from "../src/components/Roster";
import { useDeskSnapshot } from "../src/hooks/useDeskSnapshot";

const snapshotFixture = rawSnapshot as unknown as RoomSnapshot;

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function stubFetch(...responses: Array<Response | Error>) {
  const fetchMock = vi.fn<typeof fetch>();
  for (const response of responses) {
    if (response instanceof Error) {
      fetchMock.mockRejectedValueOnce(response);
    } else {
      fetchMock.mockResolvedValueOnce(response);
    }
  }
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Server-authoritative rendering and presentation-only filters (T117)", () => {
  it("keeps a saved desk filter applied as soon as the roster becomes available", () => {
    function ReadyDesk() {
      useLayoutEffect(() => {
        screen.getByRole("button", { name: /Desk Wire/i }).click();
      }, []);
      return (
        <NightWireShell
          productName="TerminalQ"
          state={{ status: "ready", roomId: "room_night_wire", snapshot: snapshotFixture, notice: null }}
        />
      );
    }
    render(<ReadyDesk />);
    expect(screen.getByRole("button", { name: /Desk Wire/i }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByText("Showing contributions from Desk Wire.")).toBeTruthy();
  });

  it("changes only presentation when roster filters toggle, preserving server counts with zero network requests (AC 1)", async () => {
    const authoritativeSnapshot: RoomSnapshot = {
      ...structuredClone(snapshotFixture),
      counts: {
        participants: 9,
        human_participants: 2,
        bot_participants: 7,
        contributions: 42,
        messages: 10,
        dispatches: 25,
        syntheses: 7,
        evidence_items: 14,
        dissent_items: 7,
      },
    };
    const fetchMock = stubFetch(jsonResponse(authoritativeSnapshot));

    function LiveDeskProbe() {
      const desk = useDeskSnapshot({ roomId: "room_night_wire" });
      if (desk.status !== "ready") {
        return <output>{desk.status}</output>;
      }
      return (
        <NightWireShell
          productName="TerminalQ"
          state={{
            status: "ready",
            roomId: desk.roomId,
            snapshot: desk.snapshot,
            notice: null,
          }}
          panelErrors={desk.panelErrors}
          retryingPanels={desk.retryingPanels}
          onRetry={desk.retry}
          onRetryPanel={desk.retryPanel}
        />
      );
    }

    render(<LiveDeskProbe />);

    await waitFor(() => expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy());
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // Server-provided counts render verbatim (never recomputed from array lengths)
    expect(screen.getByText("9 participants")).toBeTruthy();
    expect(screen.getByText("42 filed")).toBeTruthy();
    expect(screen.getByText("42 filed · 7 dissents")).toBeTruthy();
    expect(screen.getByText("1 cited · 14 room total")).toBeTruthy();

    // All three contributions are visible initially
    expect(screen.getByText("Morning brief request")).toBeTruthy();
    expect(screen.getByText("Synthetic filing pulse")).toBeTruthy();
    expect(screen.getByText("Measured watch posture")).toBeTruthy();

    // Filter to Desk Wire — presentation changes, server counts stay intact, zero new requests
    const wireButton = screen.getByRole("button", { name: /Desk Wire/i });
    fireEvent.click(wireButton);

    expect(wireButton.getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByText("Participant filter · Desk Wire")).toBeTruthy();
    expect(screen.getByText("Synthetic filing pulse")).toBeTruthy();
    expect(screen.queryByText("Measured watch posture")).toBeNull();
    expect(screen.queryByText("Morning brief request")).toBeNull();

    // Counts remain strictly server-authoritative
    expect(screen.getByText("9 participants")).toBeTruthy();
    expect(screen.getByText("42 filed")).toBeTruthy();
    expect(screen.getByText("42 filed · 7 dissents")).toBeTruthy();
    expect(screen.getByText("1 cited · 14 room total")).toBeTruthy();

    // Toggle back to All Dispatches
    fireEvent.click(screen.getByRole("button", { name: /ALL DISPATCHES/i }));
    expect(document.querySelector(".nw-wire-filter-label")).toBeNull();
    expect(screen.getByRole("button", { name: /All dispatches/i }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByText("Measured watch posture")).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("supports keyboard navigation across Roster buttons without mutating server counts or statuses (R015)", () => {
    const onSelect = vi.fn();
    const participants: Participant[] = [
      ...snapshotFixture.participants,
      {
        principal_id: "prn_macro_bot",
        kind: "bot",
        display_name: "Macro Desk",
        handle: "@macro",
        role: "bot",
        specialty: "rates and liquidity",
        status: "invited",
        joined_at: "2026-01-10T09:10:00Z",
      },
      {
        principal_id: "prn_former_bot",
        kind: "bot",
        display_name: "Former Desk",
        role: "bot",
        specialty: null,
        status: "removed",
        joined_at: "2026-01-10T09:12:00Z",
      },
    ];
    const counts: SnapshotCounts = {
      ...snapshotFixture.counts,
      participants: 12,
      contributions: 19,
    };

    render(
      <Roster
        participants={participants}
        counts={counts}
        selectedPrincipalId={null}
        onSelectPrincipal={onSelect}
        roomId="room_night_wire"
        watermarkSeq={42}
      />,
    );

    expect(screen.getByText("12 participants")).toBeTruthy();
    expect(screen.getByText("19 filed")).toBeTruthy();
    expect(screen.getByText("room_night_wire · Event 42")).toBeTruthy();

    const macroButton = screen.getByRole("button", { name: /Macro Desk/i });
    expect(macroButton.textContent).toContain("reading");
    const formerButton = screen.getByRole("button", { name: /Former Desk/i });
    expect(formerButton.textContent).toContain("removed");

    const allButton = screen.getByRole("button", { name: /ALL DISPATCHES/i });
    const demoOwnerButton = screen.getByRole("button", { name: /Demo Owner/i });
    allButton.focus();
    expect(document.activeElement).toBe(allButton);

    fireEvent.keyDown(allButton, { key: "ArrowDown" });
    expect(document.activeElement).toBe(demoOwnerButton);

    fireEvent.keyDown(demoOwnerButton, { key: "End" });
    expect(document.activeElement).toBe(formerButton);

    fireEvent.keyDown(formerButton, { key: "Home" });
    expect(document.activeElement).toBe(allButton);

    fireEvent.keyDown(allButton, { key: "ArrowUp" });
    expect(document.activeElement).toBe(formerButton);

    expect(onSelect).not.toHaveBeenCalled();
  });

  it("renders server financial values, warnings, mandate caps, and verdicts verbatim without domain arithmetic or substitution (AC 1)", () => {
    const mandate: MandateArtifact = {
      artifact_id: "mandate_custom_001",
      room_id: "room_night_wire",
      kind: "mandate",
      revision: 2,
      created_at: "2026-01-15T14:00:00Z",
      mandate_text: "Server-authored mandate copy rendered without editing.",
      risk_band: "Conservative-Plus",
      cap: {
        max_weight_pct: 15.5,
        cap_label: "Issuer ceiling",
        cap_status: "above_cap",
        cap_detail: "Server reports issuer exposure above the 15.5% ceiling.",
      },
      targets: [
        {
          target_id: "target_cash_001",
          label: "Liquidity sleeve",
          target_pct: 12.5,
          target_display: "12.5% (server-formatted)",
          status_label: "Below floor",
          detail: "Server detail preserved verbatim.",
        },
      ],
      status: "current",
    };

    // Intentionally non-summing positions vs server totals to prove zero client arithmetic
    const book: BookArtifact = {
      artifact_id: "book_custom_001",
      room_id: "room_night_wire",
      kind: "book",
      revision: 2,
      created_at: "2026-01-15T14:25:00Z",
      as_of: "2026-01-15T14:25:00Z",
      positions: [
        {
          position_id: "pos_a",
          symbol: "ARC",
          name: "Arcadia Systems",
          weight_pct: 18.4,
          weight_display: "18.4%*",
          market_value: 184000,
          market_value_display: "$184,000 est.",
          status_label: "Above cap",
        },
        {
          position_id: "pos_b",
          symbol: "NWT",
          name: "Northwind Transit",
          weight_pct: 9.2,
          weight_display: "9.2%",
          market_value: 92000,
          market_value_display: "$92,000",
          status_label: "Missing quote",
        },
      ],
      totals: {
        market_value: 1250000,
        market_value_display: "$1,250,000 (audited)",
        position_count: 5,
      },
      warnings: [
        "Pricing feed delayed for 3 holdings; values are not interpolated.",
        "Server warning two verbatim.",
      ],
      status: "current",
    };

    const ledger: LedgerArtifact = {
      artifact_id: "ledger_custom_001",
      room_id: "room_night_wire",
      kind: "ledger",
      revision: 1,
      created_at: "2026-01-15T14:26:00Z",
      entries: [
        {
          entry_id: "entry_001",
          recorded_at: "2026-01-15T14:26:00Z",
          label: "Settlement hold",
          detail: "Pending T+1 confirmation.",
          status_label: "Pending",
          amount: -4500,
          amount_display: "-$4,500.00",
        },
      ],
      status: "current",
    };

    const watchlist: WatchlistArtifact = {
      artifact_id: "watch_custom_001",
      room_id: "room_night_wire",
      kind: "watchlist",
      revision: 1,
      created_at: "2026-01-15T14:30:00Z",
      items: [
        {
          item_id: "watch_item_001",
          symbol: "NWT",
          label: "Quote staleness",
          observation_display: "Feed stale > 4h",
          status_label: "Stale",
          note: "Do not substitute yesterday's close.",
          observation_time: "2026-01-15T10:15:00Z",
          evidence_ids: ["evd_filing_001"],
        },
      ],
      status: "current",
    };

    render(
      <RoomPanel
        mandate={mandate}
        book={book}
        ledger={ledger}
        watchlist={watchlist}
        hasSnapshot
        synthetic={false}
      />,
    );

    // Mandate verbatim
    expect(screen.getByText("Conservative-Plus · 15.5% max")).toBeTruthy();
    expect(screen.getByText("above_cap")).toBeTruthy();
    expect(screen.getByText("12.5% (server-formatted)")).toBeTruthy();
    expect(screen.getByText("Below floor")).toBeTruthy();

    // Book verbatim: server totals & position_count preserved (NOT summed to $276,000 or 2 positions)
    expect(screen.getByText("18.4%*")).toBeTruthy();
    expect(screen.getByText("$184,000 est.")).toBeTruthy();
    expect(screen.getByText("5 positions")).toBeTruthy();
    expect(screen.getByText("Total $1,250,000 (audited)")).toBeTruthy();
    expect(screen.queryByText(/276,000/)).toBeNull();
    expect(
      screen.getByText("Pricing feed delayed for 3 holdings; values are not interpolated."),
    ).toBeTruthy();
    expect(screen.getByText("Server warning two verbatim.")).toBeTruthy();

    // Ledger verbatim
    expect(screen.getByText("Pending")).toBeTruthy();
    expect(screen.getByText(/Settlement hold \(-\$4,500\.00\) — Pending T\+1 confirmation\./)).toBeTruthy();

    // Watchlist verbatim
    expect(screen.getByText("Quote staleness")).toBeTruthy();
    expect(screen.getByText("Feed stale > 4h")).toBeTruthy();
    expect(screen.getByText("Stale")).toBeTruthy();
    expect(screen.getByText("Do not substitute yesterday's close.")).toBeTruthy();
    expect(screen.getByText("live workspace · server-provided data")).toBeTruthy();
  });

  it("renders book warnings even when the server returns zero positions (no missing-data substitution)", () => {
    const emptyBook: BookArtifact = {
      artifact_id: "book_empty_001",
      room_id: "room_night_wire",
      kind: "book",
      revision: 1,
      created_at: "2026-01-15T14:25:00Z",
      as_of: "2026-01-15T14:25:00Z",
      positions: [],
      totals: {
        market_value: 0,
        market_value_display: "Unavailable",
        position_count: 0,
      },
      warnings: ["Custodian feed offline; positions omitted rather than estimated."],
      status: "current",
    };

    render(<RoomPanel book={emptyBook} hasSnapshot />);

    expect(screen.getByText("No holdings recorded.")).toBeTruthy();
    expect(screen.getByText("0 positions")).toBeTruthy();
    expect(screen.getByText("Total Unavailable")).toBeTruthy();
    expect(
      screen.getByText("Custodian feed offline; positions omitted rather than estimated."),
    ).toBeTruthy();
  });

  it("renders DispatchCard dissent, stance, summary, and expandable provenance (including missing references)", () => {
    const dissentContribution: Contribution = {
      contribution_id: "ctb_dissent_001",
      room_id: "room_night_wire",
      order: 4,
      author: {
        principal_id: "prn_risk_bot",
        kind: "bot",
        display_name: "Risk Desk",
        handle: "@risk",
      },
      kind: "dispatch",
      title: "Concentration headroom is narrow",
      summary: "Server summary for risk dissent.",
      body: "Server body detailing concentration headroom without extrapolating.",
      status: "filed",
      stance: "challenges",
      revision: 1,
      created_at: "2026-01-15T14:31:00Z",
      evidence_ids: ["evd_filing_001", "evd_missing_999"],
    };
    const onInspect = vi.fn();

    render(
      <DispatchCard
        contribution={dissentContribution}
        evidenceItems={snapshotFixture.evidence}
        onInspectEvidence={onInspect}
      />,
    );

    const card = document.querySelector('[data-contribution-id="ctb_dissent_001"]');
    expect(card?.classList.contains("nw-dispatch-card-dissent")).toBe(true);
    expect(screen.getByText("Dissent")).toBeTruthy();
    expect(screen.getByText("challenges")).toBeTruthy();
    expect(screen.getByText("Server summary for risk dissent.")).toBeTruthy();
    expect(
      screen.getByText("Server body detailing concentration headroom without extrapolating."),
    ).toBeTruthy();

    // Expand linked source chip into blue-ruled provenance box
    const sourceChip = screen.getByRole("button", { name: "Source · Synthetic filing index" });
    expect(sourceChip.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(sourceChip);

    expect(sourceChip.getAttribute("aria-expanded")).toBe("true");
    expect(onInspect).toHaveBeenCalledWith("evd_filing_001");
    expect(
      screen.getByText(
        "Deterministic fixture excerpt showing stable synthetic revenue and margins.",
      ),
    ).toBeTruthy();

    // Missing evidence reference surfaces honestly instead of substituting placeholder content
    const missingChip = screen.getByRole("button", { name: "Missing source · evd_missing_999" });
    fireEvent.click(missingChip);
    expect(
      screen.getByText(
        "Referenced evidence record evd_missing_999 is not present in this snapshot.",
      ),
    ).toBeTruthy();
  });

  it("renders EvidencePanel items verbatim with expandable provenance and surfaces missing cited IDs", () => {
    const evidence: EvidenceItem[] = snapshotFixture.evidence;

    render(
      <EvidencePanel
        evidence={evidence}
        citedEvidenceIds={["evd_filing_001", "evd_absent_002", "evd_absent_002"]}
        roomEvidenceCount={5}
      />,
    );

    const serverCountNode = document.querySelector("[data-server-evidence-count]");
    expect(serverCountNode?.getAttribute("data-server-evidence-count")).toBe("5");
    expect(screen.getByText("1 cited · 5 room total")).toBeTruthy();
    expect(document.querySelector('[data-evidence-id="evd_filing_001"]')).toBeTruthy();
    expect(screen.getByText("filing")).toBeTruthy();
    expect(
      screen.getByText("Missing referenced evidence records: evd_absent_002."),
    ).toBeTruthy();

    const toggle = screen.getByRole("button", { name: "Provenance" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(toggle);

    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("evd_filing_001")).toBeTruthy();
    expect(screen.getByText("2026-01-15T14:20:00Z")).toBeTruthy();
    expect(screen.getByText("2026-01-15T14:29:00Z")).toBeTruthy();
  });

  it("renders Mandate, Book, Ledger, Verdict/Dissent strip, and Watchlist from server snapshot in NightWireShell (AC 2)", () => {
    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: rawSnapshot,
          notice: null,
        }}
      />,
    );

    // Mandate
    expect(screen.getByRole("heading", { name: "Mandate" })).toBeTruthy();
    expect(
      screen.getByText("Synthetic demonstration mandate for a balanced watch posture."),
    ).toBeTruthy();

    // Book
    expect(screen.getByRole("heading", { name: "Portfolio" })).toBeTruthy();
    expect(screen.getByText("16.5%")).toBeTruthy();
    expect(screen.getByText("$165,000")).toBeTruthy();
    expect(screen.getByText("Total $1,000,000")).toBeTruthy();

    // Watchlist
    expect(screen.getByRole("heading", { name: "Watchlist" })).toBeTruthy();
    expect(screen.getByText("Synthetic concentration")).toBeTruthy();
    expect(screen.getByText("16.5% weight")).toBeTruthy();
    expect(screen.getByText("Watch")).toBeTruthy();
    expect(
      screen.getByText("Review after the next deterministic fixture update."),
    ).toBeTruthy();

    // Ledger
    expect(screen.getByRole("heading", { name: "Ledger" })).toBeTruthy();
    expect(screen.getByText("Recorded")).toBeTruthy();

    // Verdict & dissent strip
    expect(
      screen.getByText(
        "Maintain the synthetic watch posture and review concentration after the next fixture update.",
      ),
    ).toBeTruthy();
    expect(screen.getByText("watch")).toBeTruthy();
    expect(screen.getByText("Moderate confidence")).toBeTruthy();
    expect(screen.getByText("challenge")).toBeTruthy();
  });

  it("displays clean missing notices with panel-specific retry via PanelErrorState when panels are absent from snapshot (AC 2)", () => {
    const onRetryPanel = vi.fn();
    const partialSnapshot = {
      ...rawSnapshot,
      artifacts: rawSnapshot.artifacts.filter(
        (artifact) => artifact.kind === "briefing" || artifact.kind === "mandate",
      ),
    };

    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: partialSnapshot,
          notice: null,
        }}
        onRetryPanel={onRetryPanel}
      />,
    );

    // Working Mandate panel and Briefing remain rendered
    const mandatePanel = screen.getByRole("heading", { name: "Mandate" }).closest("section");
    expect(mandatePanel?.getAttribute("data-panel-state")).toBe("ready");
    expect(screen.getByText("brief_0001")).toBeTruthy();

    // Missing Book, Watchlist, Ledger, and Verdict each show PanelErrorState with panel-specific retry
    const bookPanel = screen.getByRole("heading", { name: "Portfolio" }).closest("section");
    const watchlistPanel = screen.getByRole("heading", { name: "Watchlist" }).closest("section");
    const ledgerPanel = screen.getByRole("heading", { name: "Ledger" }).closest("section");

    expect(bookPanel?.getAttribute("data-panel-state")).toBe("missing");
    expect(watchlistPanel?.getAttribute("data-panel-state")).toBe("missing");
    expect(ledgerPanel?.getAttribute("data-panel-state")).toBe("missing");

    fireEvent.click(within(bookPanel!).getByRole("button", { name: "Retry Portfolio" }));
    fireEvent.click(within(watchlistPanel!).getByRole("button", { name: "Retry Watchlist" }));
    fireEvent.click(within(ledgerPanel!).getByRole("button", { name: "Retry Ledger" }));
    fireEvent.click(screen.getByRole("button", { name: "Retry Verdict" }));

    expect(onRetryPanel).toHaveBeenNthCalledWith(1, "book");
    expect(onRetryPanel).toHaveBeenNthCalledWith(2, "watchlist");
    expect(onRetryPanel).toHaveBeenNthCalledWith(3, "ledger");
    expect(onRetryPanel).toHaveBeenNthCalledWith(4, "verdict");
  });

  it("renders standalone VerdictStrip error and missing states cleanly", () => {
    const onRetry = vi.fn();
    const verdict = snapshotFixture.artifacts.find(
      (artifact): artifact is VerdictArtifact => artifact.kind === "verdict",
    );

    const { rerender } = render(
      <VerdictStrip verdict={verdict} hasSnapshot onRetry={onRetry} />,
    );
    expect(screen.getByText("Moderate confidence")).toBeTruthy();

    rerender(
      <VerdictStrip
        verdict={undefined}
        hasSnapshot
        error={{ title: "Verdict unavailable", detail: "Upstream timeout." }}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByText("Verdict unavailable")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry Verdict" }));
    expect(onRetry).toHaveBeenCalledTimes(1);

    rerender(<VerdictStrip verdict={undefined} hasSnapshot />);
    expect(screen.getByText("No verdict available.")).toBeTruthy();
  });

  it("owns snapshot fetching, fail-closed validation, room switching, and panel-scoped retry inside useDeskSnapshot", async () => {
    const missingWatchlistSnapshot: RoomSnapshot = {
      ...structuredClone(snapshotFixture),
      artifacts: snapshotFixture.artifacts.filter((artifact) => artifact.kind !== "watchlist"),
    };
    const fetchMock = stubFetch(
      jsonResponse(missingWatchlistSnapshot),
      jsonResponse({ code: "store_unavailable" }, 503),
      jsonResponse(snapshotFixture),
    );

    const { result, rerender } = renderHook(
      ({ roomId }: { roomId: string | null }) => useDeskSnapshot({ roomId }),
      { initialProps: { roomId: null as string | null } },
    );

    expect(result.current.status).toBe("idle");
    expect(fetchMock).not.toHaveBeenCalled();

    rerender({ roomId: "room_night_wire" });
    expect(result.current.status).toBe("loading");

    await waitFor(() => expect(result.current.status).toBe("ready"));
    expect(result.current.snapshot?.artifacts.some((a) => a.kind === "watchlist")).toBe(false);

    // Failed panel retry preserves working snapshot and surfaces panel-scoped error
    act(() => {
      result.current.retryPanel("watchlist");
    });

    await waitFor(() => expect(result.current.panelErrors.watchlist?.retrying).toBe(false));
    expect(result.current.status).toBe("ready");
    expect(result.current.panelErrors.watchlist?.detail).toBe(
      "The room snapshot could not be loaded.",
    );

    // Successful panel retry recovers the missing Watchlist panel and clears the error
    act(() => {
      result.current.retryPanel("watchlist");
    });

    await waitFor(() =>
      expect(result.current.snapshot?.artifacts.some((a) => a.kind === "watchlist")).toBe(true),
    );
    expect(result.current.panelErrors.watchlist).toBeUndefined();
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });

  it("fails closed in useDeskSnapshot on invalid room identifiers, calendar-invalid timestamps, and HTTP errors", async () => {
    const fetchMock = stubFetch(
      jsonResponse({
        ...snapshotFixture,
        generated_at: "2026-02-30T14:30:00Z",
      }),
      jsonResponse({ code: "unauthorized" }, 401),
      jsonResponse(snapshotFixture),
    );

    const { result, rerender } = renderHook(
      ({ roomId }: { roomId: string | null }) => useDeskSnapshot({ roomId }),
      { initialProps: { roomId: "../escape" as string | null } },
    );

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(fetchMock).not.toHaveBeenCalled();

    rerender({ roomId: "room_night_wire" });
    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(fetchMock).toHaveBeenCalledTimes(1);

    act(() => {
      result.current.retry();
    });
    await waitFor(() => expect(result.current.status).toBe("unauthorized"));
    expect(result.current.notice).toBe("Sign in to reopen your saved room.");

    act(() => {
      result.current.retry();
    });
    await waitFor(() => expect(result.current.status).toBe("ready"));
    expect(result.current.snapshot?.room.room_id).toBe("room_night_wire");
  });

  it("fails closed in retryPanel on 401/403/404 and schema rejection instead of retaining stale protected snapshots (F1)", async () => {
    for (const [label, failResponse, expectedStatus] of [
      ["401 unauthorized", jsonResponse({ code: "unauthorized" }, 401), "unauthorized"],
      ["403 forbidden", jsonResponse({ code: "forbidden" }, 403), "unavailable"],
      ["404 not found", jsonResponse({ code: "room_not_found" }, 404), "unavailable"],
      ["schema mismatch", jsonResponse({ ...snapshotFixture, revision: "bad" }), "unavailable"],
    ] as const) {
      const fetchMock = stubFetch(jsonResponse(snapshotFixture), failResponse);
      const { result, unmount } = renderHook(() =>
        useDeskSnapshot({ roomId: "room_night_wire" }),
      );

      await waitFor(() => expect(result.current.status).toBe("ready"));
      expect(result.current.snapshot?.room.room_id).toBe("room_night_wire");

      act(() => {
        result.current.retryPanel("book");
      });

      await waitFor(() => expect(result.current.status).toBe(expectedStatus));
      expect(result.current.snapshot, label).toBeNull();
      expect(result.current.panelErrors, label).toEqual({});
      expect(result.current.retryingPanels, label).toEqual({});
      expect(fetchMock).toHaveBeenCalledTimes(2);
      unmount();
    }
  });

  it("enforces monotonic watermark/revision across concurrent retryPanel calls and keeps missing-panel retries out of panelErrors (F2/F10)", async () => {
    const baseSnapshot: RoomSnapshot = {
      ...structuredClone(snapshotFixture),
      revision: 7,
      watermark: { event_seq: 42, captured_at: "2026-01-15T14:30:00Z" },
      artifacts: snapshotFixture.artifacts.filter(
        (artifact) => artifact.kind !== "watchlist" && artifact.kind !== "book",
      ),
    };
    const newerSnapshot: RoomSnapshot = {
      ...structuredClone(snapshotFixture),
      revision: 9,
      watermark: { event_seq: 50, captured_at: "2026-01-15T14:35:00Z" },
    };
    const staleSnapshot: RoomSnapshot = {
      ...structuredClone(snapshotFixture),
      revision: 8,
      watermark: { event_seq: 45, captured_at: "2026-01-15T14:32:00Z" },
      artifacts: snapshotFixture.artifacts.filter((artifact) => artifact.kind !== "watchlist"),
    };

    let resolveStale!: (response: Response) => void;
    let resolveNewer!: (response: Response) => void;
    const stalePromise = new Promise<Response>((resolve) => {
      resolveStale = resolve;
    });
    const newerPromise = new Promise<Response>((resolve) => {
      resolveNewer = resolve;
    });

    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(jsonResponse(baseSnapshot))
      .mockReturnValueOnce(stalePromise)
      .mockReturnValueOnce(newerPromise);
    vi.stubGlobal("fetch", fetchMock);

    const { result } = renderHook(() => useDeskSnapshot({ roomId: "room_night_wire" }));
    await waitFor(() => expect(result.current.status).toBe("ready"));

    act(() => {
      result.current.retryPanel("watchlist");
      result.current.retryPanel("book");
    });

    // F10: Retrying missing panels sets retryingPanels without fabricating panelErrors
    expect(result.current.retryingPanels.watchlist).toBe(true);
    expect(result.current.retryingPanels.book).toBe(true);
    expect(result.current.panelErrors).toEqual({});

    // Newer response resolves first
    await act(async () => {
      resolveNewer(jsonResponse(newerSnapshot));
      await Promise.resolve();
    });
    await waitFor(() => expect(result.current.snapshot?.revision).toBe(9));

    // Slower stale response resolves second — must NOT regress snapshot revision/watermark
    await act(async () => {
      resolveStale(jsonResponse(staleSnapshot));
      await Promise.resolve();
    });
    await waitFor(() => expect(result.current.retryingPanels.watchlist).toBeUndefined());
    expect(result.current.snapshot?.revision).toBe(9);
    expect(result.current.snapshot?.watermark.event_seq).toBe(50);
    expect(result.current.snapshot?.artifacts.some((a) => a.kind === "watchlist")).toBe(true);
  });

  it("rejects duplicate JSON keys, deeply nested payloads, oversized bodies, and unsafe integer lexemes in useDeskSnapshot (F3)", async () => {
    const duplicateKeyJson = JSON.stringify(snapshotFixture).replace(
      '"revision":7',
      '"revision":7,"revision":8',
    );
    const unsafeIntJson = JSON.stringify(snapshotFixture).replace(
      '"revision":7',
      '"revision":9007199254740993',
    );
    const deepPayload = `${'{"a":'.repeat(70)}1${"}".repeat(70)}`;
    const oversizedPayload = JSON.stringify({
      ...snapshotFixture,
      room: { ...snapshotFixture.room, title: "é".repeat(500_005) },
    });

    for (const rawBody of [duplicateKeyJson, unsafeIntJson, deepPayload, oversizedPayload]) {
      stubFetch(
        new Response(rawBody, {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
      );
      const { result, unmount } = renderHook(() =>
        useDeskSnapshot({ roomId: "room_night_wire" }),
      );
      await waitFor(() => expect(result.current.status).toBe("unavailable"));
      expect(result.current.snapshot).toBeNull();
      unmount();
    }
  });

  it("resets participant filter, evidence highlight, and expanded provenance across room A -> room B -> room A switches (F4/R2-F1)", () => {
    const secondRoomSnapshot = {
      ...structuredClone(rawSnapshot),
      room: { ...rawSnapshot.room, room_id: "room_second", title: "Second Wire" },
      contributions: rawSnapshot.contributions.map((c) => ({ ...c, room_id: "room_second" })),
      artifacts: rawSnapshot.artifacts.map((a) => ({ ...a, room_id: "room_second" })),
      evidence: rawSnapshot.evidence.map((e) => ({ ...e, room_id: "room_second" })),
    };

    const { rerender } = render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: rawSnapshot,
          notice: null,
        }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: /Desk Wire/i }));
    expect(screen.getByText("Participant filter · Desk Wire")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Source · Synthetic filing index" }));
    fireEvent.click(screen.getByRole("button", { name: "Provenance" }));
    expect(document.querySelector('[data-provenance-id="evd_filing_001"]')).not.toBeNull();
    expect(document.querySelector('[data-evidence-detail="evd_filing_001"]')).not.toBeNull();
    expect(
      document
        .querySelector('[data-evidence-id="evd_filing_001"]')
        ?.classList.contains("nw-evidence-item-highlighted"),
    ).toBe(true);

    // Switch to room B — filter, highlight, and expanded provenance reset even with shared IDs
    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_second",
          snapshot: secondRoomSnapshot,
          notice: null,
        }}
      />,
    );

    expect(document.querySelector(".nw-wire-filter-label")).toBeNull();
    expect(screen.getByRole("button", { name: /All dispatches/i }).getAttribute("aria-pressed")).toBe("true");
    expect(document.querySelector('[data-provenance-id="evd_filing_001"]')).toBeNull();
    expect(document.querySelector('[data-evidence-detail="evd_filing_001"]')).toBeNull();
    expect(
      document
        .querySelector('[data-evidence-id="evd_filing_001"]')
        ?.classList.contains("nw-evidence-item-highlighted"),
    ).toBe(false);

    // Switch back to room A — prior filter and highlight must NOT resurrect
    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: rawSnapshot,
          notice: null,
        }}
      />,
    );

    expect(document.querySelector(".nw-wire-filter-label")).toBeNull();
    expect(screen.getByRole("button", { name: /All dispatches/i }).getAttribute("aria-pressed")).toBe("true");
    expect(document.querySelector('[data-provenance-id="evd_filing_001"]')).toBeNull();
    expect(document.querySelector('[data-evidence-detail="evd_filing_001"]')).toBeNull();
    expect(
      document
        .querySelector('[data-evidence-id="evd_filing_001"]')
        ?.classList.contains("nw-evidence-item-highlighted"),
    ).toBe(false);
  });

  it("preserves sibling card highlight on collapse, clears removed evidence IDs permanently, rejects invalid streamed UTF-8, and honors retryingPanels on panel errors (R2-F3/F4/F5)", async () => {
    const secondEvidence: EvidenceItem = {
      ...snapshotFixture.evidence[0]!,
      evidence_id: "evd_filing_002",
      source_name: "Second filing index",
      title: "Second filing",
    };
    const twoEvidenceSnapshot = {
      ...structuredClone(rawSnapshot),
      contributions: rawSnapshot.contributions.map((c) =>
        c.contribution_id === "ctb_0003" ? { ...c, evidence_ids: ["evd_filing_002"] } : c,
      ),
      artifacts: rawSnapshot.artifacts.map((a) =>
        a.kind === "briefing" ? { ...a, evidence_ids: ["evd_filing_001", "evd_filing_002"] } : a,
      ),
      evidence: [...rawSnapshot.evidence, secondEvidence],
    };

    const { rerender } = render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: twoEvidenceSnapshot,
          notice: null,
        }}
        panelErrors={{ book: { detail: "Book timeout." } }}
        retryingPanels={{ book: true }}
        onRetryPanel={vi.fn()}
      />,
    );

    // R2-F5: retryingPanels disables panel retry button and PartialLoadNotice retry button
    expect(screen.getByRole("button", { name: "Retrying Portfolio…" }).hasAttribute("disabled")).toBe(
      true,
    );
    expect(
      screen.getByRole("button", { name: "Retrying panels…" }).hasAttribute("disabled"),
    ).toBe(true);

    // R2-F3: Expanding Card A highlights evd_001; expanding Card B shifts highlight to evd_002;
    // collapsing Card A must NOT clear Card B's active highlight on evd_002.
    const chipA = screen.getByRole("button", { name: "Source · Synthetic filing index" });
    const chipB = screen.getByRole("button", { name: "Source · Second filing index" });
    fireEvent.click(chipA);
    fireEvent.click(chipB);
    expect(
      document
        .querySelector('[data-evidence-id="evd_filing_002"]')
        ?.classList.contains("nw-evidence-item-highlighted"),
    ).toBe(true);

    fireEvent.click(chipA);
    expect(
      document
        .querySelector('[data-evidence-id="evd_filing_002"]')
        ?.classList.contains("nw-evidence-item-highlighted"),
    ).toBe(true);

    // Removing evd_filing_002 from Card B clears both expanded state AND highlight;
    // restoring evd_filing_002 later must NOT auto-reopen Card B.
    const withoutEvd2 = {
      ...structuredClone(twoEvidenceSnapshot),
      contributions: twoEvidenceSnapshot.contributions.map((c) =>
        c.contribution_id === "ctb_0003" ? { ...c, evidence_ids: [] } : c,
      ),
    };
    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: withoutEvd2,
          notice: null,
        }}
      />,
    );
    await waitFor(() =>
      expect(
        document
          .querySelector('[data-evidence-id="evd_filing_002"]')
          ?.classList.contains("nw-evidence-item-highlighted"),
      ).toBe(false),
    );
    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: twoEvidenceSnapshot,
          notice: null,
        }}
      />,
    );
    expect(document.querySelector('[data-provenance-id="evd_filing_002"]')).toBeNull();

    cleanup();

    // R2-F4: Invalid UTF-8 byte sequence in streamed response fails closed as unavailable
    const cancel = vi.fn();
    let readOnce = false;
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        status: 200,
        body: {
          getReader() {
            return {
              read: async () => {
                if (readOnce) return { done: true, value: undefined };
                readOnce = true;
                return { done: false, value: new Uint8Array([0xff, 0xfe, 0xfd]) };
              },
              cancel: async () => {
                cancel();
              },
            };
          },
        },
      })),
    );

    const { result } = renderHook(() => useDeskSnapshot({ roomId: "room_night_wire" }));
    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current.snapshot).toBeNull();
    expect(cancel).toHaveBeenCalled();
  });

  it("clears highlight on DispatchCard collapse, closes orphaned provenance on update, deduplicates evidence chips, and guards EvidencePanel prototype keys (F5/F6/F8)", () => {
    const onInspect = vi.fn();
    const contributionWithDupes: Contribution = {
      ...snapshotFixture.contributions[1]!,
      evidence_ids: ["evd_filing_001", "evd_filing_001"],
    };

    const { rerender } = render(
      <DispatchCard
        contribution={contributionWithDupes}
        evidenceItems={snapshotFixture.evidence}
        onInspectEvidence={onInspect}
      />,
    );

    // F8: Duplicate evidence_ids collapse into a single source chip
    const chips = screen.getAllByRole("button", { name: "Source · Synthetic filing index" });
    expect(chips).toHaveLength(1);

    // F5: Expanding calls onInspect("evd_filing_001"); collapsing calls onInspect(null)
    fireEvent.click(chips[0]!);
    expect(onInspect).toHaveBeenNthCalledWith(1, "evd_filing_001");
    expect(document.querySelector('[data-provenance-id="evd_filing_001"]')).not.toBeNull();

    fireEvent.click(chips[0]!);
    expect(onInspect).toHaveBeenNthCalledWith(2, null);
    expect(document.querySelector('[data-provenance-id="evd_filing_001"]')).toBeNull();

    // Re-expand, then update contribution removing evd_filing_001 — provenance box must close
    fireEvent.click(chips[0]!);
    expect(document.querySelector('[data-provenance-id="evd_filing_001"]')).not.toBeNull();
    rerender(
      <DispatchCard
        contribution={{ ...contributionWithDupes, evidence_ids: [] }}
        evidenceItems={snapshotFixture.evidence}
        onInspectEvidence={onInspect}
      />,
    );
    expect(document.querySelector('[data-provenance-id="evd_filing_001"]')).toBeNull();

    cleanup();

    // F6: Prototype keys like "toString" / "constructor" must not auto-expand in EvidencePanel
    const protoEvidence: EvidenceItem[] = [
      { ...snapshotFixture.evidence[0]!, evidence_id: "toString" },
      { ...snapshotFixture.evidence[0]!, evidence_id: "constructor" },
    ];
    render(<EvidencePanel evidence={protoEvidence} roomEvidenceCount={2} />);
    expect(document.querySelector('[data-evidence-detail="toString"]')).toBeNull();
    expect(document.querySelector('[data-evidence-detail="constructor"]')).toBeNull();
  });
});
