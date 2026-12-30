import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { TerminalQApp, TerminalQAppView } from "../../src/TerminalQApp";
import type { LastRoomState } from "../../src/hooks/useLastRoom";
import {
  NightWireWorkspace,
  NightWireWorkspaceView,
  type NightWireDeskViewState,
  type NightWireWorkspaceSnapshot,
} from "../../src/nightwire/NightWireWorkspace";
import {
  parseNightWireSnapshotText,
  type BriefingArtifact,
  type Contribution,
  type MandateUpdateResult,
  type RoomSnapshot,
  type Session,
  type SubmissionRequest,
  type SubmissionResult,
  type VerdictArtifact,
} from "../../src/nightwire/api";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const NIGHT_WIRE_SNAPSHOT_PATH = resolve(REPO_ROOT, "contracts/examples/night-wire-snapshot.json");
const BASELINE_SNAPSHOT_PATH = resolve(REPO_ROOT, "contracts/examples/room-snapshot.json");
const MANDATE_UPDATE_PATH = resolve(REPO_ROOT, "contracts/examples/mandate-update.json");
const SESSION_PATH = resolve(REPO_ROOT, "contracts/examples/session.json");
const PREFERENCES_PATH = resolve(REPO_ROOT, "contracts/examples/preferences.json");

function loadGoldenSnapshot(): RoomSnapshot {
  const raw = readFileSync(NIGHT_WIRE_SNAPSHOT_PATH, "utf8");
  return parseNightWireSnapshotText(raw, "room_night_wire");
}

function loadBaselineSnapshot(): NonNullable<LastRoomState["snapshot"]> {
  return JSON.parse(readFileSync(BASELINE_SNAPSHOT_PATH, "utf8")) as NonNullable<
    LastRoomState["snapshot"]
  >;
}

function loadGoldenMandateUpdate(): MandateUpdateResult {
  return JSON.parse(readFileSync(MANDATE_UPDATE_PATH, "utf8")) as MandateUpdateResult;
}

function loadGoldenSession(): Session {
  return JSON.parse(readFileSync(SESSION_PATH, "utf8")) as Session;
}

function loadGoldenPreferences(): Record<string, unknown> {
  return JSON.parse(readFileSync(PREFERENCES_PATH, "utf8")) as Record<string, unknown>;
}

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": contentType },
  });
}

interface ControlledSseStream {
  readonly response: Response;
  readonly pushFrame: (frame: string) => void;
  readonly close: () => void;
}

function createControlledSseResponse(): ControlledSseStream {
  const encoder = new TextEncoder();
  let streamController: ReadableStreamDefaultController<Uint8Array> | null = null;
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      streamController = controller;
    },
  });
  const response = new Response(stream, {
    status: 200,
    headers: { "Content-Type": "text/event-stream" },
  });
  return {
    response,
    pushFrame(frame: string) {
      streamController?.enqueue(encoder.encode(frame));
    },
    close() {
      try {
        streamController?.close();
      } catch {
        // Stream already closed.
      }
    },
  };
}

function createConservativeRebriefSnapshot(base: RoomSnapshot): RoomSnapshot {
  const next = structuredClone(base);
  const v1Briefing = next.artifacts.find(
    (artifact): artifact is BriefingArtifact => artifact.kind === "briefing",
  )!;
  const v1Verdict = next.artifacts.find(
    (artifact): artifact is VerdictArtifact => artifact.kind === "verdict",
  )!;
  const v1Mandate = next.artifacts.find((artifact) => artifact.kind === "mandate")!;
  const v1Book = next.artifacts.find((artifact) => artifact.kind === "book")!;

  v1Briefing.status = "superseded";
  v1Briefing.evidence_ids = [...v1Briefing.evidence_ids, "evd_missing_hist_001"];
  v1Verdict.status = "superseded";
  v1Mandate.status = "superseded";
  v1Book.status = "superseded";

  for (const contribution of next.contributions) {
    if (contribution.kind === "dispatch") {
      contribution.status = "superseded";
    }
  }

  const v2Dispatches: Contribution[] = [
    {
      contribution_id: "ctb_nw_v2_0001",
      room_id: "room_night_wire",
      order: 8,
      author: {
        principal_id: "prn_vigil_bot",
        kind: "bot",
        display_name: "Vigil",
        handle: "@risk",
      },
      kind: "dispatch",
      title: "Conservative 10% cap puts both AAPL and MSFT over limit.",
      summary: "AAPL is 12.1 pts over the 10% cap; MSFT is 4.9 pts over.",
      body: "Under the Conservative 10% single-name cap, AAPL sits 12.1 points over limit (≈\u00A0$14,750 trim) and MSFT sits 4.9 points over.",
      status: "filed",
      stance: "challenges",
      revision: 2,
      created_at: "2026-12-22T22:45:01Z",
      evidence_ids: ["evd_local_positions"],
      linked_contribution_ids: ["ctb_nw_0001"],
      latency_ms: 8000,
      latency_display: "8s",
      dissent: true,
      query: "policy: cap_check(10%) · eligible: [AAPL, MSFT, NVDA]",
    },
    {
      contribution_id: "ctb_nw_v2_0002",
      room_id: "room_night_wire",
      order: 9,
      author: {
        principal_id: "prn_atlas_bot",
        kind: "bot",
        display_name: "Atlas",
        handle: "@atlas",
      },
      kind: "dispatch",
      title: "Cap first, keep the thesis size-bounded.",
      summary: "Under a 10% cap the trim is immediate rather than opportunistic.",
      body: "Conservative mandate shifts the discipline from trimming into strength to capping immediately before 06 Jan.",
      status: "filed",
      stance: "supports",
      revision: 2,
      created_at: "2026-12-22T22:45:02Z",
      evidence_ids: ["evd_local_positions", "evd_finnhub_quote"],
      linked_contribution_ids: ["ctb_nw_0001", "ctb_nw_v2_0001"],
      latency_ms: 6000,
      latency_display: "6s",
      dissent: false,
      query: "derived: lede · policy: mandate(conservative)",
    },
  ];

  const v2Briefing: BriefingArtifact = {
    ...structuredClone(v1Briefing),
    artifact_id: "brief_nw_0002",
    revision: 2,
    version: 2,
    status: "current",
    supersedes: v1Briefing.artifact_id,
    created_at: "2026-12-22T22:45:02Z",
    title: "Cap AAPL immediately under the 10% conservative limit.",
    lede: "Apple is 22.1% of the book — 12.1 points over the 10% conservative single-name cap. Trim down to 10% before the 06 Jan print.",
    contribution_ids: ["ctb_nw_v2_0001", "ctb_nw_v2_0002"],
    evidence_ids: ["evd_local_positions", "evd_finnhub_quote"],
  };

  const v2Verdict: VerdictArtifact = {
    ...structuredClone(v1Verdict),
    artifact_id: "verdict_nw_0002",
    revision: 2,
    status: "current",
    created_at: "2026-12-22T22:45:02Z",
    verdict: "CAP NOW — −12.1 pts to 10% · ≈\u00A0$14,750 before 06 Jan print.",
    verdict_code: "cap_now",
    stance_label: "CAP NOW",
    move_summary: "−12.1 pts to 10% · ≈\u00A0$14,750",
    window_label: "before 06 Jan print",
    foot_note: "12 sources · conservative 10% cap · high confidence",
  };

  const v2Mandate = {
    ...structuredClone(v1Mandate),
    artifact_id: "mandate_nw_0002",
    revision: 2,
    status: "current" as const,
    risk_band: "conservative",
    summary: "Conservative · 10% cap · 10Y · US+DM",
    cap: {
      max_weight_pct: 10.0,
      cap_label: "Single-name cap",
      cap_status: "above_cap" as const,
      cap_detail: "AAPL 22.1% — 12.1 pts over the 10% single-name cap",
    },
  };

  const v2Book = {
    ...structuredClone(v1Book),
    artifact_id: "book_nw_0002",
    revision: 2,
    status: "current" as const,
    cap_status: {
      status: "over" as const,
      text: "AAPL 22.1% — 12.1 pts over the 10% single-name cap",
      symbol: "AAPL",
      weight_pct: 22.1,
      cap_pct: 10.0,
      over_pts: 12.1,
    },
  };

  next.revision = 9;
  next.room.revision = 9;
  next.watermark = {
    event_seq: 50,
    captured_at: "2026-12-22T22:45:02Z",
  };
  next.contributions = [...next.contributions, ...v2Dispatches];
  next.artifacts = [...next.artifacts, v2Mandate, v2Book, v2Briefing, v2Verdict];
  next.counts = {
    ...next.counts,
    dispatches: 2,
    dissent_items: 1,
  };
  return next;
}

