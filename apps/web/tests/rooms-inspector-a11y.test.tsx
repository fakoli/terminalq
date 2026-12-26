import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  RebriefComparison,
  type RebriefMandateVersion,
  type RebriefSynthesisSnapshot,
} from "../src/components/RebriefComparison";
import type { ComposerPolicy, ComposerPreviewTransport } from "../src/components/RoomComposer";
import {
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
  type AuthorizedSearchItem,
  type PinPanelItem,
} from "../src/components/RoomSearchPinsPanel";
import {
  RoomsWorkspaceLayout,
  type WorkspaceLiveAnnouncement,
  type WorkspaceStreamStatus,
} from "../src/components/RoomsWorkspaceLayout";
import type { ThreadContribution } from "../src/components/MessageThreadList";
import type { RailRoomMember, RailRoomSummary } from "../src/components/RoomsRail";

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

describe("RoomInspector — claims, evidence, verdict/DISSENT, conflicts, book & receipts (R015, R016)", () => {
  it("renders synthesis verdict fields verbatim, labelled DISSENT beside conclusion, claims-to-evidence links, conflict-first ledger, Night Wire book and sanitized receipts", () => {
    const onSelectEvidence = vi.fn();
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
        onSelectEvidence={onSelectEvidence}
      />,
    );

    // Optional server-authored verdict fields verbatim
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    expect(screen.getByText("HOLD_AND_TRIM")).toBeTruthy();
    expect(screen.getByText("High confidence")).toBeTruthy();
    expect(screen.getByText(/−7\.1 pts to 15% · ≈ \$8,650/)).toBeTruthy();
    expect(screen.getByText(/into strength, before 06 Jan/)).toBeTruthy();
    expect(
      screen.getByText("3 sources · quotes 21:59 UTC · filings FY2025 · high confidence"),
    ).toBeTruthy();

    // Labelled DISSENT beside conclusion
    const dissentSection = screen.getByRole("list", { name: "Dissent beside conclusion" });
    expect(within(dissentSection).getByText("DISSENT")).toBeTruthy();
    expect(within(dissentSection).getByText("objection")).toBeTruthy();
    expect(within(dissentSection).getByText("Risk Desk")).toBeTruthy();
    expect(
      within(dissentSection).getByText(/Trim immediately rather than staggering into strength/),
    ).toBeTruthy();

    // Conflict-first ledger ordering with explicit word badge (no color-only status)
    const ledgerSection = screen.getByTestId("inspector-ledger");
    const ledgerItems = ledgerSection.querySelectorAll<HTMLLIElement>("li[data-ledger-status]");
    expect(ledgerItems[0]?.getAttribute("data-ledger-status")).toBe("flag");
    expect(ledgerItems[0]?.textContent).toContain("CONFLICT");
    expect(ledgerItems[0]?.textContent).toContain("EPS differs $0.04");

    // Missing voices rendered in explicit words
    const missingSection = screen.getByTestId("inspector-missing-voices");
    expect(missingSection.textContent).toContain("Macro Desk");
    expect(missingSection.textContent).toContain("Timed out");

    // Authorized Night Wire book snapshot rendered verbatim
    const bookSection = screen.getByTestId("inspector-book-panel");
    expect(bookSection.textContent).toContain("AAPL");
    expect(bookSection.textContent).toContain("22.1%");
    expect(bookSection.textContent).toContain("$26,920");
    expect(bookSection.textContent).toContain("OVER CAP");
    expect(bookSection.textContent).toContain("$121,820");
    expect(bookSection.textContent).toContain("Target 84% eq · 15% FI · 1% cash");
    expect(bookSection.textContent).toContain("Cash sweep balances reflect prior-day settlement.");

    // Clicking a dissent evidence button jumps to Evidence tab and highlights timestamped provenance
    fireEvent.click(within(dissentSection).getByRole("button", { name: "Source ev_book_03" }));
    expect(onSelectEvidence).toHaveBeenCalledWith("ev_book_03");
    const highlightedCard = document.querySelector('li[data-evidence-id="ev_book_03"]');
    expect(highlightedCard?.getAttribute("data-highlighted")).toBe("true");
    expect(highlightedCard?.textContent).toContain("book:snap_20260115");
    expect(highlightedCard?.textContent).toContain("2026-01-15T21:59:00Z");

    // Claims link to timestamped evidence on Evidence tab
    const claimCard = document.querySelector('li[data-claim-id="clm_cap"]');
    expect(claimCard?.textContent).toContain("AAPL concentration exceeds the 15% single-name cap");
    fireEvent.click(within(claimCard as HTMLElement).getByRole("button", { name: /Finnhub Consensus/ }));
    const quoteCard = document.querySelector('li[data-evidence-id="ev_quote_02"]');
    expect(quoteCard?.getAttribute("data-highlighted")).toBe("true");
    expect(quoteCard?.textContent).toContain("Cross-provider conflict group: cg_eps_q4");

    // Switch via keyboard (ArrowRight) to Receipts tab and verify verbatim sanitized receipts
    const evidenceTab = screen.getByRole("tab", { name: /Evidence/ });
    evidenceTab.focus();
    fireEvent.keyDown(evidenceTab, { key: "ArrowRight" });
    const receiptsTab = screen.getByRole("tab", { name: /Receipts/ });
    expect(document.activeElement).toBe(receiptsTab);
    expect(receiptsTab.getAttribute("aria-selected")).toBe("true");

    const receiptsPanel = screen.getByTestId("inspector-receipts-panel");
    expect(receiptsPanel.textContent).toContain("edgar.fetch_filing@1.2.0");
    expect(receiptsPanel.textContent).toContain("ticker=AAPL form=10-Q section=Note4");
    expect(receiptsPanel.textContent).toContain("Details redacted after evidence revocation");

    // Expand receipt metadata and check isolation/approval fields
    const secondReceipt = receiptsPanel.querySelector('li[data-receipt-id="tc_book_02"]') as HTMLElement;
    fireEvent.click(within(secondReceipt).getByRole("button", { name: "Receipt metadata" }));
    expect(secondReceipt.textContent).toContain("docker · egress: brokered_allowlist · read-only rootfs");
    expect(secondReceipt.textContent).toContain("approved");
  });

  it("excludes finance book panel in general rooms while keeping shared inspector sections", () => {
    render(
      <RoomInspector
        roomProfile="general"
        briefing={BRIEFING_V1_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        ledger={LEDGER_FIXTURE}
        book={BOOK_FIXTURE}
        toolReceipts={RECEIPTS_FIXTURE}
      />,
    );

    expect(screen.queryByTestId("inspector-book-panel")).toBeNull();
    expect(screen.getByTestId("inspector-ledger")).toBeTruthy();
  });
});

