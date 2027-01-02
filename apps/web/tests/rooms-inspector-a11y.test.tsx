import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  RebriefComparison,
  type RebriefMandateVersion,
  type RebriefSynthesisSnapshot,
} from "../src/components/RebriefComparison";
import type { ComposerPolicy, ComposerPreviewTransport } from "../src/components/RoomComposer";
import {
  InspectorAlertsBanner,
  RoomInspector,
  type InspectorBookData,
  type InspectorBriefingData,
  type InspectorClaimLink,
  type InspectorEvidenceItem,
  type InspectorLedgerData,
  type InspectorMissingVoice,
  type InspectorToolReceipt,
  type InspectorVerdictData,
} from "../src/components/RoomInspector";
import {
  RoomSearchPinsPanel,
  type PinPanelItem,
  type SearchPanelQuery,
  type SearchPanelResult,
} from "../src/components/RoomSearchPinsPanel";
import {
  RoomsWorkspaceLayout,
  type WorkspaceLiveAnnouncement,
  type WorkspaceStreamStatus,
} from "../src/components/RoomsWorkspaceLayout";
import type { ThreadContribution } from "../src/components/MessageThreadList";
import type { RailRoomMember, RailRoomSummary } from "../src/components/RoomsRail";

import { buildRoomInspectorBots } from "../src/TerminalQApp";
import type { BadgeBotSummary } from "../src/components/BotCapabilityBadge";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const EVIDENCE_FIXTURE: readonly InspectorEvidenceItem[] = [
  {
    evidence_id: "ev_filing_01",
    room_id: "room_night_wire",
    source_name: "SEC EDGAR 10-Q",
    source_kind: "filing",
    title: "Q4 Services margin disclosure",
    locator: "10-Q Note 4 · p. 18",
    excerpt: "Services gross margin expanded 180 bps year over year to 74.1%.",
    observation_time: "2026-01-15T21:30:00Z",
    retrieved_at: "2026-01-15T21:31:12Z",
    visibility: "shared",
    conflict_group_id: null,
  },
  {
    evidence_id: "ev_quote_02",
    room_id: "room_night_wire",
    source_name: "Finnhub Consensus",
    source_kind: "market_data",
    title: "Q4 EPS consensus feed",
    locator: "finnhub:AAPL:2026Q4",
    excerpt: "Reported consensus EPS $2.42 vs desk filing model $2.46.",
    observation_time: "2026-01-15T21:58:00Z",
    retrieved_at: "2026-01-15T21:58:09Z",
    visibility: "shared",
    conflict_group_id: "cg_eps_q4",
  },
  {
    evidence_id: "ev_book_03",
    room_id: "room_night_wire",
    source_name: "Authorized Portfolio Book",
    source_kind: "portfolio",
    title: "Single-name concentration cap check",
    locator: "book:snap_20260115",
    excerpt: "AAPL weight at 22.1% exceeds balanced 15.0% single-name cap by 7.1 pts.",
    observation_time: "2026-01-15T21:59:00Z",
    retrieved_at: "2026-01-15T21:59:02Z",
    visibility: "shared",
    conflict_group_id: null,
  },
];

const CLAIMS_FIXTURE: readonly InspectorClaimLink[] = [
  {
    claim_id: "clm_margin",
    statement: "Services margin expansion supports holding the core equity position.",
    contribution_id: "cnt_dispatch_1",
    author_display_name: "Desk Wire",
    recorded_at: "2026-01-15T21:35:00Z",
    evidence_ids: ["ev_filing_01"],
  },
  {
    claim_id: "clm_cap",
    statement: "AAPL concentration exceeds the 15% single-name cap and requires trimming.",
    contribution_id: "cnt_dispatch_2",
    author_display_name: "Risk Desk",
    recorded_at: "2026-01-15T21:36:00Z",
    evidence_ids: ["ev_book_03", "ev_quote_02"],
  },
];

const VERDICT_V1_FIXTURE: InspectorVerdictData = {
  artifact_id: "art_verdict_v1",
  verdict: "Hold core position and trim overweight single-name exposure back to 15% cap.",
  verdict_code: "HOLD_AND_TRIM",
  confidence_label: "High confidence",
  stance_label: "HOLD & TRIM",
  move_summary: "−7.1 pts to 15% · ≈ $8,650",
  window_label: "into strength, before 06 Jan",
  foot_note: "3 sources · quotes 21:59 UTC · filings FY2025 · high confidence",
  dissent: [
    {
      dissent_id: "dis_risk_1",
      contributor: {
        principal_id: "prn_risk_bot",
        kind: "bot",
        display_name: "Risk Desk",
        handle: "@risk",
      },
      label: "objection",
      position: "Trim immediately rather than staggering into strength",
      rationale: "Concentration cap breach exceeds tolerance ahead of earnings volatility.",
      evidence_ids: ["ev_book_03"],
    },
  ],
};

const VERDICT_V2_FIXTURE: InspectorVerdictData = {
  artifact_id: "art_verdict_v2",
  verdict: "Hold full AAPL weight without trimming under expanded 25% growth mandate cap.",
  verdict_code: "HOLD_FULL",
  confidence_label: "Moderate confidence",
  stance_label: "HOLD FULL",
  move_summary: "0.0 pts · within 25% cap",
  window_label: "review post-earnings",
  foot_note: "3 sources · re-briefed under Growth 25% mandate",
  dissent: [
    {
      dissent_id: "dis_risk_2",
      contributor: {
        principal_id: "prn_risk_bot",
        kind: "bot",
        display_name: "Risk Desk",
        handle: "@risk",
      },
      label: "challenge",
      position: "EPS provider disagreement remains unresolved",
      rationale: "Finnhub and filing model still diverge by $0.04 on Q4 EPS.",
      evidence_ids: ["ev_quote_02"],
    },
  ],
};

const BRIEFING_V1_FIXTURE: InspectorBriefingData = {
  artifact_id: "art_briefing_v1",
  title: "AAPL Q4 Pre-Earnings Synthesis",
  lede: "Hold core AAPL while trimming 7.1 pts back inside the 15% Balanced cap.",
  version: 1,
  status: "current",
  created_at: "2026-01-15T22:00:00Z",
  question_title: "Should we trim AAPL before Q4 earnings?",
  question_contribution_id: "cnt_root_1",
  mandate_artifact_id: "art_mandate_v1",
  mandate_version: 1,
  mandate_summary: "Balanced · 15% cap · 10Y · US+DM",
  contributors: [
    { principal_id: "prn_wire_bot", display_name: "Desk Wire", handle: "@wire" },
    { principal_id: "prn_risk_bot", display_name: "Risk Desk", handle: "@risk" },
  ],
  contribution_ids: ["cnt_dispatch_1", "cnt_dispatch_2"],
  evidence_ids: ["ev_filing_01", "ev_book_03"],
};

const LEDGER_FIXTURE: InspectorLedgerData = {
  artifact_id: "art_ledger_1",
  source_count: 3,
  conflict_count: 1,
  entries: [
    {
      entry_id: "ldg_ok_1",
      tag: "SEC EDGAR",
      text: "10-Q filing verified against issuer accession",
      status: "ok",
      recorded_at: "2026-01-15T21:31:12Z",
      evidence_ids: ["ev_filing_01"],
    },
    {
      entry_id: "ldg_flag_1",
      tag: "FINNHUB",
      text: "EPS differs $0.04 between consensus feed and filing model",
      status: "flag",
      recorded_at: "2026-01-15T21:58:09Z",
      evidence_ids: ["ev_quote_02"],
    },
    {
      entry_id: "ldg_warn_1",
      tag: "PORTFOLIO",
      text: "Single-name cap alert active on AAPL",
      status: "warn",
      recorded_at: "2026-01-15T21:59:02Z",
      evidence_ids: ["ev_book_03"],
    },
  ],
  note: "Synthetic demo · not advice.",
};

const MISSING_VOICES_FIXTURE: readonly InspectorMissingVoice[] = [
  {
    principal_id: "prn_macro_bot",
    display_name: "Macro Desk",
    reason: "timed_out",
    detail: "Yield-curve sensitivity run timed out after 30s; synthesis filed without macro voice.",
  },
];

const BOOK_FIXTURE: InspectorBookData = {
  artifact_id: "art_book_1",
  as_of: "2026-01-15T21:59:00Z",
  cap_status: {
    status: "over",
    text: "AAPL 22.1% exceeds 15.0% single-name cap (+7.1 pts)",
  },
  target_mix_display: "Target 84% eq · 15% FI · 1% cash",
  positions: [
    {
      position_id: "pos_aapl",
      symbol: "AAPL",
      name: "Apple Inc.",
      weight_pct: 22.1,
      weight_display: "22.1%",
      market_value: 26920,
      market_value_display: "$26,920",
      status_label: "OVER CAP",
      last_display: "224.18",
      change_display: "+0.84%",
      flags: ["cap"],
    },
    {
      position_id: "pos_vti",
      symbol: "VTI",
      name: "Total Stock Market ETF",
      weight_pct: 61.9,
      weight_display: "61.9%",
      market_value: 75400,
      market_value_display: "$75,400",
      status_label: "CORE",
      last_display: "291.40",
      change_display: "+0.21%",
    },
  ],
  totals: {
    market_value: 121820,
    market_value_display: "$121,820",
    position_count: 2,
  },
  warnings: ["Cash sweep balances reflect prior-day settlement."],
};

const RECEIPTS_FIXTURE: readonly InspectorToolReceipt[] = [
  {
    tool_call_id: "tc_edgar_01",
    run_id: "run_wire_1",
    turn_id: "trn_01",
    room_id: "room_night_wire",
    bot_id: "desk_wire",
    bot_version: 3,
    tool_id: "edgar.fetch_filing",
    tool_version: "1.2.0",
    status: "succeeded",
    execution_mode: "synthetic",
    canonical_args_digest: "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
    safe_input_summary: "ticker=AAPL form=10-Q section=Note4",
    outcome_summary: "Extracted Q4 Services gross margin table (180 bps YoY).",
    approval_id: null,
    approval_status: null,
    evidence_ids: ["ev_filing_01"],
    isolation: {
      backend: "synthetic",
      network_egress: "none",
      read_only_root_fs: true,
      limit_exceeded: null,
      vault_ref: null,
    },
    cost: {
      tokens_used: 412,
      duration_ms: 185,
      estimated_cost_micros: 0,
      currency: "USD",
      quota_bucket: "local",
    },
    post_revocation_redacted: false,
    warnings: [],
    requested_at: "2026-01-15T21:31:10Z",
    started_at: "2026-01-15T21:31:10Z",
    completed_at: "2026-01-15T21:31:12Z",
  },
  {
    tool_call_id: "tc_book_02",
    run_id: "run_risk_2",
    turn_id: "trn_01",
    room_id: "room_night_wire",
    bot_id: "risk_desk",
    bot_version: 2,
    tool_id: "portfolio.check_caps",
    tool_version: "1.0.4",
    status: "succeeded",
    execution_mode: "live",
    canonical_args_digest: "f6e5d4c3b2a1f6e5d4c3b2a1f6e5d4c3b2a1f6e5d4c3b2a1f6e5d4c3b2a1f6e5",
    safe_input_summary: "book=authorized_current cap_pct=15",
    outcome_summary: "Flagged AAPL concentration +7.1 pts over single-name cap.",
    approval_id: "apr_book_02",
    approval_status: "approved",
    evidence_ids: ["ev_book_03"],
    isolation: {
      backend: "docker",
      network_egress: "brokered_allowlist",
      read_only_root_fs: true,
      limit_exceeded: null,
      vault_ref: "vref_demo_book",
    },
    cost: {
      tokens_used: 290,
      duration_ms: 94,
      estimated_cost_micros: 0,
      currency: "USD",
      quota_bucket: "local",
    },
    post_revocation_redacted: true,
    warnings: ["Brokered read scoped to single invocation."],
    requested_at: "2026-01-15T21:59:00Z",
    started_at: "2026-01-15T21:59:00Z",
    completed_at: "2026-01-15T21:59:02Z",
  },
];

const MANDATE_VERSIONS_FIXTURE: readonly RebriefMandateVersion[] = [
  Object.freeze({
    artifact_id: "art_mandate_v2",
    version: 2,
    revision: 8,
    status: "current",
    risk_band: "growth",
    horizon: "15y",
    coverage: "global",
    summary: "Growth · 25% cap · 15Y · Global",
    supersedes_artifact_id: "art_mandate_v1",
    linked_briefing_artifact_id: "art_briefing_v2",
    changed_fields: Object.freeze(["risk_band", "horizon", "coverage"]),
    created_at: "2026-01-15T22:10:00Z",
  }),
  Object.freeze({
    artifact_id: "art_mandate_v1",
    version: 1,
    revision: 4,
    status: "superseded",
    risk_band: "balanced",
    horizon: "10y",
    coverage: "usdm",
    summary: "Balanced · 15% cap · 10Y · US+DM",
    supersedes_artifact_id: null,
    linked_briefing_artifact_id: "art_briefing_v1",
    changed_fields: Object.freeze([]),
    created_at: "2026-01-15T20:00:00Z",
  }),
];

