import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  ThesesApiError,
  createThesesClient,
  type ThesesApiClient,
  type ThesisEntry,
  type ThesisEntryListResponse,
} from "../src/api/theses";
import { ApiPayloadError } from "../src/api/client";
import { RoomInspector } from "../src/components/RoomInspector";
import { ThesisJournalPanel, type ThesisPanelEntry } from "../src/components/ThesisJournalPanel";
import { useThesisJournal } from "../src/hooks/useThesisJournal";

afterEach(() => {
  cleanup();
});

function makeThesisEntry(overrides: Partial<ThesisEntry> = {}): ThesisEntry {
  return {
    thesis_id: "ths_nvda_0001",
    room_id: "room_night_wire",
    author_principal_id: "prn_owner_human",
    ticker: "NVDA",
    topic: "NVDA Data-Center Margin Durability",
    stance: "hold",
    stance_label: "Hold",
    reference_price_cents: 13842,
    reference_price_display: "$138.42",
    reference_price_currency: "USD",
    reference_as_of: "2026-12-31T22:00:00Z",
    thesis_summary:
      "Maintain core position while hyperscale inference demand sustains gross margins above 72%.",
    invalidation_trigger:
      "GAAP gross margin falls below 70% for two consecutive quarters.",
    target_review_at: "2026-12-31T14:00:00Z",
    review_status: "due",
    review_status_label: "Due for review",
    reviewed_at: null,
    outcome_note: null,
    linked_brief_id: null,
    linked_artifact_id: null,
    revision: 1,
    created_at: "2026-12-01T14:00:00Z",
    updated_at: "2026-12-01T14:00:00Z",
    ...overrides,
  };
}

function makeListResponse(
  roomId: string,
  items: ThesisEntry[],
  dueCount?: number,
): ThesisEntryListResponse {
  return {
    room_id: roomId,
    items,
    total: items.length,
    due_count: dueCount ?? items.filter((item) => item.review_status === "due").length,
  };
}

function HookHarness({
  roomId,
  canMutate = true,
  client,
}: {
  readonly roomId: string | null;
  readonly canMutate?: boolean;
  readonly client: ThesesApiClient;
}) {
  const controller = useThesisJournal({
    roomId,
    enabled: true,
    canMutate,
    client,
  });

  if (!controller.panelProps) {
    return <div data-testid="no-room" />;
  }

  return <ThesisJournalPanel {...controller.panelProps} locale="en-US" />;
}

function makePanelEntry(overrides: Partial<ThesisPanelEntry> = {}): ThesisPanelEntry {
  return {
    ...makeThesisEntry(),
    reviewed_at: null,
    outcome_note: null,
    ...overrides,
  };
}