function makeFiledSubmissionResult(
  submissionId: string,
  golden: RoomSnapshot,
  revision = golden.revision,
): SubmissionResult {
  const firstDispatch = golden.contributions.find(
    (contribution) => contribution.kind === "dispatch",
  )!;
  return {
    submission_id: submissionId,
    room_id: golden.room.room_id,
    status: "filed",
    scope_explanation: null,
    revision,
    filing: {
      ...golden.filing!,
      submission_id: submissionId,
    },
    lede: "Apple is 22.1% of the book.",
    dispatches: [
      {
        contribution_id: firstDispatch.contribution_id,
        author: firstDispatch.author,
        title: firstDispatch.title,
        summary: firstDispatch.summary,
        stance: firstDispatch.stance ?? "supports",
      },
    ],
    artifact_ids: ["brief_nw_0001"],
    generated_at: "2026-12-22T22:42:11Z",
  };
}

function makeDeskState(overrides: Partial<NightWireDeskViewState> = {}): NightWireDeskViewState {
  return {
    status: "ready",
    session: null,
    snapshot: null,
    revision: null,
    currentBriefing: null,
    briefingVersions: [],
    currentMandate: null,
    currentBook: null,
    currentLedger: null,
    currentVerdict: null,
    isSubmitting: false,
    isUpdatingMandate: false,
    isRebriefing: false,
    lastSubmissionResult: null,
    error: null,
    submissionProblem: null,
    mandateProblem: null,
    refresh: vi.fn(async () => null),
    submitPrompt: vi.fn(async () => {
      throw new Error("submitPrompt not stubbed");
    }),
    updateMandate: vi.fn(async () => {
      throw new Error("updateMandate not stubbed");
    }),
    clearSubmissionProblem: vi.fn(),
    clearMandateProblem: vi.fn(),
    ...overrides,
  };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("Night Wire workspace integration, version history, and recovery states (T611)", () => {
  it("keeps Night Wire workspace components free of direct fetch/EventSource transport calls", () => {
    for (const relPath of [
      "src/TerminalQApp.tsx",
      "src/nightwire/NightWireWorkspace.tsx",
      "src/nightwire/BriefingHistoryBar.tsx",
      "src/nightwire/states.tsx",
    ]) {
      const source = readFileSync(resolve(WEB_ROOT, relPath), "utf8");
      expect(source).not.toMatch(/\bfetch\s*\(|\bnew\s+EventSource\b/);
    }
  });

  it("mounts NightWireWorkspace via unmocked useLastRoom in TerminalQApp with session handle, book prefill, scenario chips, @agent addressing, and presentation-only roster filtering (AC 1, F1, F2)", async () => {
    const golden = loadGoldenSnapshot();
    const goldenSession = loadGoldenSession();
    const goldenPreferences = loadGoldenPreferences();
    const sse = createControlledSseResponse();
    const submittedBodies: Array<Record<string, unknown>> = [];

    const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/preferences")) {
        return jsonResponse(goldenPreferences, 200);
      }
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/events")) {
        return sse.response;
      }
      if (url.endsWith("/submissions") && init?.method === "POST") {
        const parsed = JSON.parse(String(init.body)) as Record<string, unknown>;
        submittedBodies.push(parsed);
        const submissionId = `sub_test_${submittedBodies.length}`;
        return jsonResponse(makeFiledSubmissionResult(submissionId, golden), 200);
      }
      if (url.endsWith("/snapshot")) {
        return jsonResponse(golden, 200);
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    // Unmocked production path: TerminalQApp -> useLastRoom -> NightWireWorkspace -> useNightWireDesk
    render(<TerminalQApp productName="TerminalQ" />);

    // Wait for unmocked useLastRoom + /api/v1/session hydration to mount NightWireWorkspace
    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
      expect(document.querySelector(".nightwire-session-meta")?.textContent?.includes(goldenSession.session_id)).toBeTruthy();
    });

    // Show the session identifier once in session details (F2).
    expect(screen.getByRole("heading", { level: 1, name: "TerminalQ" })).toBeTruthy();
    expect(screen.getByText("Synthetic demo")).toBeTruthy();
    expect(screen.getAllByText(new RegExp(goldenSession.session_id))).toHaveLength(1);

    // DeskRail
    const deskRail = screen.getByRole("complementary", { name: "The desk" });
    expect(within(deskRail).getByText("5 AGENTS")).toBeTruthy();
    expect(within(deskRail).getByText("All specialists")).toBeTruthy();
    expect(within(deskRail).getByText("VIGIL")).toBeTruthy();
    expect(within(deskRail).getByText("MARA")).toBeTruthy();
    expect(deskRail.textContent).toContain(goldenSession.session_id);

    // Center Wire: Question, LedeCard + Verdict Strip + Dissent, DispatchStack, AskZone
    const wire = screen.getByRole("main", { name: "The wire" });
    expect(wire.getAttribute("data-workspace-state")).toBe("ready");
    expect(within(wire).getByText("How exposed am I to AAPL into the earnings print?")).toBeTruthy();
    expect(
      within(wire).getByText("−7.1 pts to 15% · ≈\u00A0$8,650", {
        normalizer: (value) => value,
      }),
    ).toBeTruthy();
    expect(within(wire).getByText("into strength, before 06 Jan")).toBeTruthy();
    expect(within(wire).getByText("5 filed · 1 dissent")).toBeTruthy();

    // Right Rail: MandatePanel, BookPanel, LedgerPanel
    const sideRail = screen.getByRole("complementary", { name: "Mandate, portfolio and sources" });
    expect(within(sideRail).getByText("Balanced · 15% cap · 10Y · US+DM")).toBeTruthy();
    expect(within(sideRail).getByText("AAPL 22.1% — 7.1 pts over the 15% single-name cap")).toBeTruthy();
    expect(within(sideRail).getByText("Target 84% eq · 15% FI · 1% cash")).toBeTruthy();
    expect(within(sideRail).getByText("12 sources · 1 conflict")).toBeTruthy();
    expect(within(sideRail).getByText("Synthetic demo · not advice.")).toBeTruthy();

    // Presentation-only roster filtering changes visible dispatches with zero network requests and unchanged counts
    const callsBeforeFilter = fetchMock.mock.calls.length;
    const vigilRow = within(deskRail).getByRole("button", { name: /VIGIL/i });
    fireEvent.click(vigilRow);

    expect(vigilRow.getAttribute("aria-pressed")).toBe("true");
    expect(within(screen.getByRole("banner")).getByText("Filter · VIGIL")).toBeTruthy();
    expect(within(wire).getByText("5 filed · 1 dissent")).toBeTruthy();
    expect(
      within(wire).getByText("22.1% is not a position size; it is a thesis with no brake."),
    ).toBeTruthy();
    expect(
      within(wire).queryByText("Rates are not the headwind; the dollar is the quiet one."),
    ).toBeNull();
    expect(fetchMock.mock.calls.length).toBe(callsBeforeFilter);

    // Book-row click populates AskZone and focuses input WITHOUT auto-submitting
    const nvdaBtn = within(sideRail).getByRole("button", { name: "Brief the desk on NVDA" });
    fireEvent.click(nvdaBtn);
    const askInput = screen.getByLabelText("Ask the desk") as HTMLInputElement;
    expect(askInput.value).toBe("Brief the desk on NVDA.");
    expect(document.activeElement).toBe(askInput);
    expect(submittedBodies).toHaveLength(0);

    // @agent addressing populates addressed_principal_ids independently of active VIGIL display filter (D010)
    fireEvent.change(askInput, { target: { value: "@macro check 10Y yields" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => expect(submittedBodies).toHaveLength(1));
    expect(submittedBodies[0]?.prompt).toBe("@macro check 10Y yields");
    expect(submittedBodies[0]?.addressed_principal_ids).toEqual(["prn_mara_bot"]);
    expect(typeof submittedBodies[0]?.idempotency_key).toBe("string");

    await waitFor(() => expect(askInput.value).toBe(""));

    // Escape clears active roster filter without wiping typed ask draft text
    fireEvent.change(askInput, { target: { value: "keep my draft" } });
    fireEvent.keyDown(document, { key: "Escape" });
    expect(vigilRow.getAttribute("aria-pressed")).toBe("false");
    expect(screen.queryByText("Filter · VIGIL")).toBeNull();
    expect(within(deskRail).getByRole("button", { name: "All specialists" }).getAttribute("aria-pressed")).toBe("true");
    expect(askInput.value).toBe("keep my draft");

    // Scenario chip submits with starter_id
    fireEvent.click(screen.getByRole("button", { name: "Portfolio drift" }));
    await waitFor(() => expect(submittedBodies).toHaveLength(2));
    expect(submittedBodies[1]?.starter_id).toBe("str_portfolio_drift");
    expect(submittedBodies[1]?.prompt).toBe("Where has the book drifted from the mandate?");
    await waitFor(() => expect(askInput.closest("form")!.querySelector("[aria-busy=true]")).toBeNull());
    expect(askInput.value).toBe("keep my draft");

    sse.close();
  });

  it("keeps a newer draft when the first question finishes, even after retyping the same text", async () => {
    const snapshot = loadGoldenSnapshot();
    let finish!: (result: SubmissionResult) => void;
    const submitPrompt = vi.fn(() => new Promise<SubmissionResult>((resolve) => { finish = resolve; }));
    const desk = makeDeskState({ snapshot, submitPrompt });
    render(<NightWireWorkspaceView productName="TerminalQ" desk={desk} />);
    const input = screen.getByLabelText("Ask the desk") as HTMLInputElement;
    const first = "  AAPL earnings  ";
    fireEvent.change(input, { target: { value: first } });
    fireEvent.submit(input.closest("form")!);
    await waitFor(() => expect(submitPrompt).toHaveBeenCalledTimes(1));

    fireEvent.change(input, { target: { value: "" } });
    fireEvent.change(input, { target: { value: first } });
    await act(async () => { finish(makeFiledSubmissionResult("sub_delayed", snapshot)); });
    expect(input.value).toBe(first);
    expect(submitPrompt).toHaveBeenCalledTimes(1);
  });

  it("moves focus into standalone mobile panels when there are no mode tabs", async () => {
    const stream = createControlledSseResponse();
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(stream.response));
    render(<NightWireWorkspace roomId="room_night_wire" initialSnapshot={loadGoldenSnapshot()}
      initialSession={loadGoldenSession()} />);

    for (const [button, panel] of [
      ["Open desk and rooms", "The desk"],
      ["Inspector", "Mandate, portfolio and sources"],
    ] as const) {
      fireEvent.click(screen.getByRole("button", { name: button }));
      const region = screen.getByRole("complementary", { name: panel });
      await waitFor(() => expect(document.activeElement).toBe(region));
      fireEvent.keyDown(region, { key: "Escape" });
      await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("main")));
    }
    stream.close();
  });

  it("preserves legacy foundation NightWireShell rendering in TerminalQAppView for baseline snapshots", () => {
    render(
      <TerminalQAppView
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: loadBaselineSnapshot(),
          notice: null,
        }}
      />,
    );

    expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy();
    expect(screen.getByText("brief_0001")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Provenance" }));
    expect(screen.getByText("evd_filing_001")).toBeTruthy();
  });

  it("transitions cleanly through live SSE mandate re-briefing into v2 and exposes preserved v1 history, comparison, and missing provenance links in BriefingHistoryBar (AC 2, F7)", async () => {
    const v1Snapshot = loadGoldenSnapshot();
    const v2Snapshot = createConservativeRebriefSnapshot(v1Snapshot);
    const goldenSession = loadGoldenSession();
    const sse = createControlledSseResponse();
    let currentServerSnapshot = v1Snapshot;
    const mandateRequests: Array<Record<string, unknown>> = [];

    const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/events")) {
        return sse.response;
      }
      if (url.endsWith("/mandate") && init?.method === "PATCH") {
        const parsed = JSON.parse(String(init.body)) as Record<string, unknown>;
        mandateRequests.push(parsed);
        const mandateResult = loadGoldenMandateUpdate();
        return jsonResponse(
          {
            ...mandateResult,
            mandate: {
              ...mandateResult.mandate,
              artifact_id: "mandate_nw_0002",
              revision: 2,
              risk_band: "conservative",
              summary: "Conservative · 10% cap · 10Y · US+DM",
            },
            room_revision: 9,
            changed: true,
            rebrief_status: "queued",
            briefing_artifact_id: "brief_nw_0002",
          },
          200,
        );
      }
      if (url.endsWith("/snapshot")) {
        return jsonResponse(currentServerSnapshot, 200);
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <NightWireWorkspace
        roomId="room_night_wire"
        initialSnapshot={v1Snapshot}
        initialSession={goldenSession}
        pollingIntervalMs={60_000}
      />,
    );

    // No history bar when only v1 exists
    expect(screen.queryByRole("region", { name: "Briefing version history" })).toBeNull();
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();

    // Change Risk band select from balanced -> conservative
    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    riskSelect.focus();
    fireEvent.change(riskSelect, { target: { value: "conservative" } });

    await waitFor(() => expect(mandateRequests).toHaveLength(1));
    expect(mandateRequests[0]?.risk_band).toBe("conservative");
    expect(mandateRequests[0]?.expected_revision).toBe(8);

    // Wire enters re-briefing state while preserving prior lede and dispatches
    await waitFor(() => {
      expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-workspace-state")).toBe(
        "rebriefing",
      );
    });
    expect(screen.getByText("Updating the brief…")).toBeTruthy();
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();

    // Server commits v2 and emits live SSE mandate.updated + artifact.published frames
    currentServerSnapshot = v2Snapshot;
    await act(async () => {
      sse.pushFrame(
        `id: 49\nevent: mandate.updated\ndata: ${JSON.stringify({
          event_id: "evt_mandate_49",
          room_id: "room_night_wire",
          room_seq: 49,
          event_type: "mandate.updated",
          entity_id: "mandate_nw_0002",
          entity_revision: 2,
          cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_49" },
          occurred_at: "2026-12-22T22:45:01Z",
          payload: {
            artifact_id: "mandate_nw_0002",
            revision: 2,
            risk_band: "conservative",
            horizon: "10y",
            coverage: "usdm",
            summary: "Conservative · 10% cap · 10Y · US+DM",
            rebrief_status: "queued",
            superseded_artifact_id: "mandate_nw_0001",
            briefing_artifact_id: "brief_nw_0002",
          },
        })}\n\n`,
      );
      sse.pushFrame(
        `id: 50\nevent: artifact.published\ndata: ${JSON.stringify({
          event_id: "evt_brief_50",
          room_id: "room_night_wire",
          room_seq: 50,
          event_type: "artifact.published",
          entity_id: "brief_nw_0002",
          entity_revision: 2,
          cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_50" },
          occurred_at: "2026-12-22T22:45:02Z",
          payload: {
            artifact_id: "brief_nw_0002",
            artifact_kind: "briefing",
            revision: 2,
            version: 2,
            status: "current",
          },
        })}\n\n`,
      );
    });

    // Wire converges cleanly to v2 (Conservative CAP NOW)
    await waitFor(() => {
      expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-workspace-state")).toBe(
        "ready",
      );
      expect(screen.getByText("CAP NOW")).toBeTruthy();
      const updates = document.querySelector('[data-nightwire-live-region="workspace"]');
      expect(updates?.textContent).toContain("Briefing v2 published: CAP NOW.");
      expect(updates?.textContent).toContain("Conservative · 10% cap · 10Y · US+DM");
    });
    expect(
      screen.getByText("−12.1 pts to 10% · ≈\u00A0$14,750", {
        normalizer: (value) => value,
      }),
    ).toBeTruthy();
    expect(screen.getByText("Conservative 10% cap puts both AAPL and MSFT over limit.")).toBeTruthy();
    expect(screen.getByText("AAPL 22.1% — 12.1 pts over the 10% single-name cap")).toBeTruthy();

    // BriefingHistoryBar lets reader compare preserved v1 alongside active v2 and surfaces missing provenance IDs (F7)
    const historyBar = screen.getByRole("region", { name: "Briefing version history" });
    const compareButton = within(historyBar).getByRole("button", { name: "Compare v1" });
    fireEvent.click(compareButton);

    const compareRegion = within(historyBar).getByRole("region", {
      name: "Preserved briefing v1 comparison",
    });
    expect(compareRegion.textContent).toContain("HOLD & TRIM");
    expect(compareRegion.textContent).toContain("5 preserved");
    expect(compareRegion.textContent).toContain("LOCAL · POSITIONS");
    expect(compareRegion.textContent).toContain("Missing source · evd_missing_hist_001");

    // Switching to preserved v1 restores historical v1 lede, verdict, dispatches, and evidence
    fireEvent.click(within(historyBar).getByRole("button", { name: "Version 1" }));
    expect(screen.getByText("v1 · superseded")).toBeTruthy();
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    expect(screen.getByText("Rates are not the headwind; the dollar is the quiet one.")).toBeTruthy();
    expect(
      screen.queryByText("Conservative 10% cap puts both AAPL and MSFT over limit."),
    ).toBeNull();

    // Expand historical evidence chip from v1
    const v1EvidenceChip = screen.getAllByRole("button", { name: "FRED · DGS10" })[0]!;
    fireEvent.click(v1EvidenceChip);
    expect(screen.getByText(/10-year Treasury 4\.02%/)).toBeTruthy();

    // Return to current v2
    fireEvent.click(within(historyBar).getByRole("button", { name: /Return to current \(v2\)/ }));
    expect(screen.getByText("CAP NOW")).toBeTruthy();
    expect(screen.getByText("Conservative 10% cap puts both AAPL and MSFT over limit.")).toBeTruthy();

    sse.close();
  });

  it("announces progress only once across the request and active filing", () => {
    const snapshot = loadGoldenSnapshot();
    const sending = makeDeskState({ snapshot, isSubmitting: true });
    const filing = makeDeskState({
      snapshot: {
        ...snapshot,
        contributions: snapshot.contributions.map((item) =>
          item.kind === "dispatch" ? { ...item, status: "filing" } : item,
        ),
      },
    });
    vi.useFakeTimers();
    try {
      const { rerender } = render(<NightWireWorkspaceView productName="TerminalQ" desk={sending} />);
      const updates = document.querySelector('[data-nightwire-live-region="workspace"]');
      act(() => { vi.advanceTimersByTime(500); });
      expect(updates?.textContent).toBe("The desk is reading your question.");
      // Only the final filter state should be spoken if keys arrive in one batch.
      const vigil = document.querySelector('button[data-agent="VIGIL"]')!;
      fireEvent.click(vigil);
      fireEvent.click(vigil);
      fireEvent.click(vigil);
      expect(vigil.getAttribute("aria-pressed")).toBe("true");
      act(() => { vi.advanceTimersByTime(1); });
      rerender(<NightWireWorkspaceView productName="TerminalQ" desk={filing} />);
      act(() => { vi.advanceTimersByTime(500); });
      expect(updates?.textContent).toBe("Filtered dispatches to VIGIL.");
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([100, 300, 375])("keeps the published verdict when SSE completes %i ms into a retry", (delay) => {
    const snapshot = loadGoldenSnapshot();
    const sending = makeDeskState({
      snapshot: { ...snapshot, contributions: [], artifacts: [], filing: undefined },
      isSubmitting: true,
    });
    const published = makeDeskState({
      snapshot,
      currentBriefing: snapshot.artifacts.find((a) => a.kind === "briefing")!,
      currentVerdict: snapshot.artifacts.find((a) => a.kind === "verdict")!,
      isSubmitting: true,
    });
    vi.useFakeTimers();
    try {
      const { rerender } = render(<NightWireWorkspaceView productName="TerminalQ" desk={sending} />);
      const updates = document.querySelector('[data-nightwire-live-region="workspace"]');
      // An inline validation error leaves the previous progress message in place.
      act(() => { vi.advanceTimersByTime(500); });
      const rejected = makeDeskState({
        snapshot: sending.snapshot,
        submissionProblem: {
          status: 400,
          code: "validation_error",
          title: "Invalid question",
          detail: "Please edit the question.",
          type: "about:blank",
          instance: "",
        },
      });
      rerender(<NightWireWorkspaceView productName="TerminalQ" desk={rejected} />);
      rerender(<NightWireWorkspaceView productName="TerminalQ" desk={sending} />);
      act(() => { vi.advanceTimersByTime(delay); });
      rerender(<NightWireWorkspaceView productName="TerminalQ" desk={published} />);
      fireEvent.click(document.querySelector('button[data-agent="VIGIL"]')!);
      act(() => { vi.advanceTimersByTime(500); });
      expect(updates?.textContent).toBe("Briefing v1 published: HOLD & TRIM. Filtered dispatches to VIGIL.");
    } finally {
      vi.useRealTimers();
    }
  });

  it("renders distinct first-paint skeleton, idle desk, convening, scope-sheet, failed-thread, and panel-isolated retry states with batched aria-live announcements that never steal focus (AC 3)", async () => {
    const golden = loadGoldenSnapshot();

    // 1. First-paint loading skeleton
    const loadingDesk = makeDeskState({ status: "loading", snapshot: null });
    const { rerender } = render(
      <NightWireWorkspaceView productName="TerminalQ" desk={loadingDesk} />,
    );
    const wire = screen.getByRole("main", { name: "The wire" });
    expect(wire.getAttribute("data-workspace-state")).toBe("loading");
    expect(document.querySelector('[data-nightwire-state="loading"]')).not.toBeNull();
    expect(screen.getByLabelText("Ask the desk").hasAttribute("disabled")).toBe(true);

    // 2. Idle desk state (room ready, no briefing/dispatches yet)
    const idleSnapshot: NightWireWorkspaceSnapshot = {
      ...structuredClone(golden),
      contributions: [],
      artifacts: golden.artifacts.filter(
        (artifact) => artifact.kind !== "briefing" && artifact.kind !== "verdict",
      ),
      counts: {
        ...golden.counts,
        contributions: 0,
        messages: 0,
        dispatches: 0,
        syntheses: 0,
      },
      filing: undefined,
    };
    const idleDesk = makeDeskState({
      status: "ready",
      snapshot: idleSnapshot,
      revision: idleSnapshot.revision,
      currentMandate: golden.artifacts.find((a) => a.kind === "mandate") ?? null,
      currentBook: golden.artifacts.find((a) => a.kind === "book") ?? null,
      currentLedger: golden.artifacts.find((a) => a.kind === "ledger") ?? null,
    });
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={idleDesk} />);
    expect(wire.getAttribute("data-workspace-state")).toBe("idle");
    expect(screen.getByRole("region", { name: "Idle desk" })).toBeTruthy();
    expect(
      screen.getByText("What would you like to research?"),
    ).toBeTruthy();

    // Focus the ask input and verify subsequent state transitions & polite live announcements NEVER steal focus
    const askInput = screen.getByLabelText("Ask the desk") as HTMLInputElement;
    askInput.focus();
    expect(document.activeElement).toBe(askInput);

    // 3. Convening state ("Reviewing your question…") + Ledger pending
    const conveningDesk = makeDeskState({
      ...idleDesk,
      isSubmitting: true,
      currentLedger: null,
    });
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={conveningDesk} />);
    expect(wire.getAttribute("data-workspace-state")).toBe("convening");
    expect(document.querySelector('[data-nightwire-state="convening"]')).not.toBeNull();
    expect(screen.getAllByText("Reviewing your question…").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("Waiting for sources…")).toBeTruthy();
    expect(document.activeElement).toBe(askInput);

    const liveRegion = document.querySelector('[data-nightwire-live-region="workspace"]');
    expect(liveRegion?.getAttribute("aria-live")).toBe("polite");
    expect(liveRegion?.getAttribute("aria-atomic")).toBe("true");
    // Orca handles a status bar as a UI update before checking for live text.
    expect(liveRegion?.getAttribute("role")).not.toBe("status");
    expect(liveRegion?.closest('[aria-busy="true"]')).toBeNull();
    await waitFor(() => {
      expect(liveRegion?.textContent).toContain("The desk is reading your question.");
    });
    expect(document.activeElement).toBe(askInput);

    // 4. Honest unmatched-prompt scope-sheet (D007)
    const scopeExplanation =
      "This synthetic Night Wire desk only covers AAPL · earnings, Portfolio drift, and NVDA · the print across ATLAS, MARA, VIGIL, QUILL, and LEDGER.";
    const scopeDesk = makeDeskState({
      ...idleDesk,
      lastSubmissionResult: {
        submission_id: "sub_scope_1",
        room_id: "room_night_wire",
        status: "unsupported",
        scope_explanation: scopeExplanation,
        revision: idleSnapshot.revision,
        filing: {
          submission_id: "sub_scope_1",
          room_id: "room_night_wire",
          status: "unsupported",
          steps: [],
          started_at: "2026-12-22T22:46:00Z",
          completed_at: "2026-12-22T22:46:00Z",
          scope_explanation: scopeExplanation,
        },
        dispatches: [],
        artifact_ids: [],
        lede: null,
        generated_at: "2026-12-22T22:46:00Z",
      },
    });
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={scopeDesk} />);
    expect(wire.getAttribute("data-workspace-state")).toBe("scope-sheet");
    expect(document.querySelector('[data-nightwire-state="scope-sheet"]')).not.toBeNull();
    expect(screen.getByLabelText("Synthetic demo coverage").closest("[aria-live]")).toBeNull();
    expect(screen.getByText(scopeExplanation)).toBeTruthy();
    expect(screen.getByText(/No market analysis was generated\./)).toBeTruthy();
    await waitFor(() => {
      expect(liveRegion?.textContent).toContain("outside the demo");
    });
    expect(document.activeElement).toBe(askInput);

    // 5. Failed-thread recovery card with retry
    const failedDesk = makeDeskState({
      ...idleDesk,
      submissionProblem: {
        type: "https://terminalq.local/problems/service-unavailable",
        title: "Desk filing failed",
        status: 503,
        detail: "Synthetic desk worker timed out before filing dispatches.",
        code: "desk_unavailable",
        instance: "/api/v1/rooms/room_night_wire/submissions",
      },
    });
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={failedDesk} />);
    expect(wire.getAttribute("data-workspace-state")).toBe("failed");
    expect(document.querySelector('[data-nightwire-state="failed"]')).not.toBeNull();
    expect(screen.getByText("Brief unavailable")).toBeTruthy();
    expect(screen.getByText("Desk filing failed")).toBeTruthy();
    expect(
      screen.getByText("Synthetic desk worker timed out before filing dispatches."),
    ).toBeTruthy();
    await waitFor(() => {
      expect(liveRegion?.textContent).toContain("Desk filing failed.");
    });
    expect(document.activeElement).toBe(askInput);

    // A second fast failure still needs a new live-region mutation.
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={conveningDesk} />);
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={failedDesk} />);
    await waitFor(() => expect(liveRegion?.textContent).toBe(""));
    await waitFor(() => expect(liveRegion?.textContent).toContain("Desk filing failed."));

    fireEvent.click(screen.getByRole("button", { name: "Retry filing" }));
    expect(failedDesk.refresh).toHaveBeenCalledTimes(1);

    // A published snapshot supersedes a failure queued in the same turn.
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={conveningDesk} />);
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={failedDesk} />);

    // 6. Isolated panel error with panel-scoped retry (siblings + wire stay readable)
    const onRetryPanel = vi.fn();
    const readyDesk = makeDeskState({
      status: "ready",
      snapshot: golden,
      revision: golden.revision,
      currentBriefing: golden.artifacts.find((a) => a.kind === "briefing") ?? null,
      briefingVersions: golden.artifacts.filter((a) => a.kind === "briefing"),
      currentMandate: golden.artifacts.find((a) => a.kind === "mandate") ?? null,
      currentBook: golden.artifacts.find((a) => a.kind === "book") ?? null,
      currentLedger: golden.artifacts.find((a) => a.kind === "ledger") ?? null,
      currentVerdict: golden.artifacts.find((a) => a.kind === "verdict") ?? null,
    });
    rerender(
      <NightWireWorkspaceView
        productName="TerminalQ"
        desk={readyDesk}
        panelErrors={{
          book: {
            type: "https://terminalq.local/problems/book-unavailable",
            title: "Book unavailable",
            status: 503,
            detail: "Holdings snapshot failed to hydrate.",
            code: "book_unavailable",
            instance: "/api/v1/rooms/room_night_wire/snapshot",
          },
        }}
        onRetryPanel={onRetryPanel}
      />,
    );

    await waitFor(() => expect(liveRegion?.textContent).toBe("Briefing v1 published: HOLD & TRIM."));
    // Center Wire, Mandate, and Ledger remain fully rendered
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    expect(screen.getByText("Balanced · 15% cap · 10Y · US+DM")).toBeTruthy();
    expect(screen.getByText("12 sources · 1 conflict")).toBeTruthy();

    // Book panel shows isolated error + panel-scoped retry
    const bookErrorPanel = document.querySelector('[data-nightwire-state="panel-error"][data-panel="book"]');
    expect(bookErrorPanel).not.toBeNull();
    expect(within(bookErrorPanel as HTMLElement).getByText("Holdings snapshot failed to hydrate.")).toBeTruthy();
    fireEvent.click(within(bookErrorPanel as HTMLElement).getByRole("button", { name: "Retry Portfolio" }));
    expect(onRetryPanel).toHaveBeenCalledTimes(1);
    expect(onRetryPanel).toHaveBeenCalledWith("book");
  });

  it.each(["typed", "starter"])("retries a %s question after 503, refreshes on 409, and recovers from validation and scope errors", async (source) => {
    const golden = loadGoldenSnapshot();
    const goldenSession = loadGoldenSession();
    const sse = createControlledSseResponse();
    const receivedRequests: Array<{
      idempotency_key: string;
      prompt: string;
      expected_revision?: number;
    }> = [];
    let attempt = 0;
    let currentServerSnapshot = golden;

    const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/events")) {
        return sse.response;
      }
      if (url.endsWith("/submissions") && init?.method === "POST") {
        attempt += 1;
        const parsed = JSON.parse(String(init.body)) as {
          idempotency_key: string;
          prompt: string;
          expected_revision?: number;
        };
        receivedRequests.push(parsed);

        if (attempt === 1) {
          // 1. 400 validation error
          return jsonResponse(
            {
              type: "https://terminalq.local/problems/validation-error",
              title: "Validation failed",
              status: 400,
              detail:
                "Request validation failed; field identifiers and safe messages are listed in errors.",
              code: "validation_error",
              instance: "/api/v1/rooms/room_night_wire/submissions",
              errors: [
                {
                  field: "prompt",
                  code: "invalid_value",
                  message: "Prompt rejected by server validation.",
                },
              ],
            },
            400,
            "application/problem+json",
          );
        }
        if (attempt === 2) {
          // 2. Unsupported scope sheet
          return jsonResponse(
            {
              submission_id: "sub_unsupported_001",
              room_id: "room_night_wire",
              status: "unsupported",
              scope_explanation:
                "Outside synthetic demo scenarios; pick AAPL · earnings, Portfolio drift, or NVDA · the print.",
              revision: golden.revision,
              filing: {
                submission_id: "sub_unsupported_001",
                room_id: "room_night_wire",
                status: "unsupported",
                steps: [],
                started_at: "2026-12-22T22:43:00Z",
                completed_at: "2026-12-22T22:43:00Z",
                scope_explanation:
                  "Outside synthetic demo scenarios; pick AAPL · earnings, Portfolio drift, or NVDA · the print.",
              },
              lede: null,
              dispatches: [],
              artifact_ids: [],
              generated_at: "2026-12-22T22:43:00Z",
            } satisfies SubmissionResult,
            200,
          );
        }
        if (attempt === 3) {
          // 3. 503 transient failure after unsupported
          return jsonResponse(
            {
              type: "https://terminalq.local/problems/unavailable",
              title: "Service unavailable",
              status: 503,
              detail: "The store is temporarily unavailable.",
              code: "store_unavailable",
              instance: "/api/v1/rooms/room_night_wire/submissions",
            },
            503,
            "application/problem+json",
          );
        }
        if (attempt === 4) {
          // 4. Retry succeeds with same idempotency_key
          return jsonResponse(makeFiledSubmissionResult("sub_retry_ok", golden), 200);
        }
        if (attempt === 5) {
          // 5. 409 stale revision conflict -> advances server snapshot revision to 9
          const advanced = structuredClone(golden);
          advanced.revision = 9;
          advanced.room.revision = 9;
          advanced.watermark.event_seq = 49;
          currentServerSnapshot = advanced;
          return jsonResponse(
            {
              type: "https://terminalq.local/problems/submission-conflict",
              title: "Conflict",
              status: 409,
              detail: "The submission could not be accepted because of a conflict.",
              code: "stale_revision",
              instance: "/api/v1/rooms/room_night_wire/submissions",
            },
            409,
            "application/problem+json",
          );
        }
        return jsonResponse(makeFiledSubmissionResult("sub_409_recovered", currentServerSnapshot, 9), 200);
      }
      if (url.endsWith("/snapshot")) {
        return jsonResponse(currentServerSnapshot, 200);
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <NightWireWorkspace
        roomId="room_night_wire"
        initialSnapshot={golden}
        initialSession={goldenSession}
      />,
    );

    const askInput = screen.getByLabelText("Ask the desk") as HTMLInputElement;

    // 1. 400 validation error stays inline in AskZone, preserves draft, and keeps LedeCard intact
    fireEvent.change(askInput, { target: { value: "invalid prompt draft" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => {
      expect(screen.getByText(/Prompt rejected by server validation\./)).toBeTruthy();
    });
    expect(askInput.value).toBe("invalid prompt draft");
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();

    // 2. Unsupported scope sheet preserves the reader's askDraft so they can refine it (F5)
    fireEvent.change(askInput, { target: { value: "What about Bitcoin?" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => {
      expect(screen.getByText(/Outside synthetic demo scenarios/)).toBeTruthy();
    });
    expect(askInput.value).toBe("What about Bitcoin?");

    // 3. A starter uses its own prompt even when the reader has a draft.
    fireEvent.change(askInput, { target: { value: "Check AAPL cap" } });
    if (source === "starter") {
      fireEvent.click(screen.getByRole("button", { name: "Portfolio drift" }));
    } else {
      fireEvent.submit(askInput.closest("form")!);
    }

    await waitFor(() => {
      expect(screen.getByText("The store is temporarily unavailable.")).toBeTruthy();
    });

    // Retry filing reuses exact same idempotency_key (attempt 4)
    fireEvent.click(screen.getByRole("button", { name: "Retry filing" }));
    await waitFor(() => expect(receivedRequests).toHaveLength(4));
    expect(receivedRequests[2]?.prompt).toBe(
      source === "starter" ? "Where has the book drifted from the mandate?" : "Check AAPL cap",
    );
    expect(receivedRequests[3]).toEqual(receivedRequests[2]);
    await waitFor(() => expect(askInput.closest("form")!.querySelector("[aria-busy=true]")).toBeNull());
    expect(askInput.value).toBe(source === "starter" ? "Check AAPL cap" : "");
    await waitFor(() => expect(screen.getByText("HOLD & TRIM")).toBeTruthy());

    // 5. 409 stale revision conflict refreshes revision and uses a fresh key + new expected_revision on retry (F5)
    fireEvent.change(askInput, { target: { value: "Re-check AAPL cap" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => {
      expect(
        screen.getByText("The submission could not be accepted because of a conflict."),
      ).toBeTruthy();
    });

    // 409 retry must allocate a fresh idempotency_key and submit the refreshed expected_revision (9)
    fireEvent.click(screen.getByRole("button", { name: "Retry filing" }));
    await waitFor(() => expect(receivedRequests).toHaveLength(6));
    expect(receivedRequests[5]?.idempotency_key).not.toBe(receivedRequests[4]?.idempotency_key);
    expect(receivedRequests[5]?.expected_revision).toBe(9);
    await waitFor(() => expect(screen.getByText("HOLD & TRIM")).toBeTruthy());

    sse.close();
  });

  it("suppresses stale ScopeSheetCard when dismissing ThreadErrorCard after an unsupported submission (F3) and drops stale async settlements on room switch (F4)", async () => {
    const golden = loadGoldenSnapshot();
    const clearSubmissionProblem = vi.fn();

    let resolveRoomAPanelRetry!: () => void;
    const onRetryPanel = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveRoomAPanelRetry = resolve;
        }),
    );

    const unsupportedResult: SubmissionResult = {
      submission_id: "sub_old_unsupported",
      room_id: "room_night_wire",
      status: "unsupported",
      scope_explanation: "Stale unsupported explanation.",
      revision: golden.revision,
      filing: {
        submission_id: "sub_old_unsupported",
        room_id: "room_night_wire",
        status: "unsupported",
        steps: [],
        started_at: "2026-12-22T22:43:00Z",
        completed_at: "2026-12-22T22:43:00Z",
        scope_explanation: "Stale unsupported explanation.",
      },
      lede: null,
      dispatches: [],
      artifact_ids: [],
      generated_at: "2026-12-22T22:43:00Z",
    };

    const deskWithErrorAndPriorUnsupported = makeDeskState({
      status: "ready",
      snapshot: golden,
      revision: golden.revision,
      currentBriefing: golden.artifacts.find((a) => a.kind === "briefing") ?? null,
      briefingVersions: golden.artifacts.filter((a) => a.kind === "briefing"),
      currentMandate: golden.artifacts.find((a) => a.kind === "mandate") ?? null,
      currentBook: golden.artifacts.find((a) => a.kind === "book") ?? null,
      currentLedger: golden.artifacts.find((a) => a.kind === "ledger") ?? null,
      currentVerdict: golden.artifacts.find((a) => a.kind === "verdict") ?? null,
      lastSubmissionResult: unsupportedResult,
      submissionProblem: {
        type: "https://terminalq.local/problems/unavailable",
        title: "Service unavailable",
        status: 503,
        detail: "Temporary failure.",
        code: "store_unavailable",
        instance: "/api/v1/rooms/room_night_wire/submissions",
      },
      clearSubmissionProblem,
    });

    const { rerender } = render(
      <NightWireWorkspaceView
        productName="TerminalQ"
        desk={deskWithErrorAndPriorUnsupported}
        panelErrors={{
          book: {
            type: "about:blank",
            title: "Book unavailable",
            status: 503,
            detail: "Book failed.",
            code: "book_unavailable",
            instance: "",
          },
        }}
        onRetryPanel={onRetryPanel}
      />,
    );

    // Dismissing ThreadErrorCard suppresses stale ScopeSheetCard and returns to activeBriefing (F3)
    expect(screen.getByText("Temporary failure.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(clearSubmissionProblem).toHaveBeenCalledTimes(1);
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    expect(screen.queryByText("Stale unsupported explanation.")).toBeNull();

    // Start an in-flight panel retry in room A, then switch to room B before it settles (F4)
    fireEvent.click(screen.getByRole("button", { name: "Retry Portfolio" }));
    expect(onRetryPanel).toHaveBeenCalledWith("book");

    const roomBSnapshot = structuredClone(golden);
    roomBSnapshot.room.room_id = "room_other_wire";
    roomBSnapshot.room.title = "Other Wire";
    const roomBDesk = makeDeskState({
      ...deskWithErrorAndPriorUnsupported,
      snapshot: roomBSnapshot,
      lastSubmissionResult: null,
      submissionProblem: null,
    });

    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={roomBDesk} />);

    await act(async () => {
      resolveRoomAPanelRetry();
      await new Promise((resolve) => setTimeout(resolve, 10));
    });

    // Stale room A retry settlement must not announce inside room B
    const liveRegion = document.querySelector('[data-nightwire-live-region="workspace"]');
    expect(liveRegion?.textContent).toBe("");
  });

  it("handles no-op mandate saves without re-briefing and reverts selects on 409 MandateConflictProblem while preserving focus", async () => {
    const golden = loadGoldenSnapshot();
    const goldenSession = loadGoldenSession();
    const sse = createControlledSseResponse();
    let patchCount = 0;
    let resolveNoopPatch!: (response: Response) => void;

    const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/events")) {
        return sse.response;
      }
      if (url.endsWith("/mandate") && init?.method === "PATCH") {
        patchCount += 1;
        if (patchCount === 1) {
          return new Promise<Response>((resolve) => {
            resolveNoopPatch = resolve;
          });
        }
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/mandate-conflict",
            title: "Conflict",
            status: 409,
            detail: "The mandate update could not be accepted because of a conflict.",
            code: "stale_revision",
            instance: "/api/v1/rooms/room_night_wire/mandate",
          },
          409,
          "application/problem+json",
        );
      }
      if (url.endsWith("/snapshot")) {
        return jsonResponse(golden, 200);
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <NightWireWorkspace
        roomId="room_night_wire"
        initialSnapshot={golden}
        initialSession={goldenSession}
      />,
    );

    // 1. No-op mandate save: stays ready, no re-briefing notice, no BriefingHistoryBar
    const horizonSelect = screen.getByLabelText("Horizon") as HTMLSelectElement;
    fireEvent.change(horizonSelect, { target: { value: "5y" } });

    await waitFor(() => {
      expect(patchCount).toBe(1);
      expect(horizonSelect.disabled).toBe(true);
    });
    const baseResult = loadGoldenMandateUpdate();
    resolveNoopPatch(
      jsonResponse(
        {
          ...baseResult,
          mandate: golden.artifacts.find((artifact) => artifact.kind === "mandate")!,
          room_revision: golden.revision,
          changed: false,
          rebrief_status: "unchanged",
          superseded_artifact_id: null,
          briefing_artifact_id: null,
        },
        200,
      ),
    );

    await waitFor(() => {
      expect(horizonSelect.disabled).toBe(false);
    });
    expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-workspace-state")).toBe(
      "ready",
    );
    expect(screen.queryByText("Updating the brief…")).toBeNull();
    expect(screen.queryByRole("region", { name: "Briefing version history" })).toBeNull();

    // 2. 409 conflict: reverts select to balanced, surfaces inline problem, preserves focus on select
    const riskSelect = screen.getByLabelText("Risk band") as HTMLSelectElement;
    riskSelect.focus();
    fireEvent.change(riskSelect, { target: { value: "active" } });

    await waitFor(() => {
      expect(
        screen.getByText("The mandate update could not be accepted because of a conflict."),
      ).toBeTruthy();
    });
    expect(riskSelect.value).toBe("balanced");
    expect(document.activeElement).toBe(riskSelect);

    sse.close();
  });

  it("renders distinct room-level unauthorized/unavailable/error recovery states and dismissible degraded asset notice (F10)", async () => {
    const unauthorizedDesk = makeDeskState({
      status: "unauthorized",
      snapshot: null,
      error: "Session cookie expired.",
    });

    const { rerender } = render(
      <NightWireWorkspaceView
        productName="TerminalQ"
        desk={unauthorizedDesk}
        assetState={{
          status: "degraded",
          failures: [
            {
              kind: "font",
              name: "Spectral",
              detail: "Self-hosted webfont failed to load.",
            },
          ],
        }}
      />,
    );

    expect(document.querySelector('[data-nightwire-state="unauthorized"]')).not.toBeNull();
    expect(screen.getByText("Session cookie expired.")).toBeTruthy();
    const assetNotice = screen.getByRole("status", { name: "Shell asset notice" });
    expect(assetNotice.textContent).toContain("Spectral");
    fireEvent.click(within(assetNotice).getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByRole("status", { name: "Shell asset notice" })).toBeNull();

    const unavailableDesk = makeDeskState({
      status: "unavailable",
      snapshot: null,
      error: "The Night Wire room was archived.",
    });
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={unavailableDesk} />);
    expect(document.querySelector('[data-nightwire-state="unavailable"]')).not.toBeNull();
    expect(screen.getByText("The Night Wire room was archived.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry desk" }));
    expect(unavailableDesk.refresh).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Retry desk" })).toBeTruthy();
    });

    const errorDesk = makeDeskState({
      status: "error",
      snapshot: null,
      error: "Backend connection dropped.",
    });
    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={errorDesk} />);
    expect(document.querySelector('[data-nightwire-state="error"]')).not.toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Retry desk" }));
    expect(errorDesk.refresh).toHaveBeenCalledTimes(1);
  });

  it("clears pendingQuestion on submit convergence, announces idle-to-v1 briefing, and allows dismissing idle-room ThreadErrorCard (Round 2 F1/F2/F9)", async () => {
    const golden = loadGoldenSnapshot();
    const goldenSession = loadGoldenSession();
    const idleSnapshot = structuredClone(golden);
    idleSnapshot.revision = 4;
    idleSnapshot.room.revision = 4;
    idleSnapshot.watermark.event_seq = 4;
    idleSnapshot.contributions = [];
    idleSnapshot.artifacts = idleSnapshot.artifacts.filter(
      (artifact) => artifact.kind !== "briefing" && artifact.kind !== "verdict",
    );
    idleSnapshot.counts = {
      ...idleSnapshot.counts,
      contributions: 0,
      messages: 0,
      dispatches: 0,
      syntheses: 0,
    };
    delete idleSnapshot.filing;

    const firstBriefingSnapshot = structuredClone(golden);
    firstBriefingSnapshot.revision = 5;
    firstBriefingSnapshot.room.revision = 5;
    firstBriefingSnapshot.watermark.event_seq = 5;
    firstBriefingSnapshot.contributions = firstBriefingSnapshot.contributions.map((item) =>
      item.kind === "message" ? { ...item, body: "Authoritative server question text" } : item,
    );

    const sse = createControlledSseResponse();
    let submissionAttempts = 0;

    const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/events")) {
        return sse.response;
      }
      if (url.endsWith("/submissions") && init?.method === "POST") {
        submissionAttempts += 1;
        if (submissionAttempts === 1) {
          return jsonResponse(
            {
              type: "https://terminalq.local/problems/unavailable",
              title: "Service unavailable",
              status: 503,
              detail: "The store is temporarily unavailable.",
              code: "store_unavailable",
              instance: "/api/v1/rooms/room_night_wire/submissions",
            },
            503,
            "application/problem+json",
          );
        }
        return jsonResponse(
          makeFiledSubmissionResult("sub_idle_first", firstBriefingSnapshot, 5),
          200,
        );
      }
      if (url.endsWith("/snapshot")) {
        return jsonResponse(submissionAttempts >= 2 ? firstBriefingSnapshot : idleSnapshot, 200);
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <NightWireWorkspace
        roomId="room_night_wire"
        initialSnapshot={idleSnapshot}
        initialSession={goldenSession}
      />,
    );

    expect(screen.getByText("What would you like to research?")).toBeTruthy();

    // 1. Idle-room filing failure renders Dismiss button and returns cleanly to IdleDeskState (F9)
    const askInput = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    fireEvent.change(askInput, { target: { value: "First idle prompt" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => {
      expect(screen.getByText("The store is temporarily unavailable.")).toBeTruthy();
    });
    const dismissButton = screen.getByRole("button", { name: "Dismiss" });
    fireEvent.click(dismissButton);
    expect(screen.getByText("What would you like to research?")).toBeTruthy();

    // 2. Filing succeeds and refreshes snapshot to revision 5 inside submitPrompt:
    // pendingQuestion must NOT stay stuck overriding the authoritative server question (F1),
    // and the idle -> v1 transition must announce the new briefing politely (F2).
    fireEvent.change(askInput, { target: { value: "Client typed first prompt" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
      expect(screen.getByText("Authoritative server question text")).toBeTruthy();
    });
    expect(screen.queryByText("Client typed first prompt")).toBeNull();

    await waitFor(() => {
      const liveRegion = document.querySelector('[data-nightwire-live-region="workspace"]');
      expect(liveRegion?.textContent).toBe("Briefing v1 published: HOLD & TRIM.");
    });

    sse.close();
  });

  it("ignores stale overlapping same-room panel retries (F4) and closes BriefingHistoryBar comparison on version/room switch (F5)", async () => {
    const golden = loadGoldenSnapshot();
    const rebriefed = createConservativeRebriefSnapshot(golden);
    const briefings = rebriefed.artifacts.filter(
      (a): a is BriefingArtifact => a.kind === "briefing",
    );
    const currentBriefing = briefings.find((b) => b.status === "current") ?? null;

    let resolveFirstRetry!: () => void;
    let rejectFirstRetry!: (err: Error) => void;
    let resolveSecondRetry!: () => void;
    let retryCall = 0;

    const onRetryPanel = vi.fn(() => {
      retryCall += 1;
      if (retryCall === 1) {
        return new Promise<void>((resolve, reject) => {
          resolveFirstRetry = resolve;
          rejectFirstRetry = reject;
        });
      }
      return new Promise<void>((resolve) => {
        resolveSecondRetry = resolve;
      });
    });

    const deskA = makeDeskState({
      status: "ready",
      snapshot: rebriefed,
      revision: rebriefed.revision,
      currentBriefing,
      briefingVersions: briefings,
      currentMandate: null,
      mandateProblem: {
        type: "about:blank",
        title: "Mandate unavailable",
        status: 503,
        detail: "Mandate panel failed to load.",
        code: "mandate_unavailable",
        instance: "",
      },
      currentBook: rebriefed.artifacts.find((a) => a.kind === "book") ?? null,
      currentLedger: rebriefed.artifacts.find((a) => a.kind === "ledger") ?? null,
      currentVerdict:
        rebriefed.artifacts.find(
          (a): a is VerdictArtifact => a.kind === "verdict" && a.status === "current",
        ) ?? null,
    });

    const { rerender } = render(
      <NightWireWorkspaceView
        productName="TerminalQ"
        desk={deskA}
        onRetryPanel={onRetryPanel}
      />,
    );

    // Trigger two overlapping same-room mandate retries via MandatePanel's empty-state Retry button (F4)
    const mandateRetryBtn = screen.getByRole("button", { name: "Retry" });
    fireEvent.click(mandateRetryBtn);
    fireEvent.click(mandateRetryBtn);
    expect(onRetryPanel).toHaveBeenCalledTimes(2);

    // Reject the FIRST (stale) retry after the second is already in flight: must NOT surface stale error
    await act(async () => {
      rejectFirstRetry({
        type: "about:blank",
        title: "Mandate unavailable",
        status: 503,
        detail: "Stale first failure",
        code: "mandate_unavailable",
        instance: "",
      } as unknown as Error);
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    expect(screen.queryByText("Stale first failure")).toBeNull();
    expect(screen.queryByText("Unable to reload mandate.")).toBeNull();
    void resolveFirstRetry;

    // Resolve the SECOND (latest) retry cleanly
    await act(async () => {
      resolveSecondRetry();
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    expect(screen.queryByText("Stale first failure")).toBeNull();

    // Open BriefingHistoryBar compare drawer, then switch briefing version -> drawer must close (F5)
    fireEvent.click(screen.getByRole("button", { name: "Compare v1" }));
    expect(
      screen.getByRole("region", { name: "Preserved briefing v1 comparison" }),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Version 1/ }));
    expect(screen.queryByRole("region", { name: /comparison/ })).toBeNull();

    // Re-open compare drawer, then switch rooms -> drawer must reset closed on room B (F5)
    fireEvent.click(screen.getByRole("button", { name: "Compare v2" }));
    expect(
      screen.getByRole("region", { name: "Preserved briefing v2 comparison" }),
    ).toBeTruthy();

    const roomB = structuredClone(rebriefed);
    roomB.room.room_id = "room_second_wire";
    roomB.room.title = "Second Wire";
    const deskB = makeDeskState({
      ...deskA,
      snapshot: roomB,
    });

    rerender(<NightWireWorkspaceView productName="TerminalQ" desk={deskB} />);
    expect(screen.queryByRole("region", { name: /comparison/ })).toBeNull();
  });

  it("awaits in-flight 409 refresh on immediate Retry filing and submits edited draft with fresh key (Round 2 409 race)", async () => {
    const golden = loadGoldenSnapshot();
    const goldenSession = loadGoldenSession();
    const sse = createControlledSseResponse();
    const receivedRequests: SubmissionRequest[] = [];
    let attempt = 0;
    let resolveSlowRefresh!: (response: Response) => void;

    const refreshedSnapshot = structuredClone(golden);
    refreshedSnapshot.revision = 12;
    refreshedSnapshot.room.revision = 12;
    refreshedSnapshot.watermark.event_seq = 52;

    const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/events")) {
        return sse.response;
      }
      if (url.endsWith("/submissions") && init?.method === "POST") {
        attempt += 1;
        const body = JSON.parse(String(init.body)) as SubmissionRequest;
        receivedRequests.push(body);
        if (attempt === 1) {
          return jsonResponse(
            {
              type: "https://terminalq.local/problems/submission-conflict",
              title: "Conflict",
              status: 409,
              detail: "The submission could not be accepted because of a conflict.",
              code: "stale_revision",
              instance: "/api/v1/rooms/room_night_wire/submissions",
            },
            409,
            "application/problem+json",
          );
        }
        return jsonResponse(makeFiledSubmissionResult("sub_after_race", refreshedSnapshot, 13), 200);
      }
      if (url.endsWith("/snapshot")) {
        if (attempt === 1) {
          return new Promise<Response>((resolve) => {
            resolveSlowRefresh = resolve;
          });
        }
        return jsonResponse(refreshedSnapshot, 200);
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <NightWireWorkspace
        roomId="room_night_wire"
        initialSnapshot={golden}
        initialSession={goldenSession}
      />,
    );

    const askInput = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    fireEvent.change(askInput, { target: { value: "Original prompt" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => {
      expect(
        screen.getByText("The submission could not be accepted because of a conflict."),
      ).toBeTruthy();
    });

    // Edit draft AND double-click Retry filing + submit AskZone BEFORE the 409 refresh finishes (Round 3 F1, Round 4 F1)
    const riskParticipant = golden.participants.find(
      (p) => p.kind === "bot" && (p.callsign?.toLowerCase() === "vigil" || p.handle === "@risk"),
    );
    fireEvent.change(askInput, { target: { value: "@risk Revised prompt after conflict" } });
    const retryButton = screen.getByRole("button", { name: "Retry filing" }) as HTMLButtonElement;
    fireEvent.click(retryButton);
    expect(retryButton.disabled).toBe(true);
    fireEvent.click(retryButton);

    // AskZone submit button and starter chips must also be disabled during in-flight 409 retry refresh (Round 4 F1)
    const askForm = askInput.closest("form")!;
    const askSubmitButton = askForm.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    expect(askSubmitButton.getAttribute("aria-disabled")).toBe("true");
    askSubmitButton.focus();
    expect(document.activeElement).toBe(askSubmitButton);
    fireEvent.click(askSubmitButton);
    const starterChip = screen.getByRole("button", { name: "AAPL · earnings" }) as HTMLButtonElement;
    expect(starterChip.disabled).toBe(true);
    fireEvent.submit(askForm);

    // Retry must still be waiting for the slow refresh (not sent with stale expected_revision: 8)
    expect(receivedRequests).toHaveLength(1);

    const nextDraft = "  Another question while retry waits  ";
    fireEvent.change(askInput, { target: { value: nextDraft } });
    resolveSlowRefresh(jsonResponse(refreshedSnapshot, 200));

    await waitFor(() => expect(receivedRequests).toHaveLength(2));
    // Give microtasks a turn to verify double-click + AskZone submit did not dispatch a duplicate 3rd submission
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 15));
    });
    expect(receivedRequests).toHaveLength(2);
    expect(receivedRequests[1]?.prompt).toBe("@risk Revised prompt after conflict");
    expect(receivedRequests[1]?.expected_revision).toBe(12);
    await waitFor(() => expect(askSubmitButton.hasAttribute("aria-busy")).toBe(false));
    expect(askInput.value).toBe(nextDraft);
    expect(receivedRequests[1]?.idempotency_key).not.toBe(receivedRequests[0]?.idempotency_key);
    expect(receivedRequests[1]?.addressed_principal_ids).toEqual([riskParticipant!.principal_id]);

    sse.close();
  });

  it("rejects malformed direct snapshot props in TerminalQAppView and NightWireWorkspace (F6) and maps oversized snapshot bodies consistently in useLastRoom (F7)", async () => {
    const golden = loadGoldenSnapshot();
    const goldenSession = loadGoldenSession();

    // 1. TerminalQAppView mounts NightWireWorkspace (.nightwire-app) for valid enriched snapshot,
    // and falls back to legacy NightWireShell for NaN revision, mismatched synthetic flag,
    // mismatched room_id, or non-integer counts/source_count (Round 3 F2/F4)
    const malformedForApp = structuredClone(golden) as unknown as Record<string, unknown>;
    malformedForApp.revision = Number.NaN;
    const { rerender, unmount } = render(
      <TerminalQAppView
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: malformedForApp as unknown as LastRoomState["snapshot"] & object,
          notice: null,
        }}
      />,
    );
    expect(document.querySelector(".nightwire-app")).toBeNull();
    expect(document.querySelector(".nw-side-panel")).not.toBeNull();
    expect(screen.getByText("TerminalQ")).toBeTruthy();

    const mismatchedSynthetic = structuredClone(golden);
    mismatchedSynthetic.synthetic = false;
    rerender(
      <TerminalQAppView
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: mismatchedSynthetic as unknown as LastRoomState["snapshot"] & object,
          notice: null,
        }}
      />,
    );
    expect(document.querySelector(".nightwire-app")).toBeNull();
    expect(document.querySelector(".nw-side-panel")).not.toBeNull();

    // Mismatched state.roomId vs snapshot.room.room_id must not mount NightWireWorkspace (F4)
    rerender(
      <TerminalQAppView
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_other_wire",
          snapshot: golden as unknown as LastRoomState["snapshot"] & object,
          notice: null,
        }}
      />,
    );
    expect(document.querySelector(".nightwire-app")).toBeNull();

    // Invalid counts field must not mount NightWireWorkspace (F4)
    const badCountsSnapshot = structuredClone(golden);
    badCountsSnapshot.counts.participants = -1;
    rerender(
      <TerminalQAppView
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: badCountsSnapshot as unknown as LastRoomState["snapshot"] & object,
          notice: null,
        }}
      />,
    );
    expect(document.querySelector(".nightwire-app")).toBeNull();

    // Positive control: valid enriched snapshot mounts .nightwire-app (proves selector is non-vacuous)
    const positiveSse = createControlledSseResponse();
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>(async (input) => {
        const url =
          typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
        if (url.endsWith("/session")) {
          return jsonResponse(goldenSession, 200);
        }
        if (url.endsWith("/events")) {
          return positiveSse.response;
        }
        return jsonResponse(golden, 200);
      }),
    );
    rerender(
      <TerminalQAppView
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: golden as unknown as LastRoomState["snapshot"] & object,
          notice: null,
        }}
        nightWireOptions={{ initialSession: goldenSession, loadSession: false }}
      />,
    );
    expect(document.querySelector(".nightwire-app")).not.toBeNull();
    expect(document.querySelector('[data-theme="night-wire"]')).not.toBeNull();
    positiveSse.close();
    unmount();

    // 2. NightWireWorkspace rejects malformed nested direct initialSnapshot via canonical
    // isValidNightWireSnapshot in useNightWireDesk and fetches authoritative snapshot (Round 3 F3)
    const sse = createControlledSseResponse();
    let fetchedSnapshot = false;
    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/events")) {
        return sse.response;
      }
      if (url.endsWith("/snapshot")) {
        fetchedSnapshot = true;
        return jsonResponse(golden, 200);
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    const badSeed = structuredClone(golden);
    badSeed.artifacts[0] = { ...badSeed.artifacts[0]!, room_id: "room_foreign_leak" };
    render(
      <NightWireWorkspace
        roomId="room_night_wire"
        initialSnapshot={badSeed}
        initialSession={goldenSession}
      />,
    );

    await waitFor(() => {
      expect(fetchedSnapshot).toBe(true);
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    });
    sse.close();
    cleanup();

    // 3. Oversized HTTP 200 snapshot response in useLastRoom maps to error consistently (TQ-134 / F7)
    const oversizedBody = "x".repeat(1_000_005);
    const oversizedFetch = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url === "/api/v1/preferences") {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            last_selected_room_id: "room_night_wire",
            last_selected_status: "available",
            unavailable_notice: null,
            revision: 3,
            updated_at: "2026-12-22T22:41:00Z",
          },
          200,
        );
      }
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        return new Response(oversizedBody, {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      throw new Error(`Unexpected fetch URL: ${url}`);
    });
    vi.stubGlobal("fetch", oversizedFetch);

    render(<TerminalQApp productName="TerminalQ" />);
    await waitFor(() => {
      expect(screen.getByText("The saved room could not be restored.")).toBeTruthy();
    });
  });
});