const SYNTHESES_FIXTURE: readonly RebriefSynthesisSnapshot[] = [
  Object.freeze({
    artifact_id: "art_briefing_v2",
    version: 2,
    status: "current",
    title: "AAPL Q4 Pre-Earnings Synthesis (Growth Mandate)",
    lede: "Hold full 22.1% AAPL position with no trim required under the 25% Growth cap.",
    created_at: "2026-01-15T22:12:00Z",
    mandate_artifact_id: "art_mandate_v2",
    supersedes: "art_briefing_v1",
    contribution_ids: Object.freeze(["cnt_dispatch_1", "cnt_dispatch_3"]),
    evidence_ids: Object.freeze(["ev_filing_01", "ev_quote_02", "ev_book_03"]),
    verdict: VERDICT_V2_FIXTURE,
  }),
  Object.freeze({
    artifact_id: "art_briefing_v1",
    version: 1,
    status: "superseded",
    title: "AAPL Q4 Pre-Earnings Synthesis",
    lede: "Hold core AAPL while trimming 7.1 pts back inside the 15% Balanced cap.",
    created_at: "2026-01-15T22:00:00Z",
    mandate_artifact_id: "art_mandate_v1",
    supersedes: null,
    contribution_ids: Object.freeze(["cnt_dispatch_1", "cnt_dispatch_2"]),
    evidence_ids: Object.freeze(["ev_filing_01", "ev_book_03"]),
    verdict: VERDICT_V1_FIXTURE,
  }),
];

const ROOMS_FIXTURE: readonly RailRoomSummary[] = [
  {
    room_id: "room_night_wire",
    title: "Night Wire",
    role: "owner",
    room_role: "owner",
    room_kind: "persistent",
    room_status: "active",
    unread_counts: { unread_replies: 2, unread_mentions: 1, unread_approvals: 0 },
  },
  {
    room_id: "room_general_ops",
    title: "Architecture Desk",
    role: "owner",
    room_role: "owner",
    room_kind: "persistent",
    room_status: "active",
    unread_counts: { unread_replies: 0, unread_mentions: 0, unread_approvals: 1 },
  },
];

const MEMBERS_FIXTURE: readonly RailRoomMember[] = [
  {
    principal_id: "prn_owner",
    kind: "human",
    display_name: "Demo Owner",
    handle: "@owner",
    room_role: "owner",
    status: "active",
  },
  {
    principal_id: "prn_wire_bot",
    kind: "bot",
    display_name: "Desk Wire",
    handle: "@wire",
    room_role: "member",
    status: "active",
    specialty: "filings",
    availability_status: "available",
    availability_label: "Available",
  },
  {
    principal_id: "prn_risk_bot",
    kind: "bot",
    display_name: "Risk Desk",
    handle: "@risk",
    room_role: "member",
    status: "active",
    specialty: "mandate",
    availability_status: "working",
    availability_label: "Checking concentration caps",
  },
];

const CONTRIBUTIONS_FIXTURE: readonly ThreadContribution[] = [
  {
    contribution_id: "cnt_root_1",
    room_id: "room_night_wire",
    order: 1,
    author: { principal_id: "prn_owner", kind: "human", display_name: "Demo Owner", handle: "@owner" },
    kind: "message",
    title: "Should we trim AAPL before Q4 earnings?",
    summary: "Should we trim AAPL before Q4 earnings?",
    body: "Should we trim AAPL before Q4 earnings?",
    status: "filed",
    revision: 1,
    created_at: "2026-01-15T21:30:00Z",
    evidence_ids: [],
  },
  {
    contribution_id: "cnt_dispatch_1",
    room_id: "room_night_wire",
    order: 2,
    author: { principal_id: "prn_wire_bot", kind: "bot", display_name: "Desk Wire", handle: "@wire" },
    kind: "dispatch",
    title: "Services margin strength offsets hardware cyclicality",
    summary: "Services gross margin expanded 180 bps YoY.",
    body: "Services gross margin expanded 180 bps YoY per 10-Q Note 4.",
    status: "filed",
    stance: "supports",
    revision: 1,
    created_at: "2026-01-15T21:35:00Z",
    evidence_ids: ["ev_filing_01"],
    root_contribution_id: "cnt_root_1",
    parent_contribution_id: "cnt_root_1",
  },
];

const COMPOSER_POLICY_FIXTURE: ComposerPolicy = {
  room_kind: "persistent",
  room_status: "active",
  reply_policy: {
    mode: "explicit_only",
    allow_broadcast: true,
    allow_handoffs: true,
    coordinator_principal_id: null,
  },
  execution_limits: {
    max_bot_replies_per_message: 3,
  },
  policy_revision: 4,
  roster_revision: 7,
};

function createStubComposerTransport(): ComposerPreviewTransport {
  return {
    async previewMessage(roomId, request) {
      return {
        room_id: roomId,
        roster_revision: 7,
        policy_revision: 4,
        addressing_mode: request.addressing.mode,
        audience: [
          {
            principal_id: "prn_owner",
            kind: "human",
            display_name: "Demo Owner",
            room_role: "owner",
            reason: "room_member",
            eligible_to_respond: false,
          },
        ],
        responders: [],
        ambiguous_mentions: [],
        broadcast_bound_exceeded: false,
        display_filter_ignored: true,
        estimated_bot_runs: 0,
      };
    },
    async createMessage(roomId, request) {
      return {
        contribution: {
          contribution_id: "cnt_sent_1",
          room_id: roomId,
          order: 99,
          author: { principal_id: "prn_owner", kind: "human", display_name: "Demo Owner" },
          kind: "message",
          title: request.body.slice(0, 40),
          summary: request.body,
          body: request.body,
          status: "filed",
          revision: 1,
          created_at: "2026-01-15T22:20:00Z",
          evidence_ids: [],
        },
        room_revision: 9,
        watermark: { event_seq: 99, captured_at: "2026-01-15T22:20:00Z" },
        idempotent_replay: false,
      };
    },
  };
}

