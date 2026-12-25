import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { DeskRail } from "../../src/nightwire/DeskRail";
import {
  convergeNightWireSnapshot,
  isMandateConflictProblemError,
  isValidationProblemError,
  parseNightWireMandateUpdateResultText,
  parseNightWireSnapshotText,
  type MandateUpdateResult,
  type RoomEvent,
  type RoomSnapshot,
  type RoomStreamHandlers,
  type RoomStreamSubscribeOptions,
  type RoomStreamTransport,
  type Session,
  type SubmissionResult,
} from "../../src/nightwire/api";
import {
  useNightWireDesk,
  type NightWireDeskState,
  type UseNightWireDeskOptions,
} from "../../src/nightwire/useNightWireDesk";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const NIGHT_WIRE_SNAPSHOT_PATH = resolve(REPO_ROOT, "contracts/examples/night-wire-snapshot.json");
const MANDATE_UPDATE_PATH = resolve(REPO_ROOT, "contracts/examples/mandate-update.json");
const DESK_RAIL_TSX_PATH = resolve(WEB_ROOT, "src/nightwire/DeskRail.tsx");
const DESK_RAIL_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/desk-rail.css");

function loadGoldenSnapshot(): RoomSnapshot {
  const raw = readFileSync(NIGHT_WIRE_SNAPSHOT_PATH, "utf8");
  return parseNightWireSnapshotText(raw, "room_night_wire");
}

function loadGoldenMandateUpdate(): MandateUpdateResult {
  const raw = readFileSync(MANDATE_UPDATE_PATH, "utf8");
  return parseNightWireMandateUpdateResultText(raw, "room_night_wire");
}

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": contentType },
  });
}

function cloneSnapshot(snapshot: RoomSnapshot): RoomSnapshot {
  return structuredClone(snapshot);
}

interface ControlledStreamHandle {
  readonly roomId: string;
  readonly options?: RoomStreamSubscribeOptions;
  readonly handlers: RoomStreamHandlers;
  closed: boolean;
}

function createControlledStreamTransport(): {
  readonly transport: RoomStreamTransport;
  readonly connections: ControlledStreamHandle[];
} {
  const connections: ControlledStreamHandle[] = [];
  const transport: RoomStreamTransport = {
    subscribe(roomId, handlers, options) {
      const handle: ControlledStreamHandle = {
        roomId,
        options,
        handlers,
        closed: false,
      };
      connections.push(handle);
      return {
        close() {
          handle.closed = true;
        },
      };
    },
  };
  return { transport, connections };
}

