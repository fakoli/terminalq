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
  parseNightWireProblemText,
  parseNightWireSessionText,
  parseNightWireSnapshotText,
  parseNightWireSubmissionResultText,
  type MandateUpdateResult,
  type RoomEvent,
  type RoomList,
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
const ROOMS_LIST_PATH = resolve(REPO_ROOT, "contracts/examples/rooms.json");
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

function loadGoldenRooms(): RoomList {
  return JSON.parse(readFileSync(ROOMS_LIST_PATH, "utf8")) as RoomList;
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

function makeUnsupportedSubmission(submissionId: string, revision: number): SubmissionResult {
  return {
    submission_id: submissionId,
    room_id: "room_night_wire",
    status: "unsupported",
    scope_explanation:
      "Synthetic demo supports AAPL into earnings, portfolio drift, and NVDA into the print.",
    revision,
    filing: {
      submission_id: submissionId,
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

  it("keeps DeskRail component transport-free and desk-rail.css flat with consolidated responsive cascade", () => {
    const componentSource = readFileSync(DESK_RAIL_TSX_PATH, "utf8");
    const cssSource = readFileSync(DESK_RAIL_CSS_PATH, "utf8");

    expect(componentSource).not.toMatch(/\bfetch\b|\bEventSource\b|\bWebSocket\b/);
    expect(cssSource).toContain("border-radius: 0;");
    expect(cssSource).not.toMatch(/box-shadow|text-shadow|drop-shadow/i);
    expect(cssSource).not.toMatch(/(?:linear|radial|conic)-gradient\s*\(/i);
    expect(cssSource).not.toMatch(/backdrop-filter/i);
    expect(cssSource).toContain("@media (prefers-reduced-motion: reduce)");
    // Responsive <= 880px and <= 350px overrides stay consolidated in layout.css
    expect(cssSource).not.toContain("@media (max-width: 880px)");
    expect(cssSource).not.toContain("@media (max-width: 350px)");
  });
});

describe("Night Wire strict payload parsers & OpenAPI contract bounds (AC 1)", () => {
  it("validates exact JSON integers before IEEE-754 rounding across snapshots, mandate updates, submissions, and problems", () => {
    const rawSnapshot = readFileSync(NIGHT_WIRE_SNAPSHOT_PATH, "utf8");
    // Exact integral decimal representation (8.0) is valid
    const integralDecimal = rawSnapshot.replace('"revision": 8,', '"revision": 8.0,');
    expect(parseNightWireSnapshotText(integralDecimal, "room_night_wire").revision).toBe(8);

    // Non-integral fraction that JS JSON.parse silently rounds to 8 must be rejected
    const roundedRevision = rawSnapshot.replace('"revision": 8,', '"revision": 8.0000000000000001,');
    expect(() => parseNightWireSnapshotText(roundedRevision, "room_night_wire")).toThrow();

    const roundedEventSeq = rawSnapshot.replace(
      '"event_seq": 48,',
      '"event_seq": 48.000000000000001,',
    );
    expect(() => parseNightWireSnapshotText(roundedEventSeq, "room_night_wire")).toThrow();

    const roundedCounts = rawSnapshot.replace(
      '"dispatches": 5,',
      '"dispatches": 5.0000000000000009,',
    );
    expect(() => parseNightWireSnapshotText(roundedCounts, "room_night_wire")).toThrow();

    const rawMandateUpdate = readFileSync(MANDATE_UPDATE_PATH, "utf8");
    const roundedRoomRev = rawMandateUpdate.replace(
      '"room_revision": 9,',
      '"room_revision": 9.000000000000001,',
    );
    expect(() => parseNightWireMandateUpdateResultText(roundedRoomRev, "room_night_wire")).toThrow();

    const roundedSub = JSON.stringify(makeUnsupportedSubmission("sub_nw_0009", 9)).replace(
      '"revision":9',
      '"revision":9.000000000000001',
    );
    expect(() => parseNightWireSubmissionResultText(roundedSub, "room_night_wire")).toThrow();

    const roundedProblemStatus = JSON.stringify({
      type: "https://terminalq.local/problems/mandate-conflict",
      title: "Conflict",
      status: 409,
      detail: "The mandate update could not be accepted because of a conflict.",
      code: "stale_revision",
      instance: "/api/v1/rooms/room_night_wire/mandate",
    }).replace('"status":409', '"status":409.00000000000006');
    expect(() => parseNightWireProblemText(roundedProblemStatus, 409)).toThrow();
  });

  it("enforces BookCapStatus conditionals, Night Wire snapshot bounds, completed mandate briefing_artifact_id, and Session/Principal invariants", () => {
    const base = loadGoldenSnapshot();

    // Incomplete BookCapStatus for `over`
    const badCapOver = cloneSnapshot(base);
    const bookOver = badCapOver.artifacts.find((a) => a.kind === "book");
    if (bookOver && bookOver.kind === "book") {
      bookOver.cap_status = { status: "over", text: "Over" };
    }
    expect(() => parseNightWireSnapshotText(JSON.stringify(badCapOver), "room_night_wire")).toThrow();

    // Out-of-range BookCapStatus percentage
    const badCapRange = cloneSnapshot(base);
    const bookRange = badCapRange.artifacts.find((a) => a.kind === "book");
    if (bookRange && bookRange.kind === "book") {
      bookRange.cap_status = {
        status: "over",
        text: "AAPL over",
        symbol: "AAPL",
        weight_pct: 120,
        cap_pct: 15,
        over_pts: 105,
      };
    }
    expect(() => parseNightWireSnapshotText(JSON.stringify(badCapRange), "room_night_wire")).toThrow();

    // Contradictory populated detail on `not_evaluated`
    const badCapNotEval = cloneSnapshot(base);
    const bookNotEval = badCapNotEval.artifacts.find((a) => a.kind === "book");
    if (bookNotEval && bookNotEval.kind === "book") {
      bookNotEval.cap_status = {
        status: "not_evaluated",
        text: "Not evaluated",
        symbol: "AAPL",
        weight_pct: null,
        cap_pct: null,
        over_pts: null,
      };
    }
    expect(() =>
      parseNightWireSnapshotText(JSON.stringify(badCapNotEval), "room_night_wire"),
    ).toThrow();

    // Empty MandateOptions array
    const emptyRiskBands = cloneSnapshot(base);
    const mandateOpt = emptyRiskBands.artifacts.find((a) => a.kind === "mandate");
    if (mandateOpt && mandateOpt.kind === "mandate" && mandateOpt.options) {
      mandateOpt.options.risk_bands = [];
    }
    expect(() =>
      parseNightWireSnapshotText(JSON.stringify(emptyRiskBands), "room_night_wire"),
    ).toThrow();

    // Risk band cap_pct > 100 and empty horizon
    const badRiskBandCap = cloneSnapshot(base);
    const mandateCap = badRiskBandCap.artifacts.find((a) => a.kind === "mandate");
    if (mandateCap && mandateCap.kind === "mandate" && mandateCap.options) {
      mandateCap.options.risk_bands[0]!.cap_pct = 101;
    }
    expect(() =>
      parseNightWireSnapshotText(JSON.stringify(badRiskBandCap), "room_night_wire"),
    ).toThrow();

    const emptyHorizon = cloneSnapshot(base);
    const mandateHorizon = emptyHorizon.artifacts.find((a) => a.kind === "mandate");
    if (mandateHorizon && mandateHorizon.kind === "mandate") {
      mandateHorizon.horizon = "";
    }
    expect(() =>
      parseNightWireSnapshotText(JSON.stringify(emptyHorizon), "room_night_wire"),
    ).toThrow();

    // Participant mark > 4 chars and activity > 40 chars
    const longMark = cloneSnapshot(base);
    longMark.participants[1]!.mark = "TOOLONG";
    expect(() => parseNightWireSnapshotText(JSON.stringify(longMark), "room_night_wire")).toThrow();

    const longActivity = cloneSnapshot(base);
    longActivity.participants[1]!.activity = "x".repeat(41);
    expect(() =>
      parseNightWireSnapshotText(JSON.stringify(longActivity), "room_night_wire"),
    ).toThrow();

    // Empty position flag and empty provenance tag
    const emptyFlag = cloneSnapshot(base);
    const bookFlag = emptyFlag.artifacts.find((a) => a.kind === "book");
    if (bookFlag && bookFlag.kind === "book") {
      bookFlag.positions[0]!.flags = [""];
    }
    expect(() => parseNightWireSnapshotText(JSON.stringify(emptyFlag), "room_night_wire")).toThrow();

    const emptyProvTag = cloneSnapshot(base);
    const ledgerProv = emptyProvTag.artifacts.find((a) => a.kind === "ledger");
    if (ledgerProv && ledgerProv.kind === "ledger" && ledgerProv.provenance_entries) {
      ledgerProv.provenance_entries[0]!.tag = "";
    }
    expect(() =>
      parseNightWireSnapshotText(JSON.stringify(emptyProvTag), "room_night_wire"),
    ).toThrow();

    // > 6 starters
    const tooManyStarters = cloneSnapshot(base);
    tooManyStarters.starters = Array.from({ length: 7 }, (_, i) => ({
      starter_id: `str_s${i}`,
      label: `Starter ${i}`,
      prompt: `Prompt ${i}`,
    }));
    expect(() =>
      parseNightWireSnapshotText(JSON.stringify(tooManyStarters), "room_night_wire"),
    ).toThrow();

    // Completed changed MandateUpdateResult requires briefing_artifact_id (rejects omitted and null)
    const completedUpdate = loadGoldenMandateUpdate();
    const omittedBriefing = structuredClone(completedUpdate) as Record<string, unknown>;
    delete omittedBriefing.briefing_artifact_id;
    expect(() =>
      parseNightWireMandateUpdateResultText(JSON.stringify(omittedBriefing), "room_night_wire"),
    ).toThrow();

    const nullBriefing = structuredClone(completedUpdate);
    nullBriefing.briefing_artifact_id = null;
    expect(() =>
      parseNightWireMandateUpdateResultText(JSON.stringify(nullBriefing), "room_night_wire"),
    ).toThrow();

    // Session ID pattern and principal role/owner relationships
    const validSession: Session = {
      session_id: "ses_nw_04c7a",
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
    expect(parseNightWireSessionText(JSON.stringify(validSession)).session_id).toBe("ses_nw_04c7a");

    // Non-conforming session_id rejected
    expect(() =>
      parseNightWireSessionText(JSON.stringify({ ...validSession, session_id: "04-C7A" })),
    ).toThrow();

    // Human with role bot or non-null owner rejected
    expect(() =>
      parseNightWireSessionText(
        JSON.stringify({
          ...validSession,
          principal: { ...validSession.principal, role: "bot" },
        }),
      ),
    ).toThrow();
    expect(() =>
      parseNightWireSessionText(
        JSON.stringify({
          ...validSession,
          principal: { ...validSession.principal, owner_principal_id: "prn_other" },
        }),
      ),
    ).toThrow();

    // Bot with role member or null owner rejected
    expect(() =>
      parseNightWireSessionText(
        JSON.stringify({
          ...validSession,
          principal: {
            principal_id: "prn_atlas_bot",
            kind: "bot",
            display_name: "Atlas",
            role: "member",
            owner_principal_id: "prn_owner_human",
          },
        }),
      ),
    ).toThrow();
    expect(() =>
      parseNightWireSessionText(
        JSON.stringify({
          ...validSession,
          principal: {
            principal_id: "prn_atlas_bot",
            kind: "bot",
            display_name: "Atlas",
            role: "bot",
            owner_principal_id: null,
          },
        }),
      ),
    ).toThrow();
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

    expect(convergeNightWireSnapshot(snapshotV8, staleSnapshotV7).applied).toBe(false);
    expect(convergeNightWireSnapshot(snapshotV8, staleRevisionSameSeq).applied).toBe(false);
    expect(convergeNightWireSnapshot(snapshotV8, otherRoomSnapshot).applied).toBe(false);

    const sessionPayload: Session = {
      session_id: "ses_nw_04c7a",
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
      expect(hook.getState().session?.session_id).toBe("ses_nw_04c7a");
    });

    expect(hook.getState().revision).toBe(8);
    expect(hook.getState().watermark).toBe(48);
    expect(hook.getState().deskAgents).toHaveLength(5);
    expect(hook.getState().currentMandate?.risk_band).toBe("balanced");
    expect(hook.getState().currentBook?.cap_status?.status).toBe("over");
    expect(hook.getState().currentLedger?.conflict_count).toBe(1);
    expect(hook.getState().currentVerdict?.stance_label).toBe("HOLD & TRIM");
    expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0001");
    expect(hook.getState().sessionError).toBeNull();
    expect(connections).toHaveLength(1);
    expect(connections[0]!.options?.lastEventId).toBe(48);

    await act(async () => {
      await hook.getState().refresh();
    });

    expect(hook.getState().revision).toBe(8);
    expect(hook.getState().watermark).toBe(48);
  });

  it("detects sequence gaps starting from watermark 0 and recovers via snapshot before resuming", async () => {
    const emptySnapshot = loadGoldenSnapshot();
    emptySnapshot.revision = 0;
    emptySnapshot.room.revision = 0;
    emptySnapshot.watermark.event_seq = 0;

    const recoveredSnapshot = loadGoldenSnapshot();
    recoveredSnapshot.revision = 5;
    recoveredSnapshot.room.revision = 5;
    recoveredSnapshot.watermark.event_seq = 5;

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(recoveredSnapshot);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { transport, connections } = createControlledStreamTransport();

    const hook = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: emptySnapshot,
      fetchImplementation: fetchMock,
      streamTransport: transport,
    });

    expect(connections).toHaveLength(1);
    expect(connections[0]!.options?.lastEventId).toBe(0);

    // First event arrives with room_seq = 5 (gap from 0 -> 5, missing 1..4)
    const gapEvent: RoomEvent = {
      event_id: "evt_nw_0005",
      room_id: "room_night_wire",
      room_seq: 5,
      event_type: "artifact.published",
      entity_id: "brief_nw_0001",
      entity_revision: 1,
      cause: { kind: "submission", actor_principal_id: "prn_owner_human", request_id: "req_gap" },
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
      connections[0]!.handlers.onEvent(gapEvent);
    });

    await waitFor(() => {
      expect(hook.getState().lastResetReason).toBe("sequence_gap");
      expect(hook.getState().watermark).toBe(5);
      expect(connections).toHaveLength(2);
    });
    expect(connections[0]!.closed).toBe(true);
    expect(connections[1]!.options?.lastEventId).toBe(5);
  });

  it("keeps queued re-briefs pending when briefing_artifact_id is null, recovers from transient snapshot failures, and preserves state across no-op saves", async () => {
    vi.useFakeTimers();
    const snapshotV8 = loadGoldenSnapshot();
    const mandateUpdate = loadGoldenMandateUpdate();

    // Snapshot v9a has the NEW mandate but still the OLD briefing (rebrief still queued)
    const snapshotV9MandateOnly = cloneSnapshot(snapshotV8);
    snapshotV9MandateOnly.revision = 9;
    snapshotV9MandateOnly.room.revision = 9;
    snapshotV9MandateOnly.watermark.event_seq = 49;
    const oldMandateA = snapshotV9MandateOnly.artifacts.find((a) => a.kind === "mandate");
    if (oldMandateA && oldMandateA.kind === "mandate") {
      oldMandateA.status = "superseded";
    }
    snapshotV9MandateOnly.artifacts.push(mandateUpdate.mandate);

    // Snapshot v10 has BOTH the new mandate and the new briefing v2
    const snapshotV10Briefed = cloneSnapshot(snapshotV9MandateOnly);
    snapshotV10Briefed.revision = 10;
    snapshotV10Briefed.room.revision = 10;
    snapshotV10Briefed.watermark.event_seq = 50;
    const oldBriefing = snapshotV10Briefed.artifacts.find((a) => a.kind === "briefing");
    if (oldBriefing && oldBriefing.kind === "briefing") {
      oldBriefing.status = "superseded";
    }
    snapshotV10Briefed.artifacts.push({
      artifact_id: "brief_nw_0002",
      room_id: "room_night_wire",
      kind: "briefing",
      revision: 2,
      created_at: "2026-12-22T22:45:05Z",
      title: "The position is the risk; the print is only the trigger.",
      lede: "Conservative re-brief: cap AAPL at 10% before results.",
      version: 2,
      status: "current",
      supersedes: "brief_nw_0001",
      contribution_ids: ["ctb_nw_0002", "ctb_nw_0003"],
      evidence_ids: ["evd_local_positions"],
    });

    let patchCall = 0;
    let snapshotCall = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/mandate")) {
        patchCall += 1;
        if (patchCall === 1) {
          // Queued mandate update with briefing_artifact_id: null
          return jsonResponse({
            mandate: mandateUpdate.mandate,
            room_revision: 9,
            changed: true,
            rebrief_status: "queued",
            superseded_artifact_id: "mandate_nw_0001",
            briefing_artifact_id: null,
          });
        }
        // Subsequent no-op PATCH while queued re-brief is still in progress
        return jsonResponse({
          mandate: mandateUpdate.mandate,
          room_revision: 9,
          changed: false,
          rebrief_status: "unchanged",
          superseded_artifact_id: null,
          briefing_artifact_id: null,
        });
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        snapshotCall += 1;
        if (snapshotCall === 1) {
          // Immediate follow-up snapshot after PATCH fails transiently (503)
          return jsonResponse(
            {
              type: "https://terminalq.local/problems/unavailable",
              title: "Service unavailable",
              status: 503,
              detail: "The store is temporarily unavailable.",
              code: "store_unavailable",
              instance: "/api/v1/rooms/room_night_wire/snapshot",
            },
            503,
            "application/problem+json",
          );
        }
        if (snapshotCall === 2) {
          // Retry #1 returns new mandate but OLD briefing -> must stay isRebriefing: true
          return jsonResponse(snapshotV9MandateOnly);
        }
        // Retry #2 returns published brief_nw_0002 -> clears isRebriefing
        return jsonResponse(snapshotV10Briefed);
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
      pollingIntervalMs: 250,
    });

    act(() => {
      connections[0]!.handlers.onOpen();
    });

    // 1. Queued PATCH with briefing_artifact_id: null + transient 503 snapshot failure
    await act(async () => {
      await hook.getState().updateMandate({ risk_band: "conservative", expected_revision: 8 });
    });
    expect(hook.getState().isRebriefing).toBe(true);
    expect(snapshotCall).toBe(1);

    // 2. Subsequent no-op PATCH must NOT prematurely clear isRebriefing
    await act(async () => {
      await hook.getState().updateMandate({ risk_band: "conservative", expected_revision: 9 });
    });
    expect(hook.getState().isRebriefing).toBe(true);

    // 3. First retry returns mandate_nw_0002 with OLD brief_nw_0001 -> STILL isRebriefing
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(snapshotCall).toBe(2);
    expect(hook.getState().currentMandate?.artifact_id).toBe("mandate_nw_0002");
    expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0001");
    expect(hook.getState().isRebriefing).toBe(true);

    // 4. Second retry returns new brief_nw_0002 -> converges and clears isRebriefing
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(snapshotCall).toBe(3);
    expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0002");
    expect(hook.getState().isRebriefing).toBe(false);
    expect(hook.getState().briefingVersions.map((b) => b.artifact_id)).toEqual([
      "brief_nw_0002",
      "brief_nw_0001",
    ]);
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

    act(() => {
      connections[0]!.handlers.onOpen();
    });

    // Stale SSE event (room_seq <= 48) is ignored
    act(() => {
      connections[0]!.handlers.onEvent({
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
      });
    });
    expect(fetchMock).not.toHaveBeenCalled();

    // mandate.updated (seq 49) triggers re-briefing + snapshot refresh
    act(() => {
      connections[0]!.handlers.onEvent({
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
      });
    });
    expect(hook.getState().isRebriefing).toBe(true);

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledTimes(1);
    });

    // artifact.published (seq 50) publishes brief_nw_0002 and converges onto v9
    act(() => {
      connections[0]!.handlers.onEvent({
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
      });
    });

    await waitFor(() => {
      expect(hook.getState().revision).toBe(9);
      expect(hook.getState().watermark).toBe(50);
    });

    expect(hook.getState().isRebriefing).toBe(false);
    expect(hook.getState().currentMandate?.artifact_id).toBe("mandate_nw_0002");
    expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0002");
  });

  it("handles PATCH /mandate (no-op, effective, 409 conflict, 400 validation) and serializes overlapping submissions cleanly", async () => {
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
    const priorBriefing = snapshotV9.artifacts.find((a) => a.kind === "briefing");
    if (priorBriefing && priorBriefing.kind === "briefing") {
      priorBriefing.status = "superseded";
    }
    snapshotV9.artifacts.push(mandateUpdate.mandate);
    snapshotV9.artifacts.push({
      artifact_id: "brief_nw_0002",
      room_id: "room_night_wire",
      kind: "briefing",
      revision: 2,
      created_at: "2026-12-22T22:45:01Z",
      title: "The position is the risk; the print is only the trigger.",
      lede: "Conservative re-brief.",
      version: 2,
      status: "current",
      supersedes: "brief_nw_0001",
      contribution_ids: ["ctb_nw_0002"],
      evidence_ids: ["evd_local_positions"],
    });

    let patchCall = 0;
    const pendingSubmissions: Array<(response: Response) => void> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/mandate")) {
        expect(init?.method).toBe("PATCH");
        patchCall += 1;
        if (patchCall === 1) {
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
          return jsonResponse(mandateUpdate);
        }
        if (patchCall === 3) {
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
        return new Promise<Response>((resolveResponse) => {
          pendingSubmissions.push(resolveResponse);
        });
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

    // 1. No-op PATCH
    await act(async () => {
      const res = await hook.getState().updateMandate({ risk_band: "balanced", expected_revision: 8 });
      expect(res.changed).toBe(false);
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // 2. Effective PATCH converges cleanly
    await act(async () => {
      const res = await hook.getState().updateMandate({
        risk_band: "conservative",
        expected_revision: 8,
        idempotency_key: "idem_mandate_001",
      });
      expect(res.changed).toBe(true);
    });
    expect(hook.getState().revision).toBe(9);
    expect(hook.getState().isRebriefing).toBe(false);

    // 3. 409 conflict & 400 validation
    await act(async () => {
      await expect(
        hook.getState().updateMandate({ risk_band: "active", expected_revision: 1 }),
      ).rejects.toSatisfy(isMandateConflictProblemError);
    });
    expect(isMandateConflictProblemError(hook.getState().mandateProblem)).toBe(true);

    await act(async () => {
      await expect(hook.getState().updateMandate({ risk_band: "invalid" })).rejects.toSatisfy(
        isValidationProblemError,
      );
    });
    expect(isValidationProblemError(hook.getState().mandateProblem)).toBe(true);

    // 4. Overlapping submissions A and B: B finishes before A -> A must not overwrite B or clear isSubmitting early
    let promiseA!: Promise<SubmissionResult>;
    let promiseB!: Promise<SubmissionResult>;
    act(() => {
      promiseA = hook.getState().submitPrompt({
        prompt: "First prompt",
        idempotency_key: "idem_sub_0001",
        expected_revision: 9,
      });
      promiseB = hook.getState().submitPrompt({
        prompt: "Second prompt",
        idempotency_key: "idem_sub_0002",
        expected_revision: 9,
      });
    });

    expect(hook.getState().isSubmitting).toBe(true);
    expect(pendingSubmissions).toHaveLength(2);

    // Resolve B first -> isSubmitting stays true because A is still in flight
    await act(async () => {
      pendingSubmissions[1]!(jsonResponse(makeUnsupportedSubmission("sub_nw_0002", 9)));
      await promiseB;
    });
    expect(hook.getState().isSubmitting).toBe(true);
    expect(hook.getState().lastSubmissionResult?.submission_id).toBe("sub_nw_0002");

    // Resolve older A last -> isSubmitting clears, but newer B remains lastSubmissionResult
    await act(async () => {
      pendingSubmissions[0]!(jsonResponse(makeUnsupportedSubmission("sub_nw_0001", 9)));
      await promiseA;
    });
    expect(hook.getState().isSubmitting).toBe(false);
    expect(hook.getState().lastSubmissionResult?.submission_id).toBe("sub_nw_0002");
  });

  it("rejects mismatched session principal identities and surfaces non-auth session load errors", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const rooms = loadGoldenRooms();
    const onAuthorizationLost = vi.fn();

    const mismatchedSession: Session = {
      session_id: "ses_nw_other",
      principal: {
        principal_id: "prn_other_human",
        kind: "human",
        display_name: "Other User",
        role: "member",
        owner_principal_id: null,
      },
      mode: "synthetic",
      issued_at: "2026-12-22T22:41:00Z",
      expires_at: "2026-12-23T22:41:00Z",
    };

    const fetchMismatch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/session")) {
        return jsonResponse(mismatchedSession);
      }
      if (url.endsWith("/rooms")) {
        return jsonResponse(rooms);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { transport: transport1 } = createControlledStreamTransport();
    const hook1 = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotV8,
      fetchImplementation: fetchMismatch,
      streamTransport: transport1,
      loadSession: true,
      onAuthorizationLost,
    });

    await waitFor(() => {
      expect(hook1.getState().authorizationLost).toBe(true);
    });
    expect(hook1.getState().session).toBeNull();
    expect(hook1.getState().snapshot).toBeNull();
    expect(onAuthorizationLost).toHaveBeenCalledWith("identity_changed");

    hook1.unmount();

    // Non-auth 503 on /session surfaces sessionError
    const fetch503 = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/session")) {
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/unavailable",
            title: "Service unavailable",
            status: 503,
            detail: "The store is temporarily unavailable.",
            code: "store_unavailable",
            instance: "/api/v1/session",
          },
          503,
          "application/problem+json",
        );
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { transport: transport2 } = createControlledStreamTransport();
    const hook2 = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotV8,
      fetchImplementation: fetch503,
      streamTransport: transport2,
      loadSession: true,
    });

    await waitFor(() => {
      expect(hook2.getState().sessionError).not.toBeNull();
    });
    expect(hook2.getState().session).toBeNull();
    expect(hook2.getState().status).toBe("ready");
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

    act(() => {
      connections[0]!.handlers.onError(new Error("SSE dropped"));
    });
    expect(hook.getState().streamStatus).toBe("connecting");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(connections).toHaveLength(2);

    act(() => {
      connections[1]!.handlers.onError(new Error("SSE unavailable"));
    });
    expect(hook.getState().streamStatus).toBe("polling");
    expect(hook.getState().transportMode).toBe("polling");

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

  it("recovers from replay_expired reset and on authorization_changed aborts in-flight scoped requests + refreshes roomsList", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const snapshotV10 = cloneSnapshot(snapshotV8);
    snapshotV10.revision = 10;
    snapshotV10.room.revision = 10;
    snapshotV10.watermark.event_seq = 60;
    const rooms = loadGoldenRooms();

    let sessionSignal: AbortSignal | undefined;
    let mutationSignal: AbortSignal | undefined;
    let roomsFetched = false;

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/session")) {
        sessionSignal = init?.signal ?? undefined;
        return new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () =>
            reject(new DOMException("Aborted", "AbortError")),
          );
        });
      }
      if (url.endsWith("/rooms/room_night_wire/submissions")) {
        mutationSignal = init?.signal ?? undefined;
        return new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () =>
            reject(new DOMException("Aborted", "AbortError")),
          );
        });
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(snapshotV10);
      }
      if (url.endsWith("/rooms")) {
        roomsFetched = true;
        return jsonResponse(rooms);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const onAuthorizationLost = vi.fn();
    const onRoomsRefreshed = vi.fn();
    const { transport, connections } = createControlledStreamTransport();

    const hook = renderDeskHook({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotV8,
      fetchImplementation: fetchMock,
      streamTransport: transport,
      loadSession: true,
      onAuthorizationLost,
      onRoomsRefreshed,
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

    // Start an in-flight submission while /session is still pending
    let pendingSubPromise!: Promise<SubmissionResult>;
    act(() => {
      pendingSubPromise = hook.getState().submitPrompt({
        prompt: "In-flight prompt",
        idempotency_key: "idem_inflight_01",
      });
    });
    // Suppress unhandled rejection when aborted
    pendingSubPromise.catch(() => undefined);

    // authorization_changed aborts session + mutation, stops stream, clears snapshot, refreshes roomsList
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
    expect(sessionSignal?.aborted).toBe(true);
    expect(mutationSignal?.aborted).toBe(true);
    expect(onAuthorizationLost).toHaveBeenCalledWith("authorization_changed");

    await waitFor(() => {
      expect(roomsFetched).toBe(true);
      expect(hook.getState().availableRooms?.rooms).toHaveLength(rooms.rooms.length);
    });
    expect(onRoomsRefreshed).toHaveBeenCalledTimes(1);
  });

  it("ignores out-of-order lower-revision mandate updates and superseded briefing events during queued re-briefs", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const mandateUpdateV2 = loadGoldenMandateUpdate();

    const mandateV3 = structuredClone(mandateUpdateV2.mandate);
    mandateV3.artifact_id = "mandate_nw_0003";
    mandateV3.revision = 3;
    mandateV3.risk_band = "active";

    // Snapshot with mandate_nw_0003 + OLD brief_nw_0001 (queued re-brief still pending)
    const snapshotV10MandateOnly = cloneSnapshot(snapshotV8);
    snapshotV10MandateOnly.revision = 10;
    snapshotV10MandateOnly.room.revision = 10;
    snapshotV10MandateOnly.watermark.event_seq = 50;
    const oldMandateA = snapshotV10MandateOnly.artifacts.find((a) => a.kind === "mandate");
    if (oldMandateA && oldMandateA.kind === "mandate") {
      oldMandateA.status = "superseded";
    }
    snapshotV10MandateOnly.artifacts.push(mandateV3);

    // Snapshot with mandate_nw_0003 + NEW brief_nw_0003 (re-brief complete)
    const snapshotV11Briefed = cloneSnapshot(snapshotV10MandateOnly);
    snapshotV11Briefed.revision = 11;
    snapshotV11Briefed.room.revision = 11;
    snapshotV11Briefed.watermark.event_seq = 51;
    const oldBriefingB = snapshotV11Briefed.artifacts.find((a) => a.kind === "briefing");
    if (oldBriefingB && oldBriefingB.kind === "briefing") {
      oldBriefingB.status = "superseded";
    }
    snapshotV11Briefed.artifacts.push({
      artifact_id: "brief_nw_0003",
      room_id: "room_night_wire",
      kind: "briefing",
      revision: 3,
      created_at: "2026-12-22T22:46:01Z",
      title: "Active re-brief.",
      lede: "Active band hold through print.",
      version: 3,
      status: "current",
      supersedes: "brief_nw_0001",
      contribution_ids: ["ctb_nw_0002"],
      evidence_ids: ["evd_local_positions"],
    });

    let resolveOlderPatch!: (response: Response) => void;
    let snapshotToReturn: RoomSnapshot = snapshotV10MandateOnly;

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/mandate")) {
        return new Promise<Response>((resolveResponse) => {
          resolveOlderPatch = resolveResponse;
        });
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(snapshotToReturn);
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

    act(() => {
      connections[0]!.handlers.onOpen();
    });

    // 1. Start an older PATCH (which will return rev 2 mandate_nw_0002)
    let olderPatchPromise!: Promise<MandateUpdateResult>;
    act(() => {
      olderPatchPromise = hook.getState().updateMandate({
        risk_band: "conservative",
        expected_revision: 8,
      });
    });

    // 2. Before older PATCH resolves, SSE delivers a NEWER rev 3 mandate.updated (queued, briefing_artifact_id: null)
    act(() => {
      connections[0]!.handlers.onEvent({
        event_id: "evt_nw_0049",
        room_id: "room_night_wire",
        room_seq: 49,
        event_type: "mandate.updated",
        entity_id: "mandate_nw_0003",
        entity_revision: 3,
        cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_r3" },
        occurred_at: "2026-12-22T22:45:30Z",
        payload: {
          artifact_id: "mandate_nw_0003",
          revision: 3,
          risk_band: "active",
          horizon: "10y",
          coverage: "usdm",
          summary: "Active · 22% cap · 10Y · US+DM",
          rebrief_status: "queued",
          superseded_artifact_id: "mandate_nw_0001",
          briefing_artifact_id: null,
        },
      });
    });
    expect(hook.getState().isRebriefing).toBe(true);

    // 3. Now older PATCH (rev 2 mandate_nw_0002) resolves out of order -> must NOT corrupt pendingRebrief
    await act(async () => {
      resolveOlderPatch(jsonResponse(mandateUpdateV2));
      await olderPatchPromise;
    });
    expect(hook.getState().isRebriefing).toBe(true);

    // 4. SSE emits a `superseded` artifact.published for the OLD briefing brief_nw_0001 -> must NOT clear isRebriefing
    act(() => {
      connections[0]!.handlers.onEvent({
        event_id: "evt_nw_0050",
        room_id: "room_night_wire",
        room_seq: 50,
        event_type: "artifact.published",
        entity_id: "brief_nw_0001",
        entity_revision: 1,
        cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_r3" },
        occurred_at: "2026-12-22T22:45:40Z",
        payload: {
          artifact_id: "brief_nw_0001",
          artifact_kind: "briefing",
          revision: 1,
          version: 1,
          status: "superseded",
        },
      });
    });

    await waitFor(() => {
      expect(hook.getState().watermark).toBe(50);
    });
    expect(hook.getState().isRebriefing).toBe(true);

    // 5. SSE emits `current` brief_nw_0003 (version 3) and snapshot converges cleanly onto rev 3 + brief_nw_0003
    snapshotToReturn = snapshotV11Briefed;
    act(() => {
      connections[0]!.handlers.onEvent({
        event_id: "evt_nw_0051",
        room_id: "room_night_wire",
        room_seq: 51,
        event_type: "artifact.published",
        entity_id: "brief_nw_0003",
        entity_revision: 3,
        cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_r3" },
        occurred_at: "2026-12-22T22:46:01Z",
        payload: {
          artifact_id: "brief_nw_0003",
          artifact_kind: "briefing",
          revision: 3,
          version: 3,
          status: "current",
        },
      });
    });

    await waitFor(() => {
      expect(hook.getState().watermark).toBe(51);
      expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0003");
    });
    expect(hook.getState().isRebriefing).toBe(false);
  });

  it("ignores stale loadSession error responses that finish parsing after scope switch", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const otherSnapshot = cloneSnapshot(snapshotV8);
    otherSnapshot.room.room_id = "room_other";

    let resolveErrorBody!: (body: string) => void;
    const deferred503Response = {
      ok: false,
      status: 503,
      headers: new Headers({ "Content-Type": "application/problem+json" }),
      body: null,
      text: () =>
        new Promise<string>((resolveText) => {
          resolveErrorBody = resolveText;
        }),
    } as unknown as Response;

    let sessionCalls = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/session")) {
        sessionCalls += 1;
        if (sessionCalls === 1) {
          return deferred503Response;
        }
        return jsonResponse({
          session_id: "ses_nw_new",
          principal: {
            principal_id: "prn_owner_human",
            kind: "human",
            display_name: "Demo Owner",
            role: "owner",
            owner_principal_id: null,
          },
          mode: "synthetic",
          issued_at: "2026-12-22T22:41:00Z",
          expires_at: "2026-12-23T22:41:00Z",
        });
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
      loadSession: true,
    });

    await waitFor(() => {
      expect(sessionCalls).toBe(1);
    });

    // Switch room BEFORE the first /session 503 problem body finishes reading
    hook.rerenderHook({
      roomId: "room_other",
      principalId: "prn_owner_human",
      initialSnapshot: otherSnapshot,
      fetchImplementation: fetchMock,
      streamTransport: transport,
      loadSession: true,
    });

    await waitFor(() => {
      expect(hook.getState().session?.session_id).toBe("ses_nw_new");
    });

    // Now resolve the stale 503 body from the previous scope -> must NOT overwrite sessionError
    await act(async () => {
      resolveErrorBody(
        JSON.stringify({
          type: "https://terminalq.local/problems/unavailable",
          title: "Service unavailable",
          status: 503,
          detail: "The store is temporarily unavailable.",
          code: "store_unavailable",
          instance: "/api/v1/session",
        }),
      );
      await Promise.resolve();
    });

    expect(hook.getState().sessionError).toBeNull();
    expect(hook.getState().session?.session_id).toBe("ses_nw_new");
  });

  it("prevents intermediate rev-2 briefings from prematurely converging a rev-3 re-brief and honors higher-revision earlier-dispatched mandate updates", async () => {
    const snapshotV8 = loadGoldenSnapshot();
    const mandateUpdateV2 = loadGoldenMandateUpdate();

    const mandateV3 = structuredClone(mandateUpdateV2.mandate);
    mandateV3.artifact_id = "mandate_nw_0003";
    mandateV3.revision = 3;
    mandateV3.risk_band = "active";

    // Snapshot with mandate_nw_0003 + intermediate rev-2 briefing (brief_nw_0002)
    const snapshotWithIntermediateV2Briefing = cloneSnapshot(snapshotV8);
    snapshotWithIntermediateV2Briefing.revision = 10;
    snapshotWithIntermediateV2Briefing.room.revision = 10;
    snapshotWithIntermediateV2Briefing.watermark.event_seq = 50;
    const oldMandate = snapshotWithIntermediateV2Briefing.artifacts.find((a) => a.kind === "mandate");
    if (oldMandate && oldMandate.kind === "mandate") {
      oldMandate.status = "superseded";
    }
    const oldBriefing = snapshotWithIntermediateV2Briefing.artifacts.find(
      (a) => a.kind === "briefing",
    );
    if (oldBriefing && oldBriefing.kind === "briefing") {
      oldBriefing.status = "superseded";
    }
    snapshotWithIntermediateV2Briefing.artifacts.push(mandateV3);
    snapshotWithIntermediateV2Briefing.artifacts.push({
      artifact_id: "brief_nw_0002",
      room_id: "room_night_wire",
      kind: "briefing",
      revision: 2,
      created_at: "2026-12-22T22:45:10Z",
      title: "Intermediate rev-2 briefing",
      lede: "Conservative re-brief.",
      version: 2,
      status: "current",
      supersedes: "brief_nw_0001",
      contribution_ids: ["ctb_nw_0002"],
      evidence_ids: ["evd_local_positions"],
    });

    // Final snapshot with target brief_nw_0003
    const snapshotWithTargetV3Briefing = cloneSnapshot(snapshotWithIntermediateV2Briefing);
    snapshotWithTargetV3Briefing.revision = 11;
    snapshotWithTargetV3Briefing.room.revision = 11;
    snapshotWithTargetV3Briefing.watermark.event_seq = 51;
    const v2Brief = snapshotWithTargetV3Briefing.artifacts.find(
      (a) => a.kind === "briefing" && a.artifact_id === "brief_nw_0002",
    );
    if (v2Brief && v2Brief.kind === "briefing") {
      v2Brief.status = "superseded";
    }
    snapshotWithTargetV3Briefing.artifacts.push({
      artifact_id: "brief_nw_0003",
      room_id: "room_night_wire",
      kind: "briefing",
      revision: 3,
      created_at: "2026-12-22T22:46:01Z",
      title: "Target rev-3 briefing",
      lede: "Active re-brief.",
      version: 3,
      status: "current",
      supersedes: "brief_nw_0002",
      contribution_ids: ["ctb_nw_0002"],
      evidence_ids: ["evd_local_positions"],
    });

    const pendingPatches: Array<(response: Response) => void> = [];
    let snapshotToReturn: RoomSnapshot = snapshotWithIntermediateV2Briefing;

    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms/room_night_wire/mandate")) {
        return new Promise<Response>((resolveResponse) => {
          pendingPatches.push(resolveResponse);
        });
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(snapshotToReturn);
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

    act(() => {
      connections[0]!.handlers.onOpen();
    });

    // Dispatch attempt 1 (will commit at rev 3 queued with target brief_nw_0003) and attempt 2 (resolves first as no-op)
    let attempt1!: Promise<MandateUpdateResult>;
    let attempt2!: Promise<MandateUpdateResult>;
    act(() => {
      attempt1 = hook.getState().updateMandate({ risk_band: "active" });
      attempt2 = hook.getState().updateMandate({ risk_band: "balanced" });
    });

    // Attempt 2 resolves first as a no-op
    await act(async () => {
      pendingPatches[1]!(
        jsonResponse({
          mandate: snapshotV8.artifacts.find((a) => a.kind === "mandate"),
          room_revision: 8,
          changed: false,
          rebrief_status: "unchanged",
          superseded_artifact_id: null,
          briefing_artifact_id: null,
        }),
      );
      await attempt2;
    });
    expect(hook.getState().isRebriefing).toBe(false);

    // Attempt 1 (isLatest === false) resolves second with strictly newer rev 3 targeting brief_nw_0003
    // Even though snapshot currently holds intermediate brief_nw_0002 (v2 > v1), it MUST stay isRebriefing: true!
    await act(async () => {
      pendingPatches[0]!(
        jsonResponse({
          mandate: mandateV3,
          room_revision: 10,
          changed: true,
          rebrief_status: "queued",
          superseded_artifact_id: "mandate_nw_0001",
          briefing_artifact_id: "brief_nw_0003",
        }),
      );
      await attempt1;
    });
    expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0002");
    expect(hook.getState().isRebriefing).toBe(true);

    // An intermediate `artifact.published` for brief_nw_0002 MUST NOT overwrite target brief_nw_0003
    act(() => {
      connections[0]!.handlers.onEvent({
        event_id: "evt_nw_0050",
        room_id: "room_night_wire",
        room_seq: 50,
        event_type: "artifact.published",
        entity_id: "brief_nw_0002",
        entity_revision: 2,
        cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_r2" },
        occurred_at: "2026-12-22T22:45:10Z",
        payload: {
          artifact_id: "brief_nw_0002",
          artifact_kind: "briefing",
          revision: 2,
          version: 2,
          status: "current",
        },
      });
    });
    await waitFor(() => {
      expect(hook.getState().watermark).toBe(50);
    });
    expect(hook.getState().isRebriefing).toBe(true);

    // Once target brief_nw_0003 arrives, convergence completes cleanly
    snapshotToReturn = snapshotWithTargetV3Briefing;
    act(() => {
      connections[0]!.handlers.onEvent({
        event_id: "evt_nw_0051",
        room_id: "room_night_wire",
        room_seq: 51,
        event_type: "artifact.published",
        entity_id: "brief_nw_0003",
        entity_revision: 3,
        cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_r3" },
        occurred_at: "2026-12-22T22:46:01Z",
        payload: {
          artifact_id: "brief_nw_0003",
          artifact_kind: "briefing",
          revision: 3,
          version: 3,
          status: "current",
        },
      });
    });
    await waitFor(() => {
      expect(hook.getState().currentBriefing?.artifact_id).toBe("brief_nw_0003");
    });
    expect(hook.getState().isRebriefing).toBe(false);
  });
});