describe("RoomInspector bot availability", () => {
  function inspector({ principalId = "prn_owner", paused = false, lastResponder = false } = {}) {
    const room = {
      room_id: "room_reading", title: "Reading", profile: "general" as const,
      owner_principal_id: "prn_owner", revision: 5,
    };
    const onSetBotPaused = vi.fn().mockResolvedValue(undefined);
    const members: RailRoomMember[] = [
      MEMBERS_FIXTURE[1],
      { ...MEMBERS_FIXTURE[2], availability_status: paused ? "paused" : "available",
        availability_label: paused ? "Paused" : "Available" },
      { ...MEMBERS_FIXTURE[1], principal_id: "prn_atlas", display_name: "Atlas" },
    ];
    const bots = members.map<BadgeBotSummary>(member => {
      const botId = member.principal_id.replace("prn_", "bot_");
      const createdAt = "2026-01-15T21:30:00Z";
      return {
        bot_id: botId, principal_id: member.principal_id, status: "active",
        current_version: 1, revision: 1, updated_at: createdAt,
        definition: {
          bot_id: botId, version: 1, operator_principal_id: room.owner_principal_id,
          display_name: member.display_name, role: member.specialty ?? "Desk chief",
          instructions_summary: "Review the discussion.", instructions_digest: "a".repeat(64),
          harness_id: "synthetic", model_selection: { provider_alias: "synthetic", model_id: "synthetic-v1" },
          declared_capabilities: ["read_room_context"], required_tools: [], created_at: createdAt,
          processing_policy: {
            default_destination: { kind: "local", endpoint_id: "synthetic" },
            allowed_local_endpoints: ["synthetic"], selected_external_destinations: [],
            paid_api_opt_in: false, paid_api_disabled_in_v1: true,
          },
        },
      };
    });
    const policy: ComposerPolicy = lastResponder ? COMPOSER_POLICY_FIXTURE : {
      ...COMPOSER_POLICY_FIXTURE, reply_policy: {
        ...COMPOSER_POLICY_FIXTURE.reply_policy, mode: "coordinator_opt_in", coordinator_principal_id: "prn_wire_bot",
      },
    };
    const inspectorBots = buildRoomInspectorBots({
      activeRoomDetail: { room, policy }, principalId, onSetBotPaused, bots,
      activeMembers: lastResponder ? [members[1]] : members,
    });
    render(<RoomInspector roomProfile="general" evidence={[]} activeTab="bot_spec" bots={inspectorBots} />);
    return onSetBotPaused;
  }

  function expandBot(name: string) {
    const summary = screen.getByRole("button", { name, expanded: false });
    fireEvent.click(summary);
    expect(summary.getAttribute("aria-expanded")).toBe("true");
    const details = document.getElementById(summary.getAttribute("aria-controls")!)!;
    expect(details.hidden).toBe(false);
    return { summary, details: within(details) };
  }

  it("shows availability before expansion and lets the owner pause only this room’s eligible responder", async () => {
    const onSetBotPaused = inspector();
    expect(screen.queryByRole("switch")).toBeNull();
    const { summary, details } = expandBot("Risk Desk Available");
    expect(details.getByText("mandate")).toBeTruthy();
    expect(details.getByText("Permissions and processing")).toBeTruthy();
    const toggle = details.getByRole("switch", { name: "Risk Desk active in this room", checked: true });
    fireEvent.click(toggle);
    expect(onSetBotPaused).toHaveBeenCalledExactlyOnceWith("room_reading", "prn_risk_bot", true, 7);
    await waitFor(() => expect(toggle).not.toHaveProperty("disabled", true));
    fireEvent.click(summary);
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("keeps both the desk chief and coordinator available", () => {
    inspector();
    for (const name of ["Atlas Available", "Desk Wire Available"]) {
      const { details } = expandBot(name);
      expect(details.getByText("Always available")).toBeTruthy();
      expect(details.queryByRole("switch")).toBeNull();
    }
  });

  it("protects the last available responder even with other bots in the library", () => {
    inspector({ lastResponder: true });
    const { details } = expandBot("Risk Desk Available");
    expect(details.getByText("Keep one bot available")).toBeTruthy();
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("shows paused status to other people without exposing owner controls", () => {
    inspector({ principalId: "prn_member", paused: true });
    const { details } = expandBot("Risk Desk Paused");
    expect(details.getByText("mandate")).toBeTruthy();
    expect(screen.queryByRole("switch")).toBeNull();
  });
});

describe("RoomInspector — claims, evidence, verdict/DISSENT, conflicts, book, receipts & focus (R015, R016)", () => {
  it("renders synthesis verdict fields verbatim, labelled DISSENT beside conclusion, claims-to-evidence links with focus transfer, conflict-first ledger, Night Wire book and sanitized receipts", () => {
    const onSelectEvidence = vi.fn();
    const onRebriefEvidence = vi.fn();
    render(
      <RoomInspector
        roomProfile="night_wire"
        briefing={BRIEFING_V1_FIXTURE}
        verdict={VERDICT_V1_FIXTURE}
        claims={CLAIMS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        ledger={LEDGER_FIXTURE}
        missingVoices={MISSING_VOICES_FIXTURE}
        book={BOOK_FIXTURE}
        toolReceipts={RECEIPTS_FIXTURE}
        rebriefProps={{
          mandateVersions: MANDATE_VERSIONS_FIXTURE,
          syntheses: SYNTHESES_FIXTURE,
          onSelectEvidence: onRebriefEvidence,
        }}
        onSelectEvidence={onSelectEvidence}
      />,
    );

    // Every tab's aria-controls resolves to a mounted panel element even while inactive (F26)
    for (const tab of screen.getAllByRole("tab")) {
      const panelId = tab.getAttribute("aria-controls");
      expect(panelId).toBeTruthy();
      expect(document.getElementById(panelId!)).toBeTruthy();
    }

    // Optional server-authored verdict fields verbatim inside visible Overview panel
    const overviewPanel = screen.getByRole("tabpanel", { name: "Overview" });
    expect(within(overviewPanel).getByText("HOLD & TRIM")).toBeTruthy();
    expect(within(overviewPanel).getByText("HOLD_AND_TRIM")).toBeTruthy();
    expect(within(overviewPanel).getByText("High confidence")).toBeTruthy();
    expect(within(overviewPanel).getByText(/−7\.1 pts to 15% · ≈ \$8,650/)).toBeTruthy();
    expect(within(overviewPanel).getByText(/into strength, before 06 Jan/)).toBeTruthy();
    expect(
      within(overviewPanel).getByText(
        "3 sources · quotes 21:59 UTC · filings FY2025 · high confidence",
      ),
    ).toBeTruthy();

    // Labelled DISSENT beside conclusion
    const dissentSection = within(overviewPanel).getByRole("list", {
      name: "Dissent beside conclusion",
    });
    expect(within(dissentSection).getByText("Dissent")).toBeTruthy();
    expect(within(dissentSection).getByText("objection")).toBeTruthy();
    expect(within(dissentSection).getByText("Risk Desk")).toBeTruthy();

    // Conflict-first ledger ordering with explicit word badge
    const ledgerSection = screen.getByTestId("inspector-ledger");
    const ledgerItems = ledgerSection.querySelectorAll<HTMLLIElement>("li[data-ledger-status]");
    expect(ledgerItems[0]?.getAttribute("data-ledger-status")).toBe("flag");
    expect(ledgerItems[0]?.textContent).toContain("Conflict");
    expect(ledgerItems[0]?.textContent).toContain("EPS differs $0.04");

    // Authorized Night Wire book snapshot rendered verbatim
    const bookSection = screen.getByTestId("inspector-book-panel");
    expect(bookSection.textContent).toContain("AAPL");
    expect(bookSection.textContent).toContain("22.1%");
    expect(bookSection.textContent).toContain("$26,920");
    expect(bookSection.textContent).toContain("$121,820");

    // Clicking a dissent evidence button switches to Evidence tab AND moves focus to highlighted card (F05)
    fireEvent.click(within(dissentSection).getByRole("button", { name: "Source ev_book_03" }));
    expect(onSelectEvidence).toHaveBeenCalledWith("ev_book_03");
    const highlightedCard = document.querySelector<HTMLElement>('li[data-evidence-id="ev_book_03"]');
    expect(highlightedCard?.getAttribute("data-highlighted")).toBe("true");
    expect(document.activeElement).toBe(highlightedCard);
    expect(highlightedCard?.textContent).toContain("book:snap_20260115");

    // Claims link to timestamped evidence on Evidence tab
    const claimCard = document.querySelector('li[data-claim-id="clm_cap"]') as HTMLElement;
    fireEvent.click(within(claimCard).getByRole("button", { name: /Finnhub Consensus/ }));
    const quoteCard = document.querySelector<HTMLElement>('li[data-evidence-id="ev_quote_02"]');
    expect(quoteCard?.getAttribute("data-highlighted")).toBe("true");
    expect(document.activeElement).toBe(quoteCard);
    expect(quoteCard?.textContent).toContain("Cross-provider conflict group: cg_eps_q4");

    // Keyboard tab navigation to Receipts tab & verbatim sanitized receipts
    const evidenceTab = screen.getByRole("tab", { name: /Evidence/ });
    evidenceTab.focus();
    fireEvent.keyDown(evidenceTab, { key: "ArrowRight" });
    const receiptsTab = screen.getByRole("tab", { name: /Receipts/ });
    expect(document.activeElement).toBe(receiptsTab);
    expect(receiptsTab.getAttribute("aria-selected")).toBe("true");

    const receiptsPanel = screen.getByTestId("inspector-receipts-panel");
    expect(receiptsPanel.textContent).toContain("edgar.fetch_filing@1.2.0");
    expect(receiptsPanel.textContent).toContain("Details redacted after evidence revocation");
    const secondReceipt = receiptsPanel.querySelector('li[data-receipt-id="tc_book_02"]') as HTMLElement;
    fireEvent.click(within(secondReceipt).getByRole("button", { name: "Receipt metadata" }));
    expect(secondReceipt.textContent).toContain("docker · egress: brokered_allowlist · read-only rootfs");

    // Nested rebriefProps.onSelectEvidence is preserved & composed with inspector navigation (F24)
    fireEvent.click(screen.getByRole("tab", { name: "Re-briefs" }));
    const originalCol = screen.getByRole("article", { name: "Original synthesis v1" });
    fireEvent.click(within(originalCol).getByRole("button", { name: "Evidence ev_filing_01" }));
    expect(onRebriefEvidence).toHaveBeenCalledWith("ev_filing_01");
    expect(onSelectEvidence).toHaveBeenCalledWith("ev_filing_01");
  });

  it("clears controlled highlight on explicit null, never invents claim attribution, aligns banner/ledger conflict counts, and omits finance book in general rooms (F07, F20, F21)", () => {
    const ledgerWithServerCount: InspectorLedgerData = {
      artifact_id: "art_ledger_mismatch",
      source_count: 3,
      conflict_count: 1,
      entries: [
        { entry_id: "e1", tag: "FEED A", text: "EPS diff A", status: "flag" },
        { entry_id: "e2", tag: "FEED B", text: "EPS diff B", status: "flag" },
      ],
    };

    const { rerender } = render(
      <>
        <InspectorAlertsBanner ledger={ledgerWithServerCount} />
        <RoomInspector
          roomProfile="general"
          briefing={BRIEFING_V1_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          ledger={ledgerWithServerCount}
          book={BOOK_FIXTURE}
          highlightedEvidenceId="ev_filing_01"
          activeTab="evidence"
        />
      </>,
    );

    // Server conflict_count=1 is used consistently in banner (F20)
    expect(screen.getByTestId("inspector-alerts-banner").textContent).toContain("1 source conflict");

    // Empty claims never invents claim_art_briefing_v1 (F21)
    expect(document.querySelector('li[data-claim-id]')).toBeNull();
    expect(
      screen.getByText("No sources are linked to individual claims in this selection."),
    ).toBeTruthy();

    // Controlled highlight active initially, then cleared when parent passes explicit null (F07)
    expect(
      document.querySelector('li[data-evidence-id="ev_filing_01"]')?.getAttribute("data-highlighted"),
    ).toBe("true");

    rerender(
      <>
        <InspectorAlertsBanner ledger={ledgerWithServerCount} />
        <RoomInspector
          roomProfile="general"
          briefing={BRIEFING_V1_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          ledger={ledgerWithServerCount}
          book={BOOK_FIXTURE}
          highlightedEvidenceId={null}
          activeTab="overview"
        />
      </>,
    );
    expect(screen.queryByTestId("inspector-book-panel")).toBeNull();
    expect(screen.getByTestId("inspector-ledger").textContent).toContain("1 conflict");

    rerender(
      <RoomInspector
        roomProfile="general"
        briefing={BRIEFING_V1_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        ledger={ledgerWithServerCount}
        book={BOOK_FIXTURE}
        highlightedEvidenceId={null}
        activeTab="evidence"
      />,
    );
    expect(
      document.querySelector('li[data-evidence-id="ev_filing_01"]')?.getAttribute("data-highlighted"),
    ).toBe("false");
  });
});

describe("RebriefComparison — non-destructive mandate versions, verified lineage & idempotent retries (R017)", () => {
  it("shows all server-reported changed inputs, preserves original records untouched, and reuses bounded idempotency keys across failed retries (F15-F19)", async () => {
    const longSourceId = `art_briefing_${"a".repeat(60)}`;
    const longMandateId = `art_mandate_${"b".repeat(60)}`;
    const longMandates: readonly RebriefMandateVersion[] = [
      Object.freeze({
        ...MANDATE_VERSIONS_FIXTURE[0]!,
        artifact_id: longMandateId,
        linked_briefing_artifact_id: "art_briefing_v2",
      }),
      MANDATE_VERSIONS_FIXTURE[1]!,
    ];
    const longSyntheses: readonly RebriefSynthesisSnapshot[] = [
      Object.freeze({
        ...SYNTHESES_FIXTURE[0]!,
        mandate_artifact_id: longMandateId,
      }),
      Object.freeze({
        ...SYNTHESES_FIXTURE[1]!,
        artifact_id: longSourceId,
      }),
    ];

    const originalMandateBefore = JSON.stringify(longMandates[1]);
    const originalSynthesisBefore = JSON.stringify(longSyntheses[1]);

    const onTriggerRebrief = vi
      .fn()
      .mockRejectedValueOnce(new Error("Temporary server error"))
      .mockResolvedValueOnce(undefined);

    render(
      <RebriefComparison
        mandateVersions={longMandates}
        syntheses={longSyntheses}
        roomRevision={8}
        comparisonSummary={{
          originalArtifactId: longSourceId,
          revisedArtifactId: "art_briefing_v2",
          changedInputs: ["risk_band", "max_single_name_cap_pct"],
          conclusionStatus: "changed",
        }}
        onTriggerRebrief={onTriggerRebrief}
      />,
    );

    // Both field diffs AND extra server-reported changed inputs are rendered (F17)
    const diffList = screen.getByLabelText("Changed mandate inputs");
    expect(diffList.textContent).toContain("balanced → growth");
    expect(diffList.textContent).toContain("max_single_name_cap_pct");
    expect(screen.getByText("Conclusion updated")).toBeTruthy();

    // Retry after rejected Promise reuses IDENTICAL bounded <= 128-char idempotency key (F19)
    const triggerBtn = screen.getByRole("button", {
      name: /Re-brief v1 under current mandate \(v2\)/,
    });
    fireEvent.click(triggerBtn);
    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toContain("Temporary server error");
    });

    fireEvent.click(triggerBtn);
    await waitFor(() => {
      expect(onTriggerRebrief).toHaveBeenCalledTimes(2);
    });

    const firstKey = onTriggerRebrief.mock.calls[0]?.[0]?.idempotencyKey as string;
    const secondKey = onTriggerRebrief.mock.calls[1]?.[0]?.idempotencyKey as string;
    expect(firstKey).toBe(secondKey);
    expect(firstKey.length).toBeLessThanOrEqual(128);

    // Zero mutation of prior records
    expect(JSON.stringify(longMandates[1])).toBe(originalMandateBefore);
    expect(JSON.stringify(longSyntheses[1])).toBe(originalSynthesisBefore);
  });

  it("generates distinct bounded keys across remounts and preserves retry identity across inspector tab switches (F19)", async () => {
    const onTriggerRebrief = vi
      .fn()
      .mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce(new Error("Transient timeout"))
      .mockResolvedValueOnce(undefined);

    const { unmount } = render(
      <RebriefComparison
        mandateVersions={MANDATE_VERSIONS_FIXTURE}
        syntheses={SYNTHESES_FIXTURE}
        onTriggerRebrief={onTriggerRebrief}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: /Re-brief v1/ }));
    await waitFor(() => expect(onTriggerRebrief).toHaveBeenCalledTimes(1));
    const keyBeforeRemount = onTriggerRebrief.mock.calls[0]?.[0]?.idempotencyKey as string;
    unmount();

    // Fresh mount inside RoomInspector must NOT collide with earlier completed key
    render(
      <RoomInspector
        roomProfile="night_wire"
        evidence={EVIDENCE_FIXTURE}
        activeTab="rebrief"
        rebriefProps={{
          mandateVersions: MANDATE_VERSIONS_FIXTURE,
          syntheses: SYNTHESES_FIXTURE,
          onTriggerRebrief,
        }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: /Re-brief v1/ }));
    await waitFor(() => expect(onTriggerRebrief).toHaveBeenCalledTimes(2));
    const failedKey = onTriggerRebrief.mock.calls[1]?.[0]?.idempotencyKey as string;
    expect(failedKey).not.toBe(keyBeforeRemount);

    // Switch to Overview and back to Re-briefs -> pending retry key survives!
    fireEvent.click(screen.getByRole("tab", { name: "Overview" }));
    fireEvent.click(screen.getByRole("tab", { name: "Re-briefs" }));
    fireEvent.click(screen.getByRole("button", { name: /Re-brief v1/ }));
    await waitFor(() => expect(onTriggerRebrief).toHaveBeenCalledTimes(3));
    expect(onTriggerRebrief.mock.calls[2]?.[0]?.idempotencyKey).toBe(failedKey);
  });

  it("refuses to treat superseded mandates as current and marks missing mandate lineage unavailable (F15, F16)", () => {
    const onTriggerRebrief = vi.fn();
    render(
      <RebriefComparison
        mandateVersions={[MANDATE_VERSIONS_FIXTURE[1]!]}
        syntheses={[
          {
            ...SYNTHESES_FIXTURE[0]!,
            mandate_artifact_id: "art_mandate_missing",
          },
        ]}
        onTriggerRebrief={onTriggerRebrief}
      />,
    );

    expect(screen.getByTestId("no-current-mandate-notice")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Re-brief/ })).toBeNull();
    expect(
      screen.getByText("Mandate lineage unavailable for this synthesis version."),
    ).toBeTruthy();
  });
});

describe("RoomSearchPinsPanel — server-authorized search, strict validation, room/principal isolation & pins (R022, R023)", () => {
  const roomPins: readonly PinPanelItem[] = [
    {
      pin_id: "pin_room_hidden",
      room_id: "room_night_wire",
      scope: "room",
      target_kind: "contribution",
      target_id: "cnt_early_hidden",
      target_seq: 3,
      revision: 1,
      label: "Hidden pre-boundary room pin",
      created_by_principal_id: "prn_owner",
      created_at: "2026-01-12T10:05:00Z",
    },
    {
      pin_id: "pin_room_visible",
      room_id: "room_night_wire",
      scope: "room",
      target_kind: "artifact",
      target_id: "art_visible_brief",
      target_seq: 15,
      revision: 2,
      label: "Owner-curated mandate brief",
      created_by_principal_id: "prn_owner",
      created_at: "2026-01-16T11:05:00Z",
    },
  ];

  const personalPins: readonly PinPanelItem[] = [
    {
      pin_id: "pin_personal_mine",
      room_id: "room_night_wire",
      scope: "personal",
      target_kind: "contribution",
      target_id: "cnt_visible_msg",
      target_seq: 12,
      revision: 1,
      label: "My Q4 margin bookmark",
      created_by_principal_id: "prn_reviewer",
      created_at: "2026-01-15T14:10:00Z",
    },
    {
      pin_id: "pin_personal_other_user",
      room_id: "room_night_wire",
      scope: "personal",
      target_kind: "contribution",
      target_id: "cnt_visible_msg",
      target_seq: 12,
      revision: 1,
      label: "Someone else private pin",
      created_by_principal_id: "prn_owner",
      created_at: "2026-01-15T14:15:00Z",
    },
  ];

  it("hides ALL personal pins and controls when currentPrincipalId is null (F01) and discards cross-room search results (F02)", () => {
    const staleOtherRoomResult: SearchPanelResult = {
      room_id: "room_other",
      query: "margin",
      history_visible_from_seq: 0,
      total_hits: 1,
      hits: [
        {
          hit_id: "hit_other_1",
          kind: "message",
          entity_id: "cnt_other_1",
          room_seq: 50,
          title: "Other room leak",
          snippet: "Should never appear in room_night_wire",
          created_at: "2026-01-15T14:00:00Z",
        },
      ],
    };

    render(
      <RoomSearchPinsPanel
        roomId="room_night_wire"
        currentPrincipalId={null}
        currentUserRole="viewer"
        historyVisibleFromSeq={12}
        searchResult={staleOtherRoomResult}
        personalPins={personalPins}
        roomPins={roomPins}
        onCreatePin={vi.fn()}
        onRemovePin={vi.fn()}
        activePinTarget={{
          target_kind: "contribution",
          target_id: "cnt_visible_msg",
          label: "Services margin breakdown",
        }}
      />,
    );

    // Zero personal pins or removal buttons rendered when principal is null (F01)
    const personalSection = document.querySelector(
      'section[data-pin-scope="personal"]',
    ) as HTMLElement;
    expect(personalSection.textContent).not.toContain("My Q4 margin bookmark");
    expect(personalSection.textContent).not.toContain("Someone else private pin");
    expect(within(personalSection).queryByRole("button", { name: "Remove personal pin" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add personal pin" })).toBeNull();

    // Stale search result from room_other is discarded (F02)
    expect(screen.queryByTestId("search-results-region")).toBeNull();
    expect(document.body.textContent).not.toContain("Other room leak");
  });

  it("validates query/UTC bounds, preserves .999Z end-of-day, keeps pagination bound to submitted query, isolates search-hit pin labels, and retains custom label on rejected pin creation (F09-F14)", async () => {
    const queriesReceived: SearchPanelQuery[] = [];

    function ServerSearchHarness() {
      const [result, setResult] = useState<SearchPanelResult | null>(null);
      const onSearch = async (query: SearchPanelQuery) => {
        queriesReceived.push(query);
        setResult({
          room_id: "room_night_wire",
          query: query.q,
          history_visible_from_seq: 10,
          total_hits: 2,
          next_cursor: query.cursor ? null : "cur_page_2",
          hits: [
            {
              hit_id: "hit_pre_boundary",
              kind: "message",
              entity_id: "cnt_early_hidden",
              room_seq: 3,
              title: "Secret pre-join discussion",
              snippet: "Should be filtered by history boundary",
              author_display_name: "Desk Wire",
              created_at: "2026-01-12T10:00:00Z",
            },
            {
              hit_id: "hit_visible_1",
              kind: "artifact",
              entity_id: "art_visible_brief",
              room_seq: 15,
              title: "Mandate cap artifact",
              snippet: "Balanced single-name cap set to 15%.",
              author_display_name: "Risk Desk",
              created_at: "2026-01-16T23:59:59.500Z",
            },
          ],
        });
      };

      const onCreatePin = vi.fn().mockRejectedValueOnce(new Error("Pin service unavailable"));

      return (
        <RoomSearchPinsPanel
          roomId="room_night_wire"
          currentPrincipalId="prn_owner"
          currentUserRole="owner"
          historyVisibleFromSeq={10}
          availableBots={[
            { principal_id: "prn_risk_bot", display_name: "Risk Desk", handle: "@risk" },
          ]}
          searchResult={result}
          onSearch={onSearch}
          personalPins={personalPins}
          roomPins={roomPins}
          onCreatePin={onCreatePin}
          activePinTarget={{
            target_kind: "contribution",
            target_id: "cnt_visible_msg",
            label: "Active message",
          }}
        />
      );
    }

    render(<ServerSearchHarness />);

    // Empty query rejected before calling onSearch (F11)
    fireEvent.click(screen.getByRole("button", { name: "Search room" }));
    expect(screen.getByRole("alert").textContent).toContain("between 1 and 200 characters");
    expect(queriesReceived).toHaveLength(0);

    // Timezone-less datetime rejected (F10)
    fireEvent.change(screen.getByLabelText("Search messages and artifacts"), {
      target: { value: "margin" },
    });
    fireEvent.change(screen.getByLabelText("From (UTC)"), {
      target: { value: "2026-01-16T12:00:00" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Search room" }));
    expect(screen.getByRole("alert").textContent).toContain("ending in Z");
    expect(queriesReceived).toHaveLength(0);

    // Valid date range preserves inclusive .999Z end of day (F10)
    fireEvent.change(screen.getByLabelText("Bot filter"), { target: { value: "Risk Desk" } });
    fireEvent.change(screen.getByLabelText("From (UTC)"), { target: { value: "2026-01-16" } });
    fireEvent.change(screen.getByLabelText("To (UTC)"), { target: { value: "2026-01-16" } });
    fireEvent.click(screen.getByRole("button", { name: "Search room" }));

    await waitFor(() => {
      expect(screen.getByTestId("search-results-region")).toBeTruthy();
    });
    expect(queriesReceived[0]).toEqual({
      q: "margin",
      bot_name: "Risk Desk",
      from_utc: "2026-01-16T00:00:00.000Z",
      to_utc: "2026-01-16T23:59:59.999Z",
    });

    // History boundary defense-in-depth drops seq #3 hit
    const results = screen.getByTestId("search-results-region");
    expect(results.textContent).toContain("Mandate cap artifact");
    expect(results.textContent).not.toContain("Secret pre-join discussion");

    // Editing form without submitting does NOT pollute pagination cursor query (F09)
    fireEvent.change(screen.getByLabelText("Search messages and artifacts"), {
      target: { value: "unsubmitted_edit" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Load more results" }));
    await waitFor(() => {
      expect(queriesReceived).toHaveLength(2);
    });
    expect(queriesReceived[1]).toEqual({
      q: "margin",
      bot_name: "Risk Desk",
      from_utc: "2026-01-16T00:00:00.000Z",
      to_utc: "2026-01-16T23:59:59.999Z",
      cursor: "cur_page_2",
    });

    // Drafting a label for activePinTarget is NOT consumed by pinning a search hit AND survives rejected create (F12, F13)
    const labelInput = screen.getByLabelText("Optional pin label") as HTMLInputElement;
    fireEvent.change(labelInput, { target: { value: "Draft for active item" } });
    fireEvent.click(within(results).getByRole("button", { name: "Pin for room" }));

    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toContain("Pin service unavailable");
    });
    expect(labelInput.value).toBe("Draft for active item");
  });

  it("keeps personal pins distinct from owner-curated shared room pins and enforces owner permissions", async () => {
    const onCreatePin = vi.fn().mockResolvedValue(undefined);
    const onRemovePin = vi.fn().mockResolvedValue(undefined);

    const { rerender } = render(
      <RoomSearchPinsPanel
        roomId="room_night_wire"
        currentPrincipalId="prn_reviewer"
        currentUserRole="viewer"
        historyVisibleFromSeq={10}
        personalPins={personalPins}
        roomPins={roomPins}
        onCreatePin={onCreatePin}
        onRemovePin={onRemovePin}
        activePinTarget={{
          target_kind: "contribution",
          target_id: "cnt_visible_msg",
          label: "Services margin breakdown",
        }}
      />,
    );

    const sharedSection = document.querySelector('section[data-pin-scope="room"]') as HTMLElement;
    expect(sharedSection.textContent).toContain("Owner-curated mandate brief");
    expect(sharedSection.textContent).not.toContain("Hidden pre-boundary room pin");
    expect(within(sharedSection).queryByRole("button", { name: "Unpin from room" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add shared room pin" })).toBeNull();

    const personalSection = document.querySelector(
      'section[data-pin-scope="personal"]',
    ) as HTMLElement;
    expect(personalSection.textContent).toContain("My Q4 margin bookmark");
    expect(personalSection.textContent).not.toContain("Someone else private pin");

    fireEvent.click(screen.getByRole("button", { name: "Add personal pin" }));
    await waitFor(() => {
      expect(onCreatePin).toHaveBeenCalledWith({
        scope: "personal",
        target_kind: "contribution",
        target_id: "cnt_visible_msg",
        label: "Services margin breakdown",
      });
    });

    fireEvent.click(within(personalSection).getByRole("button", { name: "Remove personal pin" }));
    await waitFor(() => {
      expect(onRemovePin).toHaveBeenCalledWith("pin_personal_mine", "personal");
    });

    rerender(
      <RoomSearchPinsPanel
        roomId="room_night_wire"
        currentPrincipalId="prn_owner"
        currentUserRole="owner"
        historyVisibleFromSeq={0}
        personalPins={personalPins}
        roomPins={roomPins}
        onCreatePin={onCreatePin}
        onRemovePin={onRemovePin}
        activePinTarget={{
          target_kind: "artifact",
          target_id: "art_visible_brief",
          label: "Mandate cap artifact",
        }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Add shared room pin" }));
    await waitFor(() => {
      expect(onCreatePin).toHaveBeenLastCalledWith({
        scope: "room",
        target_kind: "artifact",
        target_id: "art_visible_brief",
        label: "Mandate cap artifact",
      });
    });
  });

  it("keeps search/pin epochs independent (F30), preserves pagination across tab switches (F31), rejects failed-query cursor mixing (F09), and resets drafts on principal change (F32)", async () => {
    let resolvePin!: () => void;
    const onCreatePin = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolvePin = resolve;
        }),
    );
    const searchCalls: SearchPanelQuery[] = [];
    let failNextSearch = false;

    function SearchLifecycleHarness({ principalId }: { readonly principalId: string }) {
      const [result, setResult] = useState<SearchPanelResult | null>(null);
      const onSearch = async (query: SearchPanelQuery) => {
        searchCalls.push(query);
        if (failNextSearch) {
          throw new Error("Search backend busy");
        }
        setResult({
          room_id: "room_night_wire",
          query: query.q,
          history_visible_from_seq: 0,
          total_hits: 1,
          next_cursor: "cur_from_bot_a",
          hits: [
            {
              hit_id: "hit_a",
              kind: "message",
              entity_id: "cnt_visible_msg",
              room_seq: 12,
              title: "Margin report",
              snippet: "Services margin 74.1%",
              created_at: "2026-01-15T14:00:00Z",
            },
          ],
        });
      };

      return (
        <RoomInspector
          roomProfile="night_wire"
          evidence={EVIDENCE_FIXTURE}
          searchPinsProps={{
            roomId: "room_night_wire",
            currentPrincipalId: principalId,
            currentUserRole: "owner",
            availableBots: [
              { principal_id: "prn_wire_bot", display_name: "Desk Wire", handle: "@wire" },
              { principal_id: "prn_risk_bot", display_name: "Risk Desk", handle: "@risk" },
            ],
            searchResult: result,
            onSearch,
            personalPins: [],
            roomPins: [],
            onCreatePin,
            activePinTarget: {
              target_kind: "contribution",
              target_id: "cnt_visible_msg",
              label: "Margin report",
            },
          }}
        />
      );
    }

    const { rerender } = render(<SearchLifecycleHarness principalId="prn_owner" />);
    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));

    // Start deferred pin mutation AND click Clear filters concurrently -> pin controls must re-enable after settlement (F30)
    fireEvent.click(screen.getByRole("button", { name: "Add personal pin" }));
    expect(
      (screen.getByRole("button", { name: "Add personal pin" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    await act(async () => {
      resolvePin();
    });
    expect(
      (screen.getByRole("button", { name: "Add personal pin" }) as HTMLButtonElement).disabled,
    ).toBe(false);

    // Run successful search with Desk Wire -> switch tabs and return -> Load more results stays enabled (F31)
    fireEvent.change(screen.getByLabelText("Search messages and artifacts"), {
      target: { value: "margin" },
    });
    fireEvent.change(screen.getByLabelText("Bot filter"), { target: { value: "Desk Wire" } });
    fireEvent.click(screen.getByRole("button", { name: "Search room" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Load more results" })).toBeTruthy());

    fireEvent.click(screen.getByRole("tab", { name: "Overview" }));
    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));
    expect(
      (screen.getByRole("button", { name: "Load more results" }) as HTMLButtonElement).disabled,
    ).toBe(false);

    // Submit same query with Risk Desk and reject -> Load more results must still use Desk Wire, NOT Risk Desk (F09)
    failNextSearch = true;
    fireEvent.change(screen.getByLabelText("Bot filter"), { target: { value: "Risk Desk" } });
    fireEvent.click(screen.getByRole("button", { name: "Search room" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("Search backend busy"));

    failNextSearch = false;
    fireEvent.click(screen.getByRole("button", { name: "Load more results" }));
    await waitFor(() => expect(searchCalls).toHaveLength(3));
    expect(searchCalls[2]).toEqual({
      q: "margin",
      bot_name: "Desk Wire",
      cursor: "cur_from_bot_a",
    });

    // Draft custom pin label, then switch principal -> drafts & search inputs reset cleanly (F32)
    fireEvent.change(screen.getByLabelText("Optional pin label"), {
      target: { value: "Owner secret note" },
    });
    rerender(<SearchLifecycleHarness principalId="prn_reviewer" />);
    expect((screen.getByLabelText("Optional pin label") as HTMLInputElement).value).toBe("");
    expect((screen.getByLabelText("Search messages and artifacts") as HTMLInputElement).value).toBe("");
  });
});

describe("RoomsWorkspaceLayout — shared shell, collapsible inspector, mobile modal drawers, focus & SSE stability (R018, R020, R021)", () => {
  it("keeps ledger conflicts and missing voices visible when inspector is collapsed, scopes finance panels to Night Wire, does not sum unread categories, and surfaces read-state errors (F22, F23)", async () => {
    const onAdvanceReadState = vi.fn().mockRejectedValueOnce(new Error("Read state conflict"));

    const { rerender } = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        unreadByRoomId={{
          room_night_wire: { unread_replies: 1, unread_mentions: 1, unread_approvals: 0 },
        }}
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        briefing={BRIEFING_V1_FIXTURE}
        verdict={VERDICT_V1_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        ledger={LEDGER_FIXTURE}
        missingVoices={MISSING_VOICES_FIXTURE}
        book={BOOK_FIXTURE}
        toolReceipts={RECEIPTS_FIXTURE}
        viewportMode="intermediate"
        onAdvanceReadState={onAdvanceReadState}
        onSelectRoom={vi.fn()}
      />,
    );

    // Mark all read button must NOT fabricate summed "(2)" count (F22)
    const markReadBtn = screen.getByRole("button", { name: "Mark all read" });
    expect(markReadBtn.textContent).toBe("Mark all read");
    fireEvent.click(markReadBtn);
    await waitFor(() => {
      expect(screen.getByTestId("read-state-error").textContent).toContain("Read state conflict");
    });

    // Inspector starts collapsed at intermediate width, yet banner shows conflicts & missing voices
    const toggleBtn = screen.getByRole("button", { name: "Show inspector" });
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("room-inspector")).toBeNull();

    const banner = screen.getByTestId("inspector-alerts-banner");
    expect(banner.getAttribute("data-inspector-collapsed")).toBe("true");
    expect(banner.textContent).toContain("Conflict");
    expect(banner.textContent).toContain("1 missing reply");

    fireEvent.click(within(banner).getByRole("button", { name: "Inspect conflicts" }));
    expect(screen.getByTestId("room-inspector")).toBeTruthy();
    expect(screen.getByTestId("inspector-book-panel")).toBeTruthy();

    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_general_ops"
        activeRoomTitle="Architecture Desk"
        activeRoomProfile="general"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        ledger={LEDGER_FIXTURE}
        book={BOOK_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    expect(screen.getByTestId("room-profile-badge").textContent).toBe("Private room");
    expect(screen.queryByTestId("inspector-book-panel")).toBeNull();
  });

  it("contains Tab/Shift+Tab focus inside mobile modal drawers, does NOT steal focus back to Close during tab switches/live updates, and returns focus to triggers on Escape (F03, F04)", () => {
    vi.useFakeTimers();
    let pushAnnouncement!: (item: WorkspaceLiveAnnouncement) => void;

    function MobileDrawerHarness() {
      const [announcements, setAnnouncements] = useState<readonly WorkspaceLiveAnnouncement[]>([]);
      pushAnnouncement = (item) => setAnnouncements((prev) => [...prev, item]);
      return (
        <RoomsWorkspaceLayout
          rooms={ROOMS_FIXTURE}
          activeRoomId="room_night_wire"
          activeRoomTitle="Night Wire"
          activeRoomProfile="night_wire"
          members={MEMBERS_FIXTURE}
          contributions={CONTRIBUTIONS_FIXTURE}
          briefing={BRIEFING_V1_FIXTURE}
          verdict={VERDICT_V1_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          ledger={LEDGER_FIXTURE}
          missingVoices={MISSING_VOICES_FIXTURE}
          liveAnnouncements={announcements}
          announcementBatchMs={100}
          viewportMode="mobile"
          onSelectRoom={vi.fn()}
        />
      );
    }

    render(<MobileDrawerHarness />);

    const menuTrigger = screen.getByTestId("mobile-menu-button");
    menuTrigger.focus();
    fireEvent.click(menuTrigger);
    const mobileMenu = screen.getByTestId("mobile-nav-menu");
    fireEvent.click(within(mobileMenu).getByRole("button", { name: /Inspector/i }));

    const inspectorDrawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    const closeDrawerBtn = within(inspectorDrawer).getByRole("button", { name: "Close drawer" });
    expect(document.activeElement).toBe(closeDrawerBtn);

    // Shift+Tab from first control wraps inside drawer instead of escaping to background (F04)
    fireEvent.keyDown(inspectorDrawer, { key: "Tab", shiftKey: true });
    expect(inspectorDrawer.contains(document.activeElement)).toBe(true);
    expect(document.activeElement).not.toBe(closeDrawerBtn);

    // Clicking Evidence tab keeps focus on Evidence tab across re-render & live announcement (F03)
    const evidenceTab = within(inspectorDrawer).getByRole("tab", { name: /Evidence/ });
    evidenceTab.focus();
    fireEvent.click(evidenceTab);
    expect(document.activeElement).toBe(evidenceTab);

    act(() => {
      pushAnnouncement({ id: "mob_evt_1", text: "New message in Architecture Desk" });
      vi.advanceTimersByTime(100);
    });
    expect(document.activeElement).toBe(evidenceTab);

    // Escape closes drawer and returns focus strictly to mobile navigation menu trigger
    fireEvent.keyDown(inspectorDrawer, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Contextual inspector" })).toBeNull();
    expect(document.activeElement).toBe(menuTrigger);

    // iOS Safari regression: tapping a menu item fires blur(relatedTarget: null) before click.
    // The mobile nav menu must remain mounted so Rooms opens cleanly.
    fireEvent.click(menuTrigger);
    const roomsNavBtn = within(screen.getByTestId("mobile-nav-menu")).getByRole("button", {
      name: /Rooms/i,
    });
    fireEvent.blur(roomsNavBtn, { relatedTarget: null });
    expect(screen.getByTestId("mobile-nav-menu")).toBeTruthy();
    fireEvent.click(roomsNavBtn);
    const roomsDrawer = screen.getByRole("dialog", { name: "Rooms and roster" });
    expect(roomsDrawer).toBeTruthy();
    fireEvent.keyDown(roomsDrawer, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Rooms and roster" })).toBeNull();

    // Direct 1-tap mobile room title & participant count buttons open Rooms and roster
    fireEvent.click(screen.getByTestId("mobile-room-switcher"));
    expect(screen.getByRole("dialog", { name: "Rooms and roster" })).toBeTruthy();
    fireEvent.keyDown(screen.getByRole("dialog", { name: "Rooms and roster" }), { key: "Escape" });

    fireEvent.click(screen.getByTestId("mobile-participants-button"));
    expect(screen.getByRole("dialog", { name: "Rooms and roster" })).toBeTruthy();
    fireEvent.keyDown(screen.getByRole("dialog", { name: "Rooms and roster" }), { key: "Escape" });
  });

  it("excludes inactive tabIndex=-1 tabs from mobile drawer Tab/Shift+Tab focus cycle even when active tabpanel has no focusable children (F04)", () => {
    render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="general"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={[]}
        viewportMode="mobile"
        onSelectRoom={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByTestId("mobile-menu-button"));
    fireEvent.click(within(screen.getByTestId("mobile-nav-menu")).getByRole("button", { name: /Inspector/i }));
    const drawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    const closeDrawerBtn = within(drawer).getByRole("button", { name: "Close drawer" });
    const overviewTab = within(drawer).getByRole("tab", { name: "Overview" });

    // Shift+Tab from Close drawer must land on active Overview tab, NEVER an inactive tabIndex=-1 tab
    fireEvent.keyDown(drawer, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(overviewTab);

    // Forward Tab from active Overview tab must wrap back to Close drawer
    fireEvent.keyDown(drawer, { key: "Tab" });
    expect(document.activeElement).toBe(closeDrawerBtn);
  });

  it("opens pinned historical synthesis v1 in RebriefComparison, omits dead jump buttons for unresolvable targets (F08), reconciles delay-only changes (F25), and never replays history past 500 announcements (F33)", () => {
    vi.useFakeTimers();

    const threeSyntheses: readonly RebriefSynthesisSnapshot[] = [
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v3",
        version: 3,
        status: "current",
        title: "Synthesis v3 (Current)",
      },
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v2",
        version: 2,
        status: "superseded",
        title: "Synthesis v2",
      },
      {
        ...SYNTHESES_FIXTURE[1]!,
        artifact_id: "art_briefing_v1",
        version: 1,
        status: "superseded",
        title: "Synthesis v1 (Historical target)",
      },
    ];

    let setDelayOnly!: (ms: number) => void;
    let appendAnnouncements!: (items: readonly WorkspaceLiveAnnouncement[]) => void;

    function EdgeCasesHarness() {
      const [delayMs, setDelayMs] = useState(1000);
      const [announcements, setAnnouncements] = useState<readonly WorkspaceLiveAnnouncement[]>([
        { id: "ann_0", text: "Initial delayed announcement" },
      ]);
      setDelayOnly = setDelayMs;
      appendAnnouncements = (next) => setAnnouncements((prev) => [...prev, ...next]);

      return (
        <RoomsWorkspaceLayout
          rooms={ROOMS_FIXTURE}
          activeRoomId="room_night_wire"
          activeRoomTitle="Night Wire"
          activeRoomProfile="night_wire"
          members={MEMBERS_FIXTURE}
          contributions={CONTRIBUTIONS_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          rebriefProps={{
            mandateVersions: MANDATE_VERSIONS_FIXTURE,
            syntheses: threeSyntheses,
          }}
          searchPinsProps={{
            roomId: "room_night_wire",
            currentPrincipalId: "prn_owner",
            currentUserRole: "owner",
            personalPins: [],
            roomPins: [
              {
                pin_id: "pin_hist_v1",
                room_id: "room_night_wire",
                scope: "room",
                target_kind: "artifact",
                target_id: "art_briefing_v1",
                target_seq: 1,
                revision: 1,
                label: "Historical v1 brief",
                created_by_principal_id: "prn_owner",
                created_at: "2026-01-15T22:00:00Z",
              },
              {
                pin_id: "pin_unknown_art",
                room_id: "room_night_wire",
                scope: "room",
                target_kind: "artifact",
                target_id: "art_unresolvable_999",
                target_seq: 2,
                revision: 1,
                label: "Unloaded archive artifact",
                created_by_principal_id: "prn_owner",
                created_at: "2026-01-15T22:01:00Z",
              },
            ],
          }}
          liveAnnouncements={announcements}
          announcementBatchMs={delayMs}
          viewportMode="desktop"
          onSelectRoom={vi.fn()}
        />
      );
    }

    render(<EdgeCasesHarness />);

    // Delay-only change from 1000ms -> 0ms flushes pending announcement immediately without new arrival (F25)
    const liveRegion = screen.getByTestId("workspace-batched-live-region");
    expect(liveRegion.textContent).toBe("");
    act(() => {
      setDelayOnly(0);
    });
    expect(liveRegion.textContent).toBe("Initial delayed announcement");

    // Appending past 500 entries only emits the newly appended item, NEVER replaying 1..501 (F33)
    const bulk501: WorkspaceLiveAnnouncement[] = Array.from({ length: 501 }, (_, i) => ({
      id: `bulk_${i + 1}`,
      text: `Bulk update ${i + 1}`,
    }));
    act(() => {
      appendAnnouncements(bulk501);
    });
    act(() => {
      appendAnnouncements([{ id: "bulk_502", text: "Single latest update 502" }]);
    });
    expect(liveRegion.textContent).toBe("Single latest update 502");

    // In Search & Pins, unresolvable artifact pin has NO dead Open button; historical v1 pin opens v1 in Re-briefs (F08)
    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));
    const unknownPin = document.querySelector('li[data-pin-id="pin_unknown_art"]') as HTMLElement;
    expect(within(unknownPin).queryByRole("button", { name: "Open" })).toBeNull();

    const v1Pin = document.querySelector('li[data-pin-id="pin_hist_v1"]') as HTMLElement;
    fireEvent.click(within(v1Pin).getByRole("button", { name: "Open" }));
    expect(screen.getByRole("tab", { name: "Re-briefs" }).getAttribute("aria-selected")).toBe("true");
    const originalCol = screen.getByRole("article", { name: "Original synthesis v1" });
    expect(originalCol.textContent).toContain("Synthesis v1 (Historical target)");
  });

  it("consumes artifact focus once so refreshes keep manual RebriefComparison selection (F34) and re-clicking the same pin restores it (F35)", () => {
    const threeSyntheses: readonly RebriefSynthesisSnapshot[] = [
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v3",
        version: 3,
        status: "current",
        title: "Synthesis v3 (Current)",
      },
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v2",
        version: 2,
        status: "superseded",
        title: "Synthesis v2 (Manual choice)",
      },
      {
        ...SYNTHESES_FIXTURE[1]!,
        artifact_id: "art_briefing_v1",
        version: 1,
        status: "superseded",
        title: "Synthesis v1 (Historical target)",
      },
    ];

    let triggerRefresh!: () => void;

    function ArtifactFocusHarness() {
      const [refreshTick, setRefreshTick] = useState(0);
      triggerRefresh = () => setRefreshTick((n) => n + 1);
      // Fresh array references on every background room refresh
      const freshMandates = [...MANDATE_VERSIONS_FIXTURE];
      const freshSyntheses = [...threeSyntheses];

      return (
        <div data-refresh-tick={refreshTick}>
          <RoomsWorkspaceLayout
            rooms={ROOMS_FIXTURE}
            activeRoomId="room_night_wire"
            activeRoomTitle="Night Wire"
            activeRoomProfile="night_wire"
            members={MEMBERS_FIXTURE}
            contributions={CONTRIBUTIONS_FIXTURE}
            evidence={EVIDENCE_FIXTURE}
            rebriefProps={{
              mandateVersions: freshMandates,
              syntheses: freshSyntheses,
            }}
            searchPinsProps={{
              roomId: "room_night_wire",
              currentPrincipalId: "prn_owner",
              currentUserRole: "owner",
              personalPins: [],
              roomPins: [
                {
                  pin_id: "pin_hist_v1",
                  room_id: "room_night_wire",
                  scope: "room",
                  target_kind: "artifact",
                  target_id: "art_briefing_v1",
                  target_seq: 1,
                  revision: 1,
                  label: "Historical v1 brief",
                  created_by_principal_id: "prn_owner",
                  created_at: "2026-01-15T22:00:00Z",
                },
              ],
            }}
            viewportMode="desktop"
            onSelectRoom={vi.fn()}
          />
        </div>
      );
    }

    render(<ArtifactFocusHarness />);

    // Open historical v1 pin -> selects v1
    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));
    const v1Pin = document.querySelector('li[data-pin-id="pin_hist_v1"]') as HTMLElement;
    fireEvent.click(within(v1Pin).getByRole("button", { name: "Open" }));
    expect(screen.getByRole("article", { name: "Original synthesis v1" }).textContent).toContain(
      "Synthesis v1 (Historical target)",
    );

    // Manually select v2 in Original dropdown
    const originalSelect = screen.getByLabelText("Original synthesis") as HTMLSelectElement;
    fireEvent.change(originalSelect, { target: { value: "art_briefing_v2" } });
    expect(screen.getByRole("article", { name: "Original synthesis v2" }).textContent).toContain(
      "Synthesis v2 (Manual choice)",
    );

    // Background room refresh supplies fresh array references -> manual v2 selection MUST survive (F34)
    act(() => {
      triggerRefresh();
    });
    expect(screen.getByRole("article", { name: "Original synthesis v2" }).textContent).toContain(
      "Synthesis v2 (Manual choice)",
    );

    // Clicking Open on the SAME v1 pin again MUST restore v1 (F35)
    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));
    const v1PinAgain = document.querySelector('li[data-pin-id="pin_hist_v1"]') as HTMLElement;
    fireEvent.click(within(v1PinAgain).getByRole("button", { name: "Open" }));
    expect(screen.getByRole("article", { name: "Original synthesis v1" }).textContent).toContain(
      "Synthesis v1 (Historical target)",
    );
  });

  it("preserves pending re-brief idempotencyKey across desktop inspector collapse/reopen and clears it on success (F19)", async () => {
    const onTriggerRebrief = vi
      .fn()
      .mockRejectedValueOnce(new Error("Gateway timeout"))
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(undefined);

    render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        rebriefProps={{
          mandateVersions: MANDATE_VERSIONS_FIXTURE,
          syntheses: SYNTHESES_FIXTURE,
          onTriggerRebrief,
        }}
        searchPinsProps={{
          roomId: "room_night_wire",
          currentPrincipalId: "prn_owner",
          currentUserRole: "owner",
          personalPins: [],
          roomPins: [],
        }}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("tab", { name: "Re-briefs" }));
    fireEvent.click(screen.getByRole("button", { name: /Re-brief v1/ }));
    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toContain("Gateway timeout");
    });
    const failedKey = onTriggerRebrief.mock.calls[0]?.[0]?.idempotencyKey as string;

    // Collapse desktop inspector (unmounts RoomInspector/RebriefComparison) and reopen
    fireEvent.click(screen.getByRole("button", { name: "Collapse inspector" }));
    expect(screen.queryByTestId("room-inspector")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show inspector" }));
    expect(screen.getByTestId("room-inspector")).toBeTruthy();

    // Retry re-brief after reopen -> MUST reuse exact same idempotencyKey (F19)
    fireEvent.click(screen.getByRole("button", { name: /Re-brief v1/ }));
    await waitFor(() => expect(onTriggerRebrief).toHaveBeenCalledTimes(2));
    expect(onTriggerRebrief.mock.calls[1]?.[0]?.idempotencyKey).toBe(failedKey);

    // Subsequent re-brief after success generates a fresh key
    fireEvent.click(screen.getByRole("button", { name: /Re-brief v1/ }));
    await waitFor(() => expect(onTriggerRebrief).toHaveBeenCalledTimes(3));
    expect(onTriggerRebrief.mock.calls[2]?.[0]?.idempotencyKey).not.toBe(failedKey);
  });

  it("preserves submitted search pagination across mobile inspector drawer close on contribution jump and reopen (F31)", async () => {
    const searchCalls: SearchPanelQuery[] = [];

    function MobileSearchPaginationHarness() {
      const [result, setResult] = useState<SearchPanelResult | null>(null);
      const onSearch = async (query: SearchPanelQuery) => {
        searchCalls.push(query);
        setResult({
          room_id: "room_night_wire",
          query: query.q,
          history_visible_from_seq: 0,
          total_hits: 2,
          next_cursor: query.cursor ? null : "cur_mobile_page_2",
          hits: [
            {
              hit_id: "hit_mob_1",
              kind: "message",
              entity_id: "cnt_root_1",
              room_seq: 1,
              title: "AAPL services margin",
              snippet: "Services margin reached 74.1%",
              author_display_name: "Desk Wire",
              created_at: "2026-01-15T14:00:00Z",
            },
          ],
        });
      };

      return (
        <RoomsWorkspaceLayout
          rooms={ROOMS_FIXTURE}
          activeRoomId="room_night_wire"
          activeRoomTitle="Night Wire"
          activeRoomProfile="night_wire"
          members={MEMBERS_FIXTURE}
          contributions={CONTRIBUTIONS_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          searchPinsProps={{
            roomId: "room_night_wire",
            currentPrincipalId: "prn_owner",
            currentUserRole: "owner",
            availableBots: [
              { principal_id: "prn_wire_bot", display_name: "Desk Wire", handle: "@wire" },
            ],
            searchResult: result,
            onSearch,
            personalPins: [],
            roomPins: [],
          }}
          viewportMode="mobile"
          onSelectRoom={vi.fn()}
        />
      );
    }

    render(<MobileSearchPaginationHarness />);

    // Open mobile Inspector drawer -> Search & Pins -> run filtered search
    fireEvent.click(screen.getByTestId("mobile-menu-button"));
    fireEvent.click(within(screen.getByTestId("mobile-nav-menu")).getByRole("button", { name: /Inspector/i }));
    const drawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    fireEvent.click(within(drawer).getByRole("tab", { name: "Search & Pins" }));
    fireEvent.change(within(drawer).getByLabelText("Search messages and artifacts"), {
      target: { value: "margin" },
    });
    fireEvent.change(within(drawer).getByLabelText("Bot filter"), {
      target: { value: "Desk Wire" },
    });
    fireEvent.change(within(drawer).getByLabelText("From (UTC)"), {
      target: { value: "2026-01-15" },
    });
    fireEvent.click(within(drawer).getByRole("button", { name: "Search room" }));

    await waitFor(() => {
      expect(within(drawer).getByRole("button", { name: "Load more results" })).toBeTruthy();
    });

    // Jump to loaded contribution -> closes mobile drawer (unmounts RoomSearchPinsPanel)
    fireEvent.click(within(drawer).getByRole("button", { name: "Jump to item" }));
    expect(screen.queryByRole("dialog", { name: "Contextual inspector" })).toBeNull();

    // Reopen mobile Inspector drawer -> Load more results MUST stay enabled and preserve original filters (F31)
    fireEvent.click(screen.getByTestId("mobile-menu-button"));
    fireEvent.click(within(screen.getByTestId("mobile-nav-menu")).getByRole("button", { name: /Inspector/i }));
    const reopenedDrawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    const loadMoreBtn = within(reopenedDrawer).getByRole("button", {
      name: "Load more results",
    }) as HTMLButtonElement;
    expect(loadMoreBtn.disabled).toBe(false);

    fireEvent.click(loadMoreBtn);
    await waitFor(() => expect(searchCalls).toHaveLength(2));
    expect(searchCalls[1]).toEqual({
      q: "margin",
      bot_name: "Desk Wire",
      from_utc: "2026-01-15T00:00:00.000Z",
      cursor: "cur_mobile_page_2",
    });
  });

  it("does not let an earlier unmounted re-brief completion clear a newer retry key across inspector remounts (F36)", async () => {
    const threeSyntheses: readonly RebriefSynthesisSnapshot[] = [
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v3",
        version: 3,
        status: "current",
        title: "Synthesis v3 (Current)",
      },
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v2",
        version: 2,
        status: "superseded",
        title: "Synthesis v2",
      },
      {
        ...SYNTHESES_FIXTURE[1]!,
        artifact_id: "art_briefing_v1",
        version: 1,
        status: "superseded",
        title: "Synthesis v1",
      },
    ];

    let resolveRequestA!: () => void;
    const onTriggerRebrief = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise<void>((resolve) => {
            resolveRequestA = resolve;
          }),
      )
      .mockRejectedValueOnce(new Error("Request B timeout"))
      .mockResolvedValueOnce(undefined);

    render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        rebriefProps={{
          mandateVersions: MANDATE_VERSIONS_FIXTURE,
          syntheses: threeSyntheses,
          onTriggerRebrief,
        }}
        searchPinsProps={{
          roomId: "room_night_wire",
          currentPrincipalId: "prn_owner",
          currentUserRole: "owner",
          personalPins: [],
          roomPins: [],
        }}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    // Start deferred request A for v1 (select v1 first)
    fireEvent.click(screen.getByRole("tab", { name: "Re-briefs" }));
    fireEvent.change(screen.getByLabelText("Original synthesis"), {
      target: { value: "art_briefing_v1" },
    });
    fireEvent.click(screen.getByRole("button", { name: /Re-brief v1/ }));
    expect(onTriggerRebrief).toHaveBeenCalledTimes(1);
    const keyA = onTriggerRebrief.mock.calls[0]?.[0]?.idempotencyKey as string;

    // Collapse & reopen inspector (unmounts A's RebriefComparison instance), submit B (v2) which rejects
    fireEvent.click(screen.getByRole("button", { name: "Collapse inspector" }));
    fireEvent.click(screen.getByRole("button", { name: "Show inspector" }));
    fireEvent.click(screen.getByRole("button", { name: /Re-brief v2/ }));
    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toContain("Request B timeout");
    });
    const keyB = onTriggerRebrief.mock.calls[1]?.[0]?.idempotencyKey as string;
    expect(keyB).not.toBe(keyA);

    // Late completion of earlier request A MUST NOT clear request B's saved retry key (F36)
    await act(async () => {
      resolveRequestA();
    });

    fireEvent.click(screen.getByRole("button", { name: /Re-brief v2/ }));
    await waitFor(() => expect(onTriggerRebrief).toHaveBeenCalledTimes(3));
    expect(onTriggerRebrief.mock.calls[2]?.[0]?.idempotencyKey).toBe(keyB);
  });

  it("ignores late out-of-order completions from unmounted searches across mobile drawer remounts (F37)", async () => {
    const searchCalls: SearchPanelQuery[] = [];
    let resolveAlpha!: () => void;

    function OutOfOrderSearchHarness() {
      const [result, setResult] = useState<SearchPanelResult | null>(null);
      const onSearch = async (query: SearchPanelQuery) => {
        searchCalls.push(query);
        if (query.q === "alpha") {
          await new Promise<void>((resolve) => {
            resolveAlpha = resolve;
          });
          return;
        }
        setResult({
          room_id: "room_night_wire",
          query: query.q,
          history_visible_from_seq: 0,
          total_hits: 2,
          next_cursor: query.cursor ? null : "cur_beta_2",
          hits: [
            {
              hit_id: "hit_beta_1",
              kind: "message",
              entity_id: "cnt_root_1",
              room_seq: 1,
              title: "Beta result",
              snippet: "Latest beta match",
              author_display_name: "Risk Desk",
              created_at: "2026-01-16T14:00:00Z",
            },
          ],
        });
      };

      return (
        <RoomsWorkspaceLayout
          rooms={ROOMS_FIXTURE}
          activeRoomId="room_night_wire"
          activeRoomTitle="Night Wire"
          activeRoomProfile="night_wire"
          members={MEMBERS_FIXTURE}
          contributions={CONTRIBUTIONS_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          searchPinsProps={{
            roomId: "room_night_wire",
            currentPrincipalId: "prn_owner",
            currentUserRole: "owner",
            availableBots: [
              { principal_id: "prn_wire_bot", display_name: "Desk Wire", handle: "@wire" },
              { principal_id: "prn_risk_bot", display_name: "Risk Desk", handle: "@risk" },
            ],
            searchResult: result,
            onSearch,
            personalPins: [],
            roomPins: [],
          }}
          viewportMode="mobile"
          onSelectRoom={vi.fn()}
        />
      );
    }

    render(<OutOfOrderSearchHarness />);

    // Start deferred search "alpha"
    fireEvent.click(screen.getByTestId("mobile-menu-button"));
    fireEvent.click(within(screen.getByTestId("mobile-nav-menu")).getByRole("button", { name: /Inspector/i }));
    let drawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    fireEvent.click(within(drawer).getByRole("tab", { name: "Search & Pins" }));
    fireEvent.change(within(drawer).getByLabelText("Search messages and artifacts"), {
      target: { value: "alpha" },
    });
    fireEvent.change(within(drawer).getByLabelText("Bot filter"), {
      target: { value: "Desk Wire" },
    });
    fireEvent.click(within(drawer).getByRole("button", { name: "Search room" }));
    expect(searchCalls).toHaveLength(1);

    // Close & reopen drawer, then run newer search "beta" which completes immediately
    fireEvent.click(within(drawer).getByRole("button", { name: "Close drawer" }));
    fireEvent.click(screen.getByTestId("mobile-menu-button"));
    fireEvent.click(within(screen.getByTestId("mobile-nav-menu")).getByRole("button", { name: /Inspector/i }));
    drawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    fireEvent.change(within(drawer).getByLabelText("Search messages and artifacts"), {
      target: { value: "beta" },
    });
    fireEvent.change(within(drawer).getByLabelText("Bot filter"), {
      target: { value: "Risk Desk" },
    });
    fireEvent.click(within(drawer).getByRole("button", { name: "Search room" }));
    await waitFor(() => {
      expect(within(drawer).getByRole("button", { name: "Load more results" })).toBeTruthy();
    });

    // Now resolve the stale unmounted "alpha" search late -> MUST NOT overwrite "beta" filters (F37)
    await act(async () => {
      resolveAlpha();
    });

    // Close & reopen drawer -> pagination stays enabled with "beta" + "Risk Desk", NEVER "alpha"
    fireEvent.click(within(drawer).getByRole("button", { name: "Close drawer" }));
    fireEvent.click(screen.getByTestId("mobile-menu-button"));
    fireEvent.click(within(screen.getByTestId("mobile-nav-menu")).getByRole("button", { name: /Inspector/i }));
    drawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    const loadMoreBtn = within(drawer).getByRole("button", {
      name: "Load more results",
    }) as HTMLButtonElement;
    expect(loadMoreBtn.disabled).toBe(false);

    fireEvent.click(loadMoreBtn);
    await waitFor(() => expect(searchCalls).toHaveLength(3));
    expect(searchCalls[2]).toEqual({
      q: "beta",
      bot_name: "Risk Desk",
      cursor: "cur_beta_2",
    });
  });

  it("does not replay a consumed historical artifact jump after viewport resize transitions (F38)", () => {
    const threeSyntheses: readonly RebriefSynthesisSnapshot[] = [
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v3",
        version: 3,
        status: "current",
        title: "Synthesis v3 (Current)",
      },
      {
        ...SYNTHESES_FIXTURE[0]!,
        artifact_id: "art_briefing_v2",
        version: 2,
        status: "superseded",
        title: "Synthesis v2 (Default latest historical)",
      },
      {
        ...SYNTHESES_FIXTURE[1]!,
        artifact_id: "art_briefing_v1",
        version: 1,
        status: "superseded",
        title: "Synthesis v1 (Historical pin target)",
      },
    ];

    let setViewport!: (mode: "desktop" | "intermediate" | "mobile") => void;

    function ViewportTransitionHarness() {
      const [mode, setMode] = useState<"desktop" | "intermediate" | "mobile">("desktop");
      setViewport = setMode;
      return (
        <RoomsWorkspaceLayout
          rooms={ROOMS_FIXTURE}
          activeRoomId="room_night_wire"
          activeRoomTitle="Night Wire"
          activeRoomProfile="night_wire"
          members={MEMBERS_FIXTURE}
          contributions={CONTRIBUTIONS_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          rebriefProps={{
            mandateVersions: MANDATE_VERSIONS_FIXTURE,
            syntheses: threeSyntheses,
          }}
          searchPinsProps={{
            roomId: "room_night_wire",
            currentPrincipalId: "prn_owner",
            currentUserRole: "owner",
            personalPins: [],
            roomPins: [
              {
                pin_id: "pin_hist_v1",
                room_id: "room_night_wire",
                scope: "room",
                target_kind: "artifact",
                target_id: "art_briefing_v1",
                target_seq: 1,
                revision: 1,
                label: "Historical v1 brief",
                created_by_principal_id: "prn_owner",
                created_at: "2026-01-15T22:00:00Z",
              },
            ],
          }}
          viewportMode={mode}
          onSelectRoom={vi.fn()}
        />
      );
    }

    render(<ViewportTransitionHarness />);

    // Open historical v1 pin, then manually switch to v2
    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));
    const v1Pin = document.querySelector('li[data-pin-id="pin_hist_v1"]') as HTMLElement;
    fireEvent.click(within(v1Pin).getByRole("button", { name: "Open" }));
    expect(screen.getByRole("article", { name: "Original synthesis v1" }).textContent).toContain(
      "Synthesis v1 (Historical pin target)",
    );

    fireEvent.change(screen.getByLabelText("Original synthesis"), {
      target: { value: "art_briefing_v2" },
    });
    expect(screen.getByRole("article", { name: "Original synthesis v2" }).textContent).toContain(
      "Synthesis v2 (Default latest historical)",
    );

    // Transition desktop -> intermediate (collapses/unmounts inspector), then reopen inspector
    act(() => {
      setViewport("intermediate");
    });
    expect(screen.queryByTestId("room-inspector")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Show inspector" }));
    // Must NOT replay the already-consumed v1 pin jump (F38)
    expect(screen.getByRole("article", { name: "Original synthesis v2" }).textContent).toContain(
      "Synthesis v2 (Default latest historical)",
    );
  });

  it("preserves per-room drafts & reading position on switch, resets inspector state across rooms (F06), never steals focus/scroll on SSE reconnects (F27), and cancels delayed timers on immediate flush (F25)", () => {
    vi.useFakeTimers();
    const transport = createStubComposerTransport();
    let triggerSseBurst!: () => void;
    let triggerImmediateFlush!: () => void;

    function StatefulWorkspaceHarness() {
      const [activeRoomId, setActiveRoomId] = useState("room_night_wire");
      const [drafts, setDrafts] = useState<Record<string, string>>({
        room_night_wire: "",
        room_general_ops: "Saved general draft",
      });
      const [readingPositions, setReadingPositions] = useState<
        Record<string, { readonly contributionId: string | null; readonly scrollTop: number; readonly lastReadSeq: number }>
      >({
        room_night_wire: { contributionId: "cnt_root_1", scrollTop: 0, lastReadSeq: 1 },
        room_general_ops: { contributionId: null, scrollTop: 140, lastReadSeq: 0 },
      });
      const [streamStatus, setStreamStatus] = useState<WorkspaceStreamStatus>("open");
      const [announcements, setAnnouncements] = useState<readonly WorkspaceLiveAnnouncement[]>([]);
      const [batchMs, setBatchMs] = useState(300);

      triggerSseBurst = () => {
        setStreamStatus("polling");
        setAnnouncements([
          { id: "evt_1", text: "New dispatch in Architecture Desk" },
          { id: "evt_2", text: "Stream reconnecting via polling snapshots" },
          { id: "evt_3", text: "1 approval waiting in Architecture Desk" },
        ]);
      };

      triggerImmediateFlush = () => {
        setBatchMs(0);
        setAnnouncements((prev) => [
          ...prev,
          { id: "evt_4", text: "Urgent stream recovery completed" },
        ]);
      };

      return (
        <RoomsWorkspaceLayout
          rooms={ROOMS_FIXTURE}
          activeRoomId={activeRoomId}
          activeRoomTitle={activeRoomId === "room_night_wire" ? "Night Wire" : "Architecture Desk"}
          activeRoomProfile={activeRoomId === "room_night_wire" ? "night_wire" : "general"}
          hasUnsentDraftByRoomId={{
            room_night_wire: Boolean(drafts.room_night_wire?.trim()),
            room_general_ops: Boolean(drafts.room_general_ops?.trim()),
          }}
          members={MEMBERS_FIXTURE}
          contributions={CONTRIBUTIONS_FIXTURE}
          evidence={EVIDENCE_FIXTURE}
          searchPinsProps={{
            roomId: activeRoomId,
            currentPrincipalId: "prn_owner",
            currentUserRole: "owner",
            personalPins: [],
            roomPins: [],
            onSearch: vi.fn(),
          }}
          composerPolicy={COMPOSER_POLICY_FIXTURE}
          composerTransport={transport}
          draftValue={drafts[activeRoomId] ?? ""}
          onDraftChange={(roomId, nextBody) =>
            setDrafts((prev) => ({ ...prev, [roomId]: nextBody }))
          }
          readingPosition={readingPositions[activeRoomId] ?? null}
          onSaveReadingPosition={(roomId, pos) =>
            setReadingPositions((prev) => ({
              ...prev,
              [roomId]: {
                contributionId: pos.contributionId ?? prev[roomId]?.contributionId ?? null,
                scrollTop: pos.scrollTop ?? prev[roomId]?.scrollTop ?? 0,
                lastReadSeq: prev[roomId]?.lastReadSeq ?? 0,
              },
            }))
          }
          streamStatus={streamStatus}
          liveAnnouncements={announcements}
          announcementBatchMs={batchMs}
          viewportMode="desktop"
          onSelectRoom={setActiveRoomId}
        />
      );
    }

    render(<StatefulWorkspaceHarness />);

    // Open Search & Pins and type a query in room A
    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));
    fireEvent.change(screen.getByLabelText("Search messages and artifacts"), {
      target: { value: "room A query" },
    });

    const textarea = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
    textarea.focus();
    fireEvent.change(textarea, { target: { value: "Unsent AAPL question" } });

    const wireScroll = screen.getByTestId("rooms-wire-scroll");
    wireScroll.scrollTop = 215;
    fireEvent.scroll(wireScroll);

    // Trigger SSE burst imperatively WITHOUT calling textarea.focus() again (F27)
    act(() => {
      triggerSseBurst();
    });

    // Immediately: active room, focus, and scrollTop survive untouched!
    expect(screen.getByRole("heading", { level: 2, name: "Night Wire" })).toBeTruthy();
    expect(document.activeElement).toBe(textarea);
    expect(wireScroll.scrollTop).toBe(215);

    const liveRegion = screen.getByTestId("workspace-batched-live-region");
    expect(liveRegion.getAttribute("aria-live")).toBe("polite");
    expect(liveRegion.getAttribute("aria-atomic")).toBe("true");
    expect(liveRegion.textContent).toBe("");

    // Immediate flush cancels pending timer and flushes all 4 updates cleanly without stealing focus (F25, F27)
    act(() => {
      triggerImmediateFlush();
    });
    expect(liveRegion.textContent).toContain("4 updates:");
    expect(liveRegion.textContent).toContain("Urgent stream recovery completed");
    expect(document.activeElement).toBe(textarea);

    // Switch to Architecture Desk (general profile) -> inspector collapses to Smart Peek by default,
    // and reopening confirms it reset to Overview & cleared room A search query (F06)
    fireEvent.click(screen.getByRole("button", { name: /Architecture Desk/ }));
    expect(screen.getByTestId("rooms-workspace-layout").getAttribute("data-inspector-collapsed")).toBe("true");
    fireEvent.click(screen.getByTestId("inspector-peek-tab"));
    expect(screen.getByRole("tab", { name: "Overview" }).getAttribute("aria-selected")).toBe("true");
    expect((screen.getByLabelText("Draft message") as HTMLTextAreaElement).value).toBe(
      "Saved general draft",
    );
    expect(screen.getByTestId("rooms-wire-scroll").scrollTop).toBe(140);

    fireEvent.click(screen.getByRole("tab", { name: "Search & Pins" }));
    expect(
      (screen.getByLabelText("Search messages and artifacts") as HTMLInputElement).value,
    ).toBe("");

    // Switch back to Night Wire -> draft and reading position survive!
    fireEvent.click(screen.getByRole("button", { name: /Night Wire/ }));
    expect((screen.getByLabelText("Draft message") as HTMLTextAreaElement).value).toBe(
      "Unsent AAPL question",
    );
    expect(screen.getByTestId("rooms-wire-scroll").scrollTop).toBe(215);
  });

  it("verifies WCAG 2.2 AA CSS contracts (reduced motion, focus-visible, 320px reflow) and path/network redaction across all T214 files", () => {
    const legacyRoomsCss = readFileSync(resolve(WEB_ROOT, "src/styles/rooms.css"), "utf8");
    const roomsCss = readFileSync(resolve(WEB_ROOT, "src/nightwire/rooms.css"), "utf8");

    expect(legacyRoomsCss).not.toMatch(/:root\s*\{/);
    expect(legacyRoomsCss).toContain('@import "../nightwire/rooms.css";');

    expect(roomsCss).not.toMatch(/:root\s*\{/);
    expect(roomsCss).toMatch(/@media\s*\(prefers-reduced-motion:\s*reduce\)/);
    expect(roomsCss).toContain("animation: none !important;");
    expect(roomsCss).toContain("transition: none !important;");
    expect(roomsCss).toContain(":focus-visible");
    expect(roomsCss).toContain("@media (forced-colors: active)");
    expect(roomsCss).toMatch(/@media\s*\(max-width:\s*768px\)/);
    expect(roomsCss).toMatch(/\.tq-rooms-grid--mobile\s*\{\s*grid-template-columns: minmax\(0, 1fr\)/);
    expect(roomsCss).toContain("overflow-x: clip;");
    expect(roomsCss).toContain("max-width: 100%;");
    expect(roomsCss).not.toMatch(/box-shadow\s*:/);
    expect(roomsCss).not.toMatch(/linear-gradient\s*\(/);

    const t214Files = [
      "src/components/RoomInspector.tsx",
      "src/components/RebriefComparison.tsx",
      "src/components/RoomSearchPinsPanel.tsx",
      "src/components/RoomsWorkspaceLayout.tsx",
      "src/styles/rooms.css",
      "src/nightwire/rooms.css",
    ];
    for (const relPath of t214Files) {
      const content = readFileSync(resolve(WEB_ROOT, relPath), "utf8");
      expect(content).not.toMatch(/\/home\/|\/Users\/|\.ts\.net|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./);
      expect(content).not.toMatch(/\bfetch\s*\(|\bnew\s+EventSource\b/);
    }
  });

  it("enforces DESIGN.md icon-only chrome on Inspector tabs and composer Send button", () => {
    const view = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        searchPinsProps={{
          roomId: "room_night_wire",
          currentPrincipalId: "prn_owner",
          currentUserRole: "owner",
          personalPins: [],
          roomPins: [],
          onSearch: vi.fn(),
        }}
        composerPolicy={COMPOSER_POLICY_FIXTURE}
        draftValue=""
        onDraftChange={vi.fn()}
        onSelectRoom={vi.fn()}
        viewportMode="desktop"
      />,
    );

    // Every Inspector tab renders an inline SVG icon with aria-label + tooltip and zero visible word text.
    const inspectorTabs = view.container.querySelectorAll<HTMLButtonElement>(
      'button[role="tab"][data-inspector-tab]',
    );
    expect(inspectorTabs.length).toBeGreaterThanOrEqual(4);
    for (const tab of inspectorTabs) {
      expect(tab.querySelector("svg")).toBeTruthy();
      expect(tab.getAttribute("aria-label")?.trim().length).toBeGreaterThan(0);
      expect(
        (tab.getAttribute("title") ?? tab.getAttribute("data-tooltip") ?? "").trim().length,
      ).toBeGreaterThan(0);
      // Allow optional numeric count badge (e.g. "3"), never visible word labels like "Overview" or "Evidence".
      expect(tab.textContent?.trim() ?? "").toMatch(/^\d*$/);
    }

    // Composer Send button renders an inline SVG icon with aria-label + tooltip and never visible jargon like "File".
    const sendBtn = view.container.querySelector<HTMLButtonElement>(".tq-composer-send-btn");
    expect(sendBtn).toBeTruthy();
    expect(sendBtn?.querySelector("svg")).toBeTruthy();
    expect(sendBtn?.getAttribute("aria-label")?.trim()).toBe("Send");
    expect(
      (sendBtn?.getAttribute("title") ?? sendBtn?.getAttribute("data-tooltip") ?? "").trim().length,
    ).toBeGreaterThan(0);
    expect(sendBtn?.textContent?.trim()).toBe("");
  });

  it("collapses and reopens the Rooms & Bots rail on desktop while omitting desktop collapse controls on mobile", () => {
    const view = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        composerPolicy={COMPOSER_POLICY_FIXTURE}
        draftValue=""
        onDraftChange={vi.fn()}
        onSelectRoom={vi.fn()}
        viewportMode="desktop"
      />,
    );

    const shell = screen.getByTestId("rooms-workspace-layout");
    expect(shell.getAttribute("data-rail-collapsed")).toBe("false");
    expect(screen.getByRole("link", { name: "Skip to rooms rail" })).toBeTruthy();

    fireEvent.click(screen.getByTestId("collapse-rooms-rail-button"));

    expect(shell.getAttribute("data-rail-collapsed")).toBe("true");
    expect(screen.queryByRole("link", { name: "Skip to rooms rail" })).toBeNull();
    const peekTab = screen.getByTestId("rooms-rail-peek-tab");
    expect(peekTab.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByRole("button", { name: "Show rooms" })).toBe(peekTab);

    fireEvent.click(peekTab);

    expect(shell.getAttribute("data-rail-collapsed")).toBe("false");
    expect(screen.getByRole("link", { name: "Skip to rooms rail" })).toBeTruthy();
    expect(screen.getByTestId("collapse-rooms-rail-button")).toBeTruthy();

    view.rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        composerPolicy={COMPOSER_POLICY_FIXTURE}
        draftValue=""
        onDraftChange={vi.fn()}
        onSelectRoom={vi.fn()}
        viewportMode="mobile"
      />,
    );

    expect(shell.getAttribute("data-rail-collapsed")).toBe("false");
    expect(screen.queryByTestId("collapse-rooms-rail-button")).toBeNull();
    expect(screen.queryByTestId("rooms-rail-peek-tab")).toBeNull();
  });

  it("reapplies the profile-based desktop inspector default when switching room profiles", () => {
    const view = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        composerPolicy={COMPOSER_POLICY_FIXTURE}
        draftValue=""
        onDraftChange={vi.fn()}
        onSelectRoom={vi.fn()}
        viewportMode="desktop"
      />,
    );

    const shell = screen.getByTestId("rooms-workspace-layout");
    expect(shell.getAttribute("data-inspector-collapsed")).toBe("false");

    view.rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_general"
        activeRoomTitle="Dev Lounge"
        activeRoomProfile="general"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        composerPolicy={COMPOSER_POLICY_FIXTURE}
        draftValue=""
        onDraftChange={vi.fn()}
        onSelectRoom={vi.fn()}
        viewportMode="desktop"
      />,
    );

    expect(shell.getAttribute("data-inspector-collapsed")).toBe("true");
    expect(screen.getByTestId("inspector-peek-tab")).toBeTruthy();

    view.rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId="room_night_wire"
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={CONTRIBUTIONS_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        composerPolicy={COMPOSER_POLICY_FIXTURE}
        draftValue=""
        onDraftChange={vi.fn()}
        onSelectRoom={vi.fn()}
        viewportMode="desktop"
      />,
    );

    expect(shell.getAttribute("data-inspector-collapsed")).toBe("false");
  });

  it("renders server-provided license_class and attribution_text verbatim and omits empty badges on legacy items", () => {
    const mixedEvidence: readonly InspectorEvidenceItem[] = [
      {
        evidence_id: "ev_fx_ref",
        room_id: "room_night_wire",
        source_name: "Frankfurter ECB",
        source_kind: "market_data",
        title: "EUR/USD ECB reference rate",
        locator: "frankfurter:2026-12-30:USD:EUR",
        excerpt: "USD/EUR reference rate 0.9125.",
        observation_time: "2026-12-30T16:00:00Z",
        retrieved_at: "2026-12-30T16:05:00Z",
        visibility: "shared",
        license_class: "open_reference",
        redistribution_allowed: true,
        attribution_text: "reference rate — not a tradable quote",
      },
      {
        evidence_id: "ev_restricted_feed",
        room_id: "room_night_wire",
        source_name: "Personal BYO Feed",
        source_kind: "market_data",
        title: "Non-redistributable quote snapshot",
        locator: "byo:AAPL:2026-12-30",
        excerpt: "Personal quote snapshot.",
        observation_time: "2026-12-30T16:10:00Z",
        retrieved_at: "2026-12-30T16:11:00Z",
        visibility: "private",
        redistribution_allowed: false,
      },
      {
        evidence_id: "ev_legacy_synth",
        room_id: "room_night_wire",
        source_name: "Synthetic Desk Fixture",
        source_kind: "filing",
        title: "Legacy synthetic evidence card",
        locator: "fixture:legacy-1",
        excerpt: "No licensing metadata attached.",
        observation_time: "2026-01-15T21:30:00Z",
        retrieved_at: "2026-01-15T21:31:00Z",
        visibility: "shared",
      },
    ];

    render(
      <RoomInspector
        roomProfile="night_wire"
        evidence={mixedEvidence}
        activeTab="evidence"
      />,
    );

    const licensedCard = document.querySelector('[data-evidence-id="ev_fx_ref"]') as HTMLElement;
    expect(licensedCard).toBeTruthy();
    expect(within(licensedCard).getByText("open_reference")).toBeTruthy();
    expect(within(licensedCard).getByText("redistribution_allowed: true")).toBeTruthy();
    expect(within(licensedCard).getByText("reference rate — not a tradable quote")).toBeTruthy();

    fireEvent.click(within(licensedCard).getByRole("button", { name: "Provenance" }));
    expect(within(licensedCard).getByText("License class")).toBeTruthy();
    expect(within(licensedCard).getByText("Redistribution allowed")).toBeTruthy();
    expect(within(licensedCard).getByText("true")).toBeTruthy();
    expect(within(licensedCard).getByText("Attribution")).toBeTruthy();

    const restrictedCard = document.querySelector(
      '[data-evidence-id="ev_restricted_feed"]',
    ) as HTMLElement;
    expect(restrictedCard).toBeTruthy();
    expect(within(restrictedCard).getByText("redistribution_allowed: false")).toBeTruthy();
    fireEvent.click(within(restrictedCard).getByRole("button", { name: "Provenance" }));
    expect(within(restrictedCard).getByText("Redistribution allowed")).toBeTruthy();
    expect(within(restrictedCard).getByText("false")).toBeTruthy();

    const legacyCard = document.querySelector('[data-evidence-id="ev_legacy_synth"]') as HTMLElement;
    expect(legacyCard).toBeTruthy();
    expect(legacyCard.querySelector(".tq-license-badge")).toBeNull();
    expect(legacyCard.querySelector(".tq-license-meta")).toBeNull();
    expect(within(legacyCard).queryByText("License class")).toBeNull();
    expect(within(legacyCard).queryByText("Redistribution allowed")).toBeNull();
    expect(within(legacyCard).queryByText("Attribution")).toBeNull();
  });
});