describe("RebriefComparison — non-destructive mandate versions & re-brief comparison (R017)", () => {
  it("shows changed mandate inputs and updated conclusion alongside preserved original without mutating prior records", () => {
    const onTriggerRebrief = vi.fn();
    const originalMandateBefore = JSON.stringify(MANDATE_VERSIONS_FIXTURE[1]);
    const originalSynthesisBefore = JSON.stringify(SYNTHESES_FIXTURE[1]);

    render(
      <RebriefComparison
        mandateVersions={MANDATE_VERSIONS_FIXTURE}
        syntheses={SYNTHESES_FIXTURE}
        roomRevision={8}
        onTriggerRebrief={onTriggerRebrief}
      />,
    );

    // Changed inputs explicitly displayed
    const diffList = screen.getByLabelText("Changed mandate inputs");
    expect(diffList.textContent).toContain("Risk band:");
    expect(diffList.textContent).toContain("balanced → growth");
    expect(diffList.textContent).toContain("Horizon:");
    expect(diffList.textContent).toContain("10y → 15y");
    expect(diffList.textContent).toContain("Coverage:");
    expect(diffList.textContent).toContain("usdm → global");

    // Both original (preserved) and re-briefed columns visible side by side
    const originalCol = screen.getByRole("article", { name: "Original synthesis v1" });
    const rebriefedCol = screen.getByRole("article", { name: "Re-briefed synthesis v2" });
    expect(originalCol.getAttribute("data-immutable-record")).toBe("true");
    expect(originalCol.textContent).toContain("Balanced · 15% cap · 10Y · US+DM");
    expect(originalCol.textContent).toContain("HOLD & TRIM");
    expect(originalCol.textContent).toContain("DISSENT");

    expect(rebriefedCol.textContent).toContain("Growth · 25% cap · 15Y · Global");
    expect(rebriefedCol.textContent).toContain("HOLD FULL");
    expect(rebriefedCol.textContent).toContain("EPS provider disagreement remains unresolved");

    // Triggering linked re-brief starts a turn under current mandate without mutating prior records
    fireEvent.click(
      screen.getByRole("button", { name: /Re-brief v1 under current mandate \(v2\)/ }),
    );
    expect(onTriggerRebrief).toHaveBeenCalledTimes(1);
    expect(onTriggerRebrief).toHaveBeenCalledWith(
      expect.objectContaining({
        sourceBriefingArtifactId: "art_briefing_v1",
        mandateArtifactId: "art_mandate_v2",
        expectedRevision: 8,
      }),
    );

    // Verify zero mutation of prior mandate, evidence, or verdict objects
    expect(JSON.stringify(MANDATE_VERSIONS_FIXTURE[1])).toBe(originalMandateBefore);
    expect(JSON.stringify(SYNTHESES_FIXTURE[1])).toBe(originalSynthesisBefore);
  });
});