function renderDeskHook(options: UseNightWireDeskOptions): {
  readonly getState: () => NightWireDeskState;
  readonly rerenderHook: (next: UseNightWireDeskOptions) => void;
  readonly unmount: () => void;
} {
  let latest: NightWireDeskState | null = null;

  function Harness(props: UseNightWireDeskOptions) {
    latest = useNightWireDesk(props);
    return <div data-testid="hook-status">{latest.status}</div>;
  }

  const rendered = render(<Harness {...options} />);
  return {
    getState() {
      if (!latest) {
        throw new Error("Hook did not render");
      }
      return latest;
    },
    rerenderHook(next) {
      rendered.rerender(<Harness {...next} />);
    },
    unmount: rendered.unmount,
  };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("Night Wire DeskRail component & flat CSS contract (AC 2 & AC 3 / R013)", () => {
  it("renders THE DESK, {n} AGENTS, ALL DISPATCHES, 5 specialist rows with dots + visible/SR status text, legend, and pinned SESSION footer", () => {
    const snapshot = loadGoldenSnapshot();
    const onSelectAgent = vi.fn();

    render(
      <DeskRail
        participants={snapshot.participants}
        agentCount={snapshot.counts.bot_participants}
        filedCount={snapshot.counts.dispatches}
        selectedAgentId={null}
        onSelectAgent={onSelectAgent}
        sessionId="04-C7A"
        openedAt="2026-12-22T22:41:18Z"
      />,
    );

    const aside = screen.getByRole("complementary", { name: "The desk" });
    expect(aside.getAttribute("data-filter-agent")).toBe("ALL");
    expect(screen.getByRole("heading", { level: 2, name: "THE DESK" })).toBeTruthy();
    expect(screen.getByText("5 AGENTS")).toBeTruthy();

    const rosterGroup = screen.getByRole("group", { name: "Desk agents" });
    const buttons = rosterGroup.querySelectorAll("button.nightwire-agent");
    // 1 ALL DISPATCHES row + 5 specialist bots (human owner excluded from specialist roster)
    expect(buttons).toHaveLength(6);

    const allBtn = buttons[0] as HTMLButtonElement;
    expect(allBtn.getAttribute("data-agent")).toBe("ALL");
    expect(allBtn.getAttribute("aria-pressed")).toBe("true");
    expect(allBtn.classList.contains("is-selected")).toBe(true);
    expect(allBtn.querySelector(".nightwire-agent-mark")?.textContent).toBe("all");
    expect(allBtn.textContent).toContain("ALL DISPATCHES");
    expect(allBtn.textContent).toContain("the full thread");
    expect(allBtn.textContent).toContain("5 filed");

    const expectedAgents = [
      {
        callsign: "ATLAS",
        mark: "A",
        role: "desk chief",
        activity: "wrote the lede",
        dotClass: "nightwire-dot-ready",
        srStatus: "status: ready",
      },
      {
        callsign: "MARA",
        mark: "M",
        role: "macro strategist",
        activity: "3 FRED series",
        dotClass: "nightwire-dot-ready",
        srStatus: "status: ready",
      },
      {
        callsign: "VIGIL",
        mark: "V",
        role: "risk officer",
        activity: "over cap +7.1 pts",
        dotClass: "nightwire-dot-dissent",
        srStatus: "status: dissent",
      },
      {
        callsign: "QUILL",
        mark: "Q",
        role: "research analyst",
        activity: "10-K p.14",
        dotClass: "nightwire-dot-ready",
        srStatus: "status: ready",
      },
      {
        callsign: "LEDGER",
        mark: "L",
        role: "data steward",
        activity: "12 sources",
        dotClass: "nightwire-dot-ready",
        srStatus: "status: ready",
      },
    ];

    expectedAgents.forEach((expected, index) => {
      const btn = buttons[index + 1] as HTMLButtonElement;
      expect(btn.getAttribute("data-agent")).toBe(expected.callsign);
      expect(btn.getAttribute("aria-pressed")).toBe("false");
      expect(btn.classList.contains("is-selected")).toBe(false);
      expect(btn.querySelector(".nightwire-agent-mark")?.textContent).toBe(expected.mark);
      expect(btn.querySelector(".nightwire-agent-name")?.textContent).toBe(expected.callsign);
      expect(btn.querySelector(".nightwire-agent-role")?.textContent).toBe(expected.role);
      const dot = btn.querySelector(".nightwire-dot");
      expect(dot?.getAttribute("aria-hidden")).toBe("true");
      expect(dot?.classList.contains(expected.dotClass)).toBe(true);
      expect(btn.querySelector(".nightwire-agent-act-text")?.textContent).toBe(expected.activity);
      expect(btn.querySelector(".nightwire-sr-only")?.textContent).toContain(expected.srStatus);
    });

    // Legend
    expect(screen.getByText("READING THE DOTS")).toBeTruthy();
    const legend = screen.getByLabelText("Status dot legend");
    expect(legend.textContent).toContain("ready");
    expect(legend.textContent).toContain("reading");
    expect(legend.textContent).toContain("dissent");

    // Pinned SESSION footer
    expect(screen.getByText("SESSION")).toBeTruthy();
    expect(aside.textContent).toContain("04-C7A · opened 22:41 UTC");
    const footerTime = screen.getByText("opened 22:41 UTC");
    expect(footerTime.tagName).toBe("TIME");
    expect(footerTime.getAttribute("datetime")).toBe("2026-12-22T22:41:18Z");
  });

  it("toggles aria-pressed and selection styling presentation-only without fetches or changing thread counts", () => {
    const snapshot = loadGoldenSnapshot();
    const fetchSpy = vi.spyOn(globalThis, "fetch");

    function InteractiveDeskRailHarness() {
      const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);
      return (
        <DeskRail
          participants={snapshot.participants}
          agentCount={snapshot.counts.bot_participants}
          filedCount={snapshot.counts.dispatches}
          selectedAgentId={selectedAgentId}
          onSelectAgent={setSelectedAgentId}
          sessionId="04-C7A"
          openedAt="2026-12-22T22:41:18Z"
        />
      );
    }

    render(<InteractiveDeskRailHarness />);

    const aside = screen.getByRole("complementary", { name: "The desk" });
    const allBtn = aside.querySelector('button[data-agent="ALL"]') as HTMLButtonElement;
    const vigilBtn = aside.querySelector('button[data-agent="VIGIL"]') as HTMLButtonElement;
    const maraBtn = aside.querySelector('button[data-agent="MARA"]') as HTMLButtonElement;

    expect(allBtn.getAttribute("aria-pressed")).toBe("true");
    expect(vigilBtn.getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByText("5 AGENTS")).toBeTruthy();
    expect(screen.getByText("5 filed")).toBeTruthy();

    // 1. Click VIGIL -> selects VIGIL
    fireEvent.click(vigilBtn);
    expect(aside.getAttribute("data-filter-agent")).toBe("prn_vigil_bot");
    expect(vigilBtn.getAttribute("aria-pressed")).toBe("true");
    expect(vigilBtn.classList.contains("is-selected")).toBe(true);
    expect(allBtn.getAttribute("aria-pressed")).toBe("false");
    expect(allBtn.classList.contains("is-selected")).toBe(false);
    expect(screen.getByText("5 AGENTS")).toBeTruthy();
    expect(screen.getByText("5 filed")).toBeTruthy();

    // 2. Click VIGIL again -> clears filter back to ALL DISPATCHES
    fireEvent.click(vigilBtn);
    expect(aside.getAttribute("data-filter-agent")).toBe("ALL");
    expect(vigilBtn.getAttribute("aria-pressed")).toBe("false");
    expect(vigilBtn.classList.contains("is-selected")).toBe(false);
    expect(allBtn.getAttribute("aria-pressed")).toBe("true");
    expect(allBtn.classList.contains("is-selected")).toBe(true);

    // 3. Click MARA, then click ALL DISPATCHES -> resets to ALL
    fireEvent.click(maraBtn);
    expect(aside.getAttribute("data-filter-agent")).toBe("prn_mara_bot");
    expect(maraBtn.getAttribute("aria-pressed")).toBe("true");
    expect(allBtn.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(allBtn);
    expect(aside.getAttribute("data-filter-agent")).toBe("ALL");
    expect(maraBtn.getAttribute("aria-pressed")).toBe("false");
    expect(allBtn.getAttribute("aria-pressed")).toBe("true");

    // Thread counts and network remain completely untouched
    expect(screen.getByText("5 AGENTS")).toBeTruthy();
    expect(screen.getByText("5 filed")).toBeTruthy();
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("shows convening reading states and empty roster state cleanly", () => {
    const snapshot = loadGoldenSnapshot();

    const { rerender } = render(
      <DeskRail
        participants={snapshot.participants}
        agentCount={snapshot.counts.bot_participants}
        filedCount={snapshot.counts.dispatches}
        selectedAgentId={null}
        onSelectAgent={vi.fn()}
        sessionId="04-C7A"
        openedAt="2026-12-22T22:41:18Z"
        isConvening={true}
      />,
    );

    const aside = screen.getByRole("complementary", { name: "The desk" });
    expect(aside.textContent).toContain("convening…");
    const readingDots = aside.querySelectorAll(".nightwire-roster .nightwire-dot-reading");
    expect(readingDots).toHaveLength(6);

    rerender(
      <DeskRail
        participants={[]}
        filedCount={0}
        selectedAgentId={null}
        onSelectAgent={vi.fn()}
        sessionId=""
        openedAt="invalid-date"
      />,
    );

    expect(screen.getByText("0 AGENTS")).toBeTruthy();
    expect(screen.getByText("No agents available.")).toBeTruthy();
    expect(aside.textContent).toContain("— · opened — UTC");
  });

  it("keeps DeskRail component transport-free and desk-rail.css flat with 0px corners", () => {
    const componentSource = readFileSync(DESK_RAIL_TSX_PATH, "utf8");
    const cssSource = readFileSync(DESK_RAIL_CSS_PATH, "utf8");

    expect(componentSource).not.toMatch(/\bfetch\b|\bEventSource\b|\bWebSocket\b/);
    expect(cssSource).toContain("border-radius: 0;");
    expect(cssSource).not.toMatch(/box-shadow|text-shadow|drop-shadow/i);
    expect(cssSource).not.toMatch(/(?:linear|radial|conic)-gradient\s*\(/i);
    expect(cssSource).not.toMatch(/backdrop-filter/i);
    expect(cssSource).toContain("@media (prefers-reduced-motion: reduce)");
  });
});

describe("useNightWireDesk transport, monotonic convergence, PATCH /mandate, SSE, and polling fallback (AC 1)", () => {
  it("loads authoritative Night Wire snapshot + optional session and ignores stale revisions monotonically", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const staleSnapshotV7 = cloneSnapshot(snapshotV8);
    staleSnapshotV7.revision = 7;
    staleSnapshotV7.room.revision = 7;
    staleSnapshotV7.watermark.event_seq = 47;

    const staleRevisionSameSeq = cloneSnapshot(snapshotV8);
    staleRevisionSameSeq.revision = 7;
    staleRevisionSameSeq.room.revision = 7;
    staleRevisionSameSeq.watermark.event_seq = 48;

    const otherRoomSnapshot = cloneSnapshot(snapshotV8);
    otherRoomSnapshot.room.room_id = "room_other";

    // Direct convergence unit assertions
    expect(convergeNightWireSnapshot(snapshotV8, staleSnapshotV7).applied).toBe(false);
    expect(convergeNightWireSnapshot(snapshotV8, staleRevisionSameSeq).applied).toBe(false);
    expect(convergeNightWireSnapshot(snapshotV8, otherRoomSnapshot).applied).toBe(false);

    const sessionPayload: Session = {
      session_id: "04-C7A",
      principal: {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        handle: "@owner",
        role: "owner",
        owner_principal_id: null,
      },
      mode: "synthetic",
      issued_at: "2026-12-22T22:41:00Z",
      expires_at: "2026-12-23T22:41:00Z",
    };

    let snapshotRequestCount = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      expect(init?.credentials).toBe("same-origin");
      if (url.endsWith("/session")) {
        return jsonResponse(sessionPayload);
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        snapshotRequestCount += 1;
        // First load returns v8 (watermark 48); second refresh returns stale v7 (watermark 47)
        return jsonResponse(snapshotRequestCount === 1 ? snapshotV8 : staleSnapshotV7);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { transport, connections } = createControlledStreamTransport();

    const hook = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      fetchImplementation: fetchMock,
      streamTransport: transport,
      loadSession: true,
    });

    await waitFor(() => {
      expect(hook.getState().status).toBe("ready");
      expect(hook.getState().session?.session_id).toBe("04-C7A");
    });

    expect(hook.getState().revision).toBe(8);
    expect(hook.getState().watermark).toBe(48);
    expect(hook.getState().deskAgents).toHaveLength(5);
    expect(hook.getState().currentMandate?.risk_band).toBe("balanced");
    expect(hook.getState().currentBook?.cap_status?.status).toBe("over");
    expect(hook.getState().currentLedger?.conflict_count).toBe(1);
    expect(hook.getState().currentVerdict?.stance_label).toBe("HOLD & TRIM");
    expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0001");
    expect(connections).toHaveLength(1);
    expect(connections[0]!.options?.lastEventId).toBe(48);

    // Manual refresh returning a stale revision/watermark is ignored monotonically
    await act(async () => {
      await hook.getState().refresh();
    });

    expect(hook.getState().revision).toBe(8);
    expect(hook.getState().watermark).toBe(48);
  });

  it("converges cleanly on mandate.updated and artifact.published SSE events and ignores stale SSE sequences", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const mandateUpdate = loadGoldenMandateUpdate();

    const snapshotV9 = cloneSnapshot(snapshotV8);
    snapshotV9.revision = 9;
    snapshotV9.room.revision = 9;
    snapshotV9.watermark.event_seq = 50;
    snapshotV9.watermark.captured_at = "2026-12-22T22:45:01Z";
    const priorBriefing = snapshotV9.artifacts.find((a) => a.kind === "briefing");
    if (priorBriefing && priorBriefing.kind === "briefing") {
      priorBriefing.status = "superseded";
    }
    const priorMandate = snapshotV9.artifacts.find((a) => a.kind === "mandate");
    if (priorMandate && priorMandate.kind === "mandate") {
      priorMandate.status = "superseded";
    }
    snapshotV9.artifacts.push(mandateUpdate.mandate);
    snapshotV9.artifacts.push({
      artifact_id: "brief_nw_0002",
      room_id: "room_night_wire",
      kind: "briefing",
      revision: 2,
      created_at: "2026-12-22T22:45:01Z",
      title: "The position is the risk; the print is only the trigger.",
      lede: "Conservative re-brief: cap AAPL at 10% before results.",
      version: 2,
      status: "current",
      supersedes: "brief_nw_0001",
      contribution_ids: ["ctb_nw_0002", "ctb_nw_0003"],
      evidence_ids: ["evd_local_positions"],
    });

    let fetchCount = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        fetchCount += 1;
        // First refresh after mandate.updated still returns v8 (watermark 48), second returns v9 (watermark 50)
        return jsonResponse(fetchCount === 1 ? snapshotV8 : snapshotV9);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { transport, connections } = createControlledStreamTransport();

    const hook = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotV8,
      fetchImplementation: fetchMock,
      streamTransport: transport,
    });

    expect(hook.getState().revision).toBe(8);
    expect(connections).toHaveLength(1);

    act(() => {
      connections[0]!.handlers.onOpen();
    });
    expect(hook.getState().streamStatus).toBe("open");

    // Stale SSE event (room_seq <= 48) is ignored without triggering snapshot fetch
    const staleEvent: RoomEvent = {
      event_id: "evt_nw_0048",
      room_id: "room_night_wire",
      room_seq: 48,
      event_type: "artifact.published",
      entity_id: "brief_nw_0001",
      entity_revision: 1,
      cause: { kind: "submission", actor_principal_id: "prn_owner_human", request_id: "req_1" },
      occurred_at: "2026-12-22T22:42:11Z",
      payload: {
        artifact_id: "brief_nw_0001",
        artifact_kind: "briefing",
        revision: 1,
        version: 1,
        status: "current",
      },
    };
    act(() => {
      connections[0]!.handlers.onEvent(staleEvent);
    });
    expect(fetchMock).not.toHaveBeenCalled();

    // New mandate.updated event (seq 49) triggers re-briefing + snapshot refresh
    const mandateEvent: RoomEvent = {
      event_id: "evt_nw_0049",
      room_id: "room_night_wire",
      room_seq: 49,
      event_type: "mandate.updated",
      entity_id: "mandate_nw_0002",
      entity_revision: 2,
      cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_2" },
      occurred_at: "2026-12-22T22:45:00Z",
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
    };
    act(() => {
      connections[0]!.handlers.onEvent(mandateEvent);
    });
    expect(hook.getState().isRebriefing).toBe(true);

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledTimes(1);
    });

    // artifact.published (seq 50) publishes brief_nw_0002 and converges onto v9
    const artifactEvent: RoomEvent = {
      event_id: "evt_nw_0050",
      room_id: "room_night_wire",
      room_seq: 50,
      event_type: "artifact.published",
      entity_id: "brief_nw_0002",
      entity_revision: 2,
      cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_2" },
      occurred_at: "2026-12-22T22:45:01Z",
      payload: {
        artifact_id: "brief_nw_0002",
        artifact_kind: "briefing",
        revision: 2,
        version: 2,
        status: "current",
      },
    };
    act(() => {
      connections[0]!.handlers.onEvent(artifactEvent);
    });

    await waitFor(() => {
      expect(hook.getState().revision).toBe(9);
      expect(hook.getState().watermark).toBe(50);
    });

    expect(hook.getState().isRebriefing).toBe(false);
    expect(hook.getState().currentMandate?.artifact_id).toBe("mandate_nw_0002");
    expect(hook.getState().currentMandate?.risk_band).toBe("conservative");
    expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0002");
    // Prior briefing preserved alongside new version
    expect(hook.getState().briefingVersions.map((b) => b.artifact_id)).toEqual([
      "brief_nw_0002",
      "brief_nw_0001",
    ]);
  });

  it("handles PATCH /api/v1/rooms/{room_id}/mandate (effective change, no-op, 409 conflict, 400 validation) and POST submissions", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const mandateUpdate = loadGoldenMandateUpdate();

    const snapshotV9 = cloneSnapshot(snapshotV8);
    snapshotV9.revision = 9;
    snapshotV9.room.revision = 9;
    snapshotV9.watermark.event_seq = 50;
    const priorMandate = snapshotV9.artifacts.find((a) => a.kind === "mandate");
    if (priorMandate && priorMandate.kind === "mandate") {
      priorMandate.status = "superseded";
    }
    snapshotV9.artifacts.push(mandateUpdate.mandate);

    let patchCall = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/mandate")) {
        expect(init?.method).toBe("PATCH");
        expect(init?.credentials).toBe("same-origin");
        patchCall += 1;
        if (patchCall === 1) {
          // No-op update
          return jsonResponse({
            mandate: snapshotV8.artifacts.find((a) => a.kind === "mandate"),
            room_revision: 8,
            changed: false,
            rebrief_status: "unchanged",
            superseded_artifact_id: null,
            briefing_artifact_id: null,
          });
        }
        if (patchCall === 2) {
          // Effective change
          return jsonResponse(mandateUpdate);
        }
        if (patchCall === 3) {
          // HTTP 409 MandateConflictProblem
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
        // HTTP 400 ValidationProblem
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/validation-error",
            title: "Validation failed",
            status: 400,
            detail:
              "Request validation failed; field identifiers and safe messages are listed in errors.",
            code: "validation_error",
            instance: "/api/v1/rooms/room_night_wire/mandate",
            errors: [{ field: "risk_band", code: "invalid_option", message: "Unknown risk band." }],
          },
          400,
          "application/problem+json",
        );
      }

      if (url.endsWith("/rooms/room_night_wire/submissions")) {
        expect(init?.method).toBe("POST");
        const unsupportedResult: SubmissionResult = {
          submission_id: "sub_nw_0002",
          room_id: "room_night_wire",
          status: "unsupported",
          scope_explanation:
            "Synthetic demo supports AAPL into earnings, portfolio drift, and NVDA into the print.",
          revision: 9,
          filing: {
            submission_id: "sub_nw_0002",
            room_id: "room_night_wire",
            status: "unsupported",
            steps: [],
            started_at: "2026-12-22T22:46:00Z",
            completed_at: "2026-12-22T22:46:00Z",
            scope_explanation:
              "Synthetic demo supports AAPL into earnings, portfolio drift, and NVDA into the print.",
            starter_id: null,
            convened_ms: 12,
          },
          dispatches: [],
          artifact_ids: [],
          lede: null,
          generated_at: "2026-12-22T22:46:00Z",
        };
        return jsonResponse(unsupportedResult);
      }

      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(snapshotV9);
      }

      throw new Error(`Unexpected URL: ${url}`);
    });

    const { transport } = createControlledStreamTransport();

    const hook = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotV8,
      fetchImplementation: fetchMock,
      streamTransport: transport,
    });

    // 1. No-op PATCH does not refetch snapshot
    let noopResult: MandateUpdateResult | undefined;
    await act(async () => {
      noopResult = await hook.getState().updateMandate({
        risk_band: "balanced",
        expected_revision: 8,
      });
    });
    expect(noopResult?.changed).toBe(false);
    expect(noopResult?.rebrief_status).toBe("unchanged");
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // 2. Effective PATCH converges onto authoritative v9 snapshot
    let appliedResult: MandateUpdateResult | undefined;
    await act(async () => {
      appliedResult = await hook.getState().updateMandate({
        risk_band: "conservative",
        expected_revision: 8,
        idempotency_key: "idem_mandate_001",
      });
    });
    expect(appliedResult?.changed).toBe(true);
    expect(hook.getState().revision).toBe(9);
    expect(hook.getState().currentMandate?.risk_band).toBe("conservative");

    // 3. 409 MandateConflictProblem surfaces typed error and preserves snapshot
    let conflictError: unknown;
    await act(async () => {
      try {
        await hook.getState().updateMandate({ risk_band: "active", expected_revision: 1 });
      } catch (err) {
        conflictError = err;
      }
    });
    expect(isMandateConflictProblemError(conflictError)).toBe(true);
    expect(isMandateConflictProblemError(hook.getState().mandateProblem)).toBe(true);
    expect(hook.getState().currentMandate?.risk_band).toBe("conservative");

    // 4. 400 ValidationProblem surfaces typed validation error
    let validationError: unknown;
    await act(async () => {
      try {
        await hook.getState().updateMandate({ risk_band: "invalid" });
      } catch (err) {
        validationError = err;
      }
    });
    expect(isValidationProblemError(validationError)).toBe(true);
    expect(isValidationProblemError(hook.getState().mandateProblem)).toBe(true);

    // 5. Unsupported submission preserves scope explanation without wiping snapshot
    let submissionResult: SubmissionResult | undefined;
    await act(async () => {
      submissionResult = await hook.getState().submitPrompt({
        prompt: "What about gold miners?",
        idempotency_key: "idem_sub_002",
        expected_revision: 9,
        addressed_principal_ids: ["prn_vigil_bot"],
      });
    });
    expect(submissionResult?.status).toBe("unsupported");
    expect(hook.getState().lastSubmissionResult?.scope_explanation).toContain("Synthetic demo");
    expect(hook.getState().snapshot?.revision).toBe(9);
  });

  it("falls back to polling when SSE reconnects exhaust and recovers SSE after a successful poll", async () => {
    vi.useFakeTimers();
    const snapshotV8 = loadGoldenSnapshot();
    const snapshotV9 = cloneSnapshot(snapshotV8);
    snapshotV9.revision = 9;
    snapshotV9.room.revision = 9;
    snapshotV9.watermark.event_seq = 51;

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(snapshotV9);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { transport, connections } = createControlledStreamTransport();

    const hook = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotV8,
      fetchImplementation: fetchMock,
      streamTransport: transport,
      reconnectDelaysMs: [100],
      pollingIntervalMs: 500,
    });

    expect(connections).toHaveLength(1);

    // First disconnect -> scheduled reconnect after 100ms
    act(() => {
      connections[0]!.handlers.onError(new Error("SSE dropped"));
    });
    expect(hook.getState().streamStatus).toBe("connecting");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(connections).toHaveLength(2);

    // Second disconnect exhausts reconnectDelaysMs -> enters polling fallback
    act(() => {
      connections[1]!.handlers.onError(new Error("SSE unavailable"));
    });
    expect(hook.getState().streamStatus).toBe("polling");
    expect(hook.getState().transportMode).toBe("polling");

    // Polling tick fetches authoritative snapshot v9 and reopens SSE at Last-Event-ID 51
    await act(async () => {
      await vi.advanceTimersByTimeAsync(500);
    });

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(hook.getState().revision).toBe(9);
    expect(hook.getState().watermark).toBe(51);
    expect(connections).toHaveLength(3);
    expect(connections[2]!.options?.lastEventId).toBe(51);

    act(() => {
      connections[2]!.handlers.onOpen();
    });
    expect(hook.getState().streamStatus).toBe("open");
    expect(hook.getState().transportMode).toBe("sse");
  });

  it("handles SSE reset replay_expired recovery and fails closed on authorization_changed", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const snapshotV10 = cloneSnapshot(snapshotV8);
    snapshotV10.revision = 10;
    snapshotV10.room.revision = 10;
    snapshotV10.watermark.event_seq = 60;

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(snapshotV10);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const onAuthorizationLost = vi.fn();
    const { transport, connections } = createControlledStreamTransport();

    const hook = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotV8,
      fetchImplementation: fetchMock,
      streamTransport: transport,
      onAuthorizationLost,
    });

    act(() => {
      connections[0]!.handlers.onReset?.({
        required: true,
        reason: "replay_expired",
        snapshot_url: "/api/v1/rooms/room_night_wire/snapshot",
      });
    });

    await waitFor(() => {
      expect(hook.getState().revision).toBe(10);
      expect(connections).toHaveLength(2);
    });
    expect(hook.getState().lastResetReason).toBe("replay_expired");
    expect(connections[1]!.options?.lastEventId).toBe(60);

    // authorization_changed fails closed, clears snapshot, stops transport
    act(() => {
      connections[1]!.handlers.onReset?.({
        required: true,
        reason: "authorization_changed",
        snapshot_url: "/api/v1/rooms/room_night_wire/snapshot",
      });
    });

    expect(hook.getState().status).toBe("unauthorized");
    expect(hook.getState().transportMode).toBe("stopped");
    expect(hook.getState().authorizationLost).toBe(true);
    expect(hook.getState().snapshot).toBeNull();
    expect(onAuthorizationLost).toHaveBeenCalledWith("authorization_changed");
  });
});