describe("ThesisJournalPanel and RoomInspector due-for-review cue (T1506)", () => {
  it("surfaces due-for-review theses verbatim in RoomInspector Overview and navigates to the journal tab", () => {
    const dueEntry = makePanelEntry({
      thesis_id: "ths_nvda_due",
      review_status: "due",
      review_status_label: "Due for review",
      target_review_at: "2026-12-31T14:00:00Z",
    });
    const upcomingEntry = makePanelEntry({
      thesis_id: "ths_aapl_upcoming",
      ticker: "AAPL",
      topic: "AAPL Services Mix Expansion",
      stance: "watch",
      stance_label: "Watch",
      review_status: "upcoming",
      review_status_label: "Upcoming",
      target_review_at: "2027-02-15T14:00:00Z",
    });

    render(
      <RoomInspector
        roomProfile="night_wire"
        evidence={[]}
        thesisJournalProps={{
          data: {
            room_id: "room_night_wire",
            items: [dueEntry, upcomingEntry],
            total: 2,
            due_count: 1,
          },
          loading: false,
          error: null,
          canMutate: true,
          locale: "en-US",
        }}
      />,
    );

    const dueSection = screen.getByTestId("inspector-due-theses");
    expect(within(dueSection).getByTestId("inspector-due-theses-count").textContent).toContain(
      "1 due",
    );
    expect(within(dueSection).getByText("NVDA Data-Center Margin Durability")).toBeTruthy();
    expect(within(dueSection).getAllByText("Due for review").length).toBeGreaterThanOrEqual(2);
    expect(within(dueSection).getByText("(2026-12-31T14:00:00Z)")).toBeTruthy();
    expect(
      within(dueSection).getByText(
        /GAAP gross margin falls below 70% for two consecutive quarters\./,
      ),
    ).toBeTruthy();
    // Upcoming entries must NOT appear in the Overview due-for-review cue.
    expect(within(dueSection).queryByText("AAPL Services Mix Expansion")).toBeNull();

    // Clicking "Open thesis journal" switches to the Thesis journal tab showing all entries.
    fireEvent.click(screen.getByTestId("inspector-open-thesis-journal"));
    const panel = screen.getByTestId("thesis-journal-panel");
    expect(within(panel).getByText("NVDA Data-Center Margin Durability")).toBeTruthy();
    expect(within(panel).getByText("AAPL Services Mix Expansion")).toBeTruthy();
  });

  it("enforces read-only viewer role: hides mutation buttons and shows clear read-only notice", async () => {
    const entry = makeThesisEntry();
    const client: ThesesApiClient = {
      list: vi.fn().mockResolvedValue(makeListResponse("room_night_wire", [entry])),
      create: vi.fn(),
      update: vi.fn(),
      remove: vi.fn(),
    };

    render(<HookHarness roomId="room_night_wire" canMutate={false} client={client} />);

    await waitFor(() => {
      expect(screen.getByText("NVDA Data-Center Margin Durability")).toBeTruthy();
    });

    expect(screen.getByTestId("thesis-readonly-notice").textContent).toMatch(/Read-only access/i);
    expect(screen.queryByTestId("thesis-open-create-btn")).toBeNull();
    expect(screen.queryByTestId(`thesis-edit-btn-${entry.thesis_id}`)).toBeNull();
    expect(screen.queryByTestId(`thesis-delete-btn-${entry.thesis_id}`)).toBeNull();
    expect(screen.queryByTestId(`thesis-mark-reviewed-${entry.thesis_id}`)).toBeNull();
    expect(client.create).not.toHaveBeenCalled();
    expect(client.update).not.toHaveBeenCalled();
    expect(client.remove).not.toHaveBeenCalled();
  });

  it("supports create, inline edit, mark reviewed, delete, and surfaces server mutation errors", async () => {
    const initialEntry = makeThesisEntry({
      thesis_id: "ths_nvda_0001",
      revision: 1,
      review_status: "due",
      review_status_label: "Due for review",
    });
    const createdEntry = makeThesisEntry({
      thesis_id: "ths_msft_0002",
      ticker: "MSFT",
      topic: "MSFT Azure AI Capex Payback",
      stance: "watch",
      stance_label: "Watch",
      review_status: "upcoming",
      review_status_label: "Upcoming",
      target_review_at: "2027-02-01T14:00:00Z",
    });

    let currentItems: ThesisEntry[] = [initialEntry];
    const client: ThesesApiClient = {
      list: vi.fn().mockImplementation(async () => makeListResponse("room_night_wire", currentItems)),
      create: vi.fn().mockImplementation(async () => {
        currentItems = [createdEntry, ...currentItems];
        return createdEntry;
      }),
      update: vi
        .fn()
        .mockRejectedValueOnce(
          new ThesesApiError(409, "Revision mismatch.", "stale_revision"),
        )
        .mockImplementationOnce(async (_roomId, _thesisId, req) => {
          const updated: ThesisEntry = {
            ...initialEntry,
            review_status: req.review_status ?? "reviewed",
            review_status_label: "Reviewed",
            revision: 2,
          };
          currentItems = currentItems.map((item) =>
            item.thesis_id === initialEntry.thesis_id ? updated : item,
          );
          return updated;
        }),
      remove: vi.fn().mockImplementation(async (_roomId, thesisId) => {
        currentItems = currentItems.filter((item) => item.thesis_id !== thesisId);
        return { thesis_id: thesisId, room_id: "room_night_wire", deleted: true };
      }),
    };

    render(<HookHarness roomId="room_night_wire" canMutate={true} client={client} />);

    await waitFor(() => {
      expect(screen.getByText("NVDA Data-Center Margin Durability")).toBeTruthy();
    });

    // 1. Create a new thesis entry.
    fireEvent.click(screen.getByTestId("thesis-open-create-btn"));
    const createForm = screen.getByTestId("thesis-create-form");
    fireEvent.change(within(createForm).getByLabelText("Ticker (optional)"), {
      target: { value: "msft" },
    });
    fireEvent.change(within(createForm).getByLabelText("Topic"), {
      target: { value: "MSFT Azure AI Capex Payback" },
    });
    fireEvent.change(within(createForm).getByLabelText("Thesis summary"), {
      target: { value: "Track cloud gross margin inflection." },
    });
    fireEvent.change(within(createForm).getByLabelText("Invalidation trigger"), {
      target: { value: "Azure growth decelerates below 25% YoY." },
    });
    fireEvent.change(within(createForm).getByLabelText("Target review date (UTC)"), {
      target: { value: "2027-02-01" },
    });
    fireEvent.click(screen.getByTestId("thesis-create-submit"));

    await waitFor(() => {
      expect(screen.getByText("MSFT Azure AI Capex Payback")).toBeTruthy();
    });
    expect(client.create).toHaveBeenCalledWith(
      "room_night_wire",
      expect.objectContaining({
        ticker: "MSFT",
        topic: "MSFT Azure AI Capex Payback",
        target_review_at: "2027-02-01T14:00:00Z",
      }),
      expect.any(AbortSignal),
    );

    // 2. First "Mark reviewed" hits 409 stale_revision and surfaces a clear error.
    fireEvent.click(screen.getByTestId("thesis-mark-reviewed-ths_nvda_0001"));
    await waitFor(() => {
      expect(screen.getByTestId("thesis-mutation-error").textContent).toMatch(
        /updated elsewhere/i,
      );
    });

    // 3. Retry "Mark reviewed" succeeds and updates status to Reviewed.
    fireEvent.click(screen.getByTestId("thesis-mark-reviewed-ths_nvda_0001"));
    await waitFor(() => {
      expect(screen.getByTestId("thesis-status-ths_nvda_0001").textContent).toContain("Reviewed");
    });

    // 4. Delete requires inline confirmation and removes the entry.
    fireEvent.click(screen.getByTestId("thesis-delete-btn-ths_msft_0002"));
    fireEvent.click(screen.getByTestId("thesis-confirm-delete-ths_msft_0002"));
    await waitFor(() => {
      expect(screen.queryByText("MSFT Azure AI Capex Payback")).toBeNull();
    });
  });

  it("isolates room switches: aborts in-flight requests and never flashes prior-room entries", async () => {
    const alphaEntry = makeThesisEntry({
      thesis_id: "ths_alpha_01",
      room_id: "room_alpha",
      topic: "Alpha Private Conviction",
    });
    const betaEntry = makeThesisEntry({
      thesis_id: "ths_beta_01",
      room_id: "room_beta",
      topic: "Beta Shared Conviction",
    });

    let resolveAlpha!: (value: ThesisEntryListResponse) => void;
    let alphaSignal: AbortSignal | undefined;
    const client: ThesesApiClient = {
      list: vi.fn().mockImplementation((roomId: string, _query, signal?: AbortSignal) => {
        if (roomId === "room_alpha") {
          alphaSignal = signal;
          return new Promise<ThesisEntryListResponse>((resolve) => {
            resolveAlpha = resolve;
          });
        }
        return Promise.resolve(makeListResponse("room_beta", [betaEntry]));
      }),
      create: vi.fn(),
      update: vi.fn(),
      remove: vi.fn(),
    };

    const { rerender } = render(<HookHarness roomId="room_alpha" client={client} />);
    expect(screen.getByTestId("thesis-loading")).toBeTruthy();

    // Switch immediately to room_beta while room_alpha is still in-flight.
    rerender(<HookHarness roomId="room_beta" client={client} />);
    expect(alphaSignal?.aborted).toBe(true);

    // Late resolution from room_alpha must be ignored completely.
    resolveAlpha(makeListResponse("room_alpha", [alphaEntry]));

    await waitFor(() => {
      expect(screen.getByText("Beta Shared Conviction")).toBeTruthy();
    });
    expect(screen.queryByText("Alpha Private Conviction")).toBeNull();
  });

  it("rejects malformed or unknown-key API payloads strictly in createThesesClient", async () => {
    const badFetch = vi.fn().mockResolvedValue(
      new Response(
        JSON.stringify({
          room_id: "room_night_wire",
          items: [],
          total: 0,
          due_count: 0,
          unexpected_extra_key: true,
        }),
        {
          status: 200,
          headers: { "content-type": "application/json" },
        },
      ),
    );
    const client = createThesesClient(badFetch);
    await expect(client.list("room_night_wire")).rejects.toBeInstanceOf(ApiPayloadError);
  });
});