describe("RoomSearchPinsPanel — authorized history-bounded search & personal vs shared room pins (R022, R023)", () => {
  const authorizedItems: readonly AuthorizedSearchItem[] = [
    {
      id: "cnt_early_hidden",
      kind: "message",
      room_seq: 3,
      title: "Secret pre-join discussion",
      body: "Confidential pre-join note on margin targets.",
      author_principal_id: "prn_wire_bot",
      author_display_name: "Desk Wire",
      author_handle: "@wire",
      created_at: "2026-01-12T10:00:00Z",
    },
    {
      id: "cnt_visible_msg",
      kind: "message",
      room_seq: 12,
      title: "Services margin breakdown",
      body: "Services gross margin reached 74.1% in Q4.",
      author_principal_id: "prn_wire_bot",
      author_display_name: "Desk Wire",
      author_handle: "@wire",
      created_at: "2026-01-15T14:00:00Z",
    },
    {
      id: "art_visible_brief",
      kind: "artifact",
      room_seq: 15,
      title: "Mandate cap artifact",
      body: "Balanced single-name cap set to 15% with margin sensitivity.",
      author_principal_id: "prn_risk_bot",
      author_display_name: "Risk Desk",
      author_handle: "@risk",
      created_at: "2026-01-16T11:00:00Z",
    },
  ];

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

  it("filters authorized messages and artifacts by text, bot name and UTC date range without leaking pre-boundary items", () => {
    render(
      <RoomSearchPinsPanel
        roomId="room_night_wire"
        currentPrincipalId="prn_reviewer"
        currentUserRole="viewer"
        historyVisibleFromSeq={10}
        availableBots={[
          { principal_id: "prn_wire_bot", display_name: "Desk Wire", handle: "@wire" },
          { principal_id: "prn_risk_bot", display_name: "Risk Desk", handle: "@risk" },
        ]}
        authorizedItems={authorizedItems}
        personalPins={personalPins}
        roomPins={roomPins}
      />,
    );

    // Search "margin" — must NOT leak seq #3 item (pre-history boundary)
    fireEvent.change(screen.getByLabelText("Search messages and artifacts"), {
      target: { value: "margin" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Search room" }));

    const results = screen.getByTestId("search-results-region");
    expect(results.textContent).toContain("2 authorized matches");
    expect(results.textContent).toContain("Services margin breakdown");
    expect(results.textContent).toContain("Mandate cap artifact");
    expect(results.textContent).not.toContain("Secret pre-join discussion");
    expect(results.textContent).not.toContain("Confidential pre-join");

    // Narrow by bot name + UTC date range
    fireEvent.change(screen.getByLabelText("Bot filter"), { target: { value: "Risk Desk" } });
    fireEvent.change(screen.getByLabelText("From (UTC)"), { target: { value: "2026-01-16" } });
    fireEvent.change(screen.getByLabelText("To (UTC)"), { target: { value: "2026-01-16" } });
    fireEvent.click(screen.getByRole("button", { name: "Search room" }));

    expect(results.textContent).toContain("1 authorized match");
    expect(results.textContent).toContain("Mandate cap artifact");
    expect(results.textContent).not.toContain("Services margin breakdown");
  });

  it("keeps personal pins distinct from owner-curated shared room pins and enforces owner permissions", () => {
    const onCreatePin = vi.fn();
    const onRemovePin = vi.fn();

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

    // Shared room pins region omits seq < 10 and hides owner curation buttons for non-owner
    const sharedSection = document.querySelector('section[data-pin-scope="room"]') as HTMLElement;
    expect(sharedSection.textContent).toContain("Owner-curated mandate brief");
    expect(sharedSection.textContent).not.toContain("Hidden pre-boundary room pin");
    expect(within(sharedSection).queryByRole("button", { name: "Unpin from room" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add shared room pin" })).toBeNull();

    // Personal pins region shows ONLY current user's personal pins and allows removal/creation
    const personalSection = document.querySelector(
      'section[data-pin-scope="personal"]',
    ) as HTMLElement;
    expect(personalSection.textContent).toContain("My Q4 margin bookmark");
    expect(personalSection.textContent).not.toContain("Someone else private pin");

    fireEvent.click(screen.getByRole("button", { name: "Add personal pin" }));
    expect(onCreatePin).toHaveBeenCalledWith({
      scope: "personal",
      target_kind: "contribution",
      target_id: "cnt_visible_msg",
      label: "Services margin breakdown",
    });

    fireEvent.click(within(personalSection).getByRole("button", { name: "Remove personal pin" }));
    expect(onRemovePin).toHaveBeenCalledWith("pin_personal_mine", "personal");

    // Re-render as room owner: owner CAN curate shared room pins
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
    expect(onCreatePin).toHaveBeenLastCalledWith({
      scope: "room",
      target_kind: "artifact",
      target_id: "art_visible_brief",
      label: "Mandate cap artifact",
    });
  });
});

describe("RoomsWorkspaceLayout — shared shell, collapsible inspector, mobile drawers, focus & SSE stability (R018, R020, R021)", () => {
  it("keeps ledger conflicts and missing voices visible when inspector is collapsed at intermediate width and scopes finance panels to Night Wire", () => {
    const { rerender } = render(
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
        book={BOOK_FIXTURE}
        toolReceipts={RECEIPTS_FIXTURE}
        viewportMode="intermediate"
        onSelectRoom={vi.fn()}
      />,
    );

    // Inspector starts collapsed at intermediate width
    const toggleBtn = screen.getByRole("button", { name: "Show inspector" });
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("room-inspector")).toBeNull();

    // Yet ledger conflicts and missing voices remain visible in main view!
    const banner = screen.getByTestId("inspector-alerts-banner");
    expect(banner.getAttribute("data-inspector-collapsed")).toBe("true");
    expect(banner.textContent).toContain("CONFLICT");
    expect(banner.textContent).toContain("EPS differs $0.04");
    expect(banner.textContent).toContain("MISSING VOICE");
    expect(banner.textContent).toContain("Macro Desk");

    // Clicking "Open inspector: conflicts" expands the inspector
    fireEvent.click(within(banner).getByRole("button", { name: "Open inspector: conflicts" }));
    expect(screen.getByTestId("room-inspector")).toBeTruthy();
    expect(screen.getByTestId("inspector-book-panel")).toBeTruthy();

    // Switching to general room preserves shared amber-on-carbon shell without Night Wire finance book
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

    expect(screen.getByTestId("room-profile-badge").textContent).toBe("General Room");
    expect(screen.queryByTestId("inspector-book-panel")).toBeNull();
  });

  it("uses conversation-first mobile drawers with Escape dismissal and strict focus return to trigger buttons", () => {
    render(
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
        viewportMode="mobile"
        onSelectRoom={vi.fn()}
      />,
    );

    // Conversation-first: main conversation & alerts are visible, side panes are closed
    expect(screen.getByRole("main", { name: "Night Wire conversation" })).toBeTruthy();
    expect(screen.getByTestId("inspector-alerts-banner")).toBeTruthy();
    expect(screen.queryByTestId("mobile-drawer-rooms")).toBeNull();
    expect(screen.queryByTestId("mobile-drawer-inspector")).toBeNull();

    // Open Rooms drawer -> focus moves inside drawer -> Escape closes and restores focus to Rooms trigger
    const roomsTrigger = screen.getByRole("button", { name: "Rooms" });
    roomsTrigger.focus();
    fireEvent.click(roomsTrigger);

    const roomsDrawer = screen.getByRole("dialog", { name: "Rooms and roster" });
    expect(roomsDrawer.getAttribute("aria-modal")).toBe("true");
    fireEvent.keyDown(roomsDrawer, { key: "Escape" });

    expect(screen.queryByRole("dialog", { name: "Rooms and roster" })).toBeNull();
    expect(document.activeElement).toBe(roomsTrigger);

    // Open Inspector drawer -> Close drawer button restores focus to Inspector trigger
    const inspectorTrigger = screen.getByRole("button", { name: "Inspector" });
    inspectorTrigger.focus();
    fireEvent.click(inspectorTrigger);

    const inspectorDrawer = screen.getByRole("dialog", { name: "Contextual inspector" });
    expect(inspectorDrawer.getAttribute("aria-modal")).toBe("true");
    fireEvent.click(within(inspectorDrawer).getByRole("button", { name: "Close drawer" }));

    expect(screen.queryByRole("dialog", { name: "Contextual inspector" })).toBeNull();
    expect(document.activeElement).toBe(inspectorTrigger);
  });

  it("preserves per-room drafts & reading position on switch, never steals focus/scroll on SSE reconnects, and batches aria-live announcements", () => {
    vi.useFakeTimers();
    const transport = createStubComposerTransport();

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
      const [unreadByRoom, setUnreadByRoom] = useState({
        room_night_wire: { unread_replies: 2, unread_mentions: 1, unread_approvals: 0 },
        room_general_ops: { unread_replies: 0, unread_mentions: 0, unread_approvals: 1 },
      });

      return (
        <div>
          <button
            type="button"
            onClick={() => {
              setStreamStatus("polling");
              setUnreadByRoom((prev) => ({
                ...prev,
                room_general_ops: { unread_replies: 3, unread_mentions: 1, unread_approvals: 1 },
              }));
              setAnnouncements([
                { id: "evt_1", text: "New dispatch in Architecture Desk" },
                { id: "evt_2", text: "Stream reconnecting via polling snapshots" },
                { id: "evt_3", text: "1 approval waiting in Architecture Desk" },
              ]);
            }}
          >
            Simulate SSE burst
          </button>
          <RoomsWorkspaceLayout
            rooms={ROOMS_FIXTURE}
            activeRoomId={activeRoomId}
            activeRoomTitle={activeRoomId === "room_night_wire" ? "Night Wire" : "Architecture Desk"}
            activeRoomProfile={activeRoomId === "room_night_wire" ? "night_wire" : "general"}
            unreadByRoomId={unreadByRoom}
            hasUnsentDraftByRoomId={{
              room_night_wire: Boolean(drafts.room_night_wire?.trim()),
              room_general_ops: Boolean(drafts.room_general_ops?.trim()),
            }}
            members={MEMBERS_FIXTURE}
            contributions={CONTRIBUTIONS_FIXTURE}
            evidence={EVIDENCE_FIXTURE}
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
            announcementBatchMs={300}
            viewportMode="desktop"
            onSelectRoom={setActiveRoomId}
          />
        </div>
      );
    }

    render(<StatefulWorkspaceHarness />);

    const textarea = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
    textarea.focus();
    fireEvent.change(textarea, { target: { value: "Unsent AAPL question" } });

    const wireScroll = screen.getByTestId("rooms-wire-scroll");
    wireScroll.scrollTop = 215;
    fireEvent.scroll(wireScroll);

    // Simulate incoming SSE burst & polling reconnect while user is focused in composer
    fireEvent.click(screen.getByRole("button", { name: "Simulate SSE burst" }));
    textarea.focus();

    // Must NOT switch rooms, steal focus, or reset scrollTop
    expect(screen.getByRole("heading", { level: 2, name: "Night Wire" })).toBeTruthy();
    expect(document.activeElement).toBe(textarea);
    expect(wireScroll.scrollTop).toBe(215);

    // Live announcements are batched via aria-live="polite" after batch window
    const liveRegion = screen.getByTestId("workspace-batched-live-region");
    expect(liveRegion.getAttribute("aria-live")).toBe("polite");
    expect(liveRegion.getAttribute("aria-atomic")).toBe("true");
    expect(liveRegion.textContent).toBe("");

    act(() => {
      vi.advanceTimersByTime(300);
    });
    expect(liveRegion.textContent).toContain("3 updates:");
    expect(liveRegion.textContent).toContain("New dispatch in Architecture Desk");

    // Switch to Architecture Desk and back -> drafts and reading positions survive!
    fireEvent.click(screen.getByRole("button", { name: /Architecture Desk/ }));
    expect((screen.getByLabelText("Draft message") as HTMLTextAreaElement).value).toBe(
      "Saved general draft",
    );
    expect(screen.getByTestId("rooms-wire-scroll").scrollTop).toBe(140);

    fireEvent.click(screen.getByRole("button", { name: /Night Wire/ }));
    expect((screen.getByLabelText("Draft message") as HTMLTextAreaElement).value).toBe(
      "Unsent AAPL question",
    );
    expect(screen.getByTestId("rooms-wire-scroll").scrollTop).toBe(215);
  });

  it("verifies WCAG 2.2 AA CSS contracts (reduced motion, focus-visible, 320px reflow) and public-safe hygiene across all T214 files", () => {
    const roomsCss = readFileSync(resolve(WEB_ROOT, "src/styles/rooms.css"), "utf8");

    // Reduced motion suppression
    expect(roomsCss).toMatch(/@media\s*\(prefers-reduced-motion:\s*reduce\)/);
    expect(roomsCss).toContain("animation: none !important;");
    expect(roomsCss).toContain("transition: none !important;");

    // Visible focus & forced-colors support
    expect(roomsCss).toContain(":focus-visible");
    expect(roomsCss).toContain("@media (forced-colors: active)");

    // 320px reflow without horizontal scroll
    expect(roomsCss).toMatch(/@media\s*\(max-width:\s*360px\)/);
    expect(roomsCss).toContain("overflow-x: clip;");
    expect(roomsCss).toContain("max-width: 100%;");

    // Flat amber-on-carbon design invariants (zero drop shadows, zero gradients)
    expect(roomsCss).not.toMatch(/box-shadow\s*:/);
    expect(roomsCss).not.toMatch(/linear-gradient\s*\(/);

    // Public-safe hygiene across all T214 source files
    const t214Files = [
      "src/components/RoomInspector.tsx",
      "src/components/RebriefComparison.tsx",
      "src/components/RoomSearchPinsPanel.tsx",
      "src/components/RoomsWorkspaceLayout.tsx",
      "src/styles/rooms.css",
    ];
    for (const relPath of t214Files) {
      const content = readFileSync(resolve(WEB_ROOT, relPath), "utf8");
      expect(content).not.toMatch(/\/home\/|\/Users\/|\.ts\.net|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./);
      expect(content).not.toMatch(/\bfetch\s*\(|\bnew\s+EventSource\b/);
    }
  });
});
