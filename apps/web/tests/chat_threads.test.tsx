// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { components } from "../src/api/schema";
import {
  MessageThreadList,
  type ThreadContribution,
} from "../src/components/MessageThreadList";
import type {
  InspectorBriefingData,
  InspectorEvidenceItem,
  InspectorToolReceipt,
  InspectorVerdictData,
} from "../src/components/RoomInspector";
import type { RailRoomMember, RailRoomSummary } from "../src/components/RoomsRail";
import {
  RoomsWorkspaceLayout,
  type WorkspaceRoomPin,
} from "../src/components/RoomsWorkspaceLayout";
import type { CardApprovalRequestSummary } from "../src/components/ToolApprovalCard";
import type {
  CollapsedThreadSummary,
  TurnActivityData,
} from "../src/components/TurnActivityBar";

type RoomPin = components["schemas"]["RoomPin"];
type SchemaCollapsedThreadSummary = components["schemas"]["CollapsedThreadSummary"];
type SchemaRoomTurn = components["schemas"]["RoomTurn"];
type SchemaContribution = components["schemas"]["Contribution"];

// Compile-time schema parity checks against generated OpenAPI schema.d.ts
type AssertAssignable<Sub, Super> = Sub extends Super ? true : never;
const _PIN_PARITY: AssertAssignable<RoomPin, WorkspaceRoomPin> = true;
const _SUMMARY_PARITY: AssertAssignable<SchemaCollapsedThreadSummary, CollapsedThreadSummary> = true;
const _TURN_PARITY: AssertAssignable<SchemaRoomTurn, TurnActivityData> = true;
const _CONTRIBUTION_PARITY: AssertAssignable<SchemaContribution, ThreadContribution> = true;
void _PIN_PARITY;
void _SUMMARY_PARITY;
void _TURN_PARITY;
void _CONTRIBUTION_PARITY;

afterEach(() => {
  cleanup();
});

const ROOM_ID = "room_night_wire";

const ROOMS_FIXTURE: readonly RailRoomSummary[] = [
  {
    room_id: ROOM_ID,
    title: "Night Wire",
    role: "owner",
    room_role: "owner",
    room_kind: "persistent",
    room_status: "active",
  },
];

const MEMBERS_FIXTURE: readonly RailRoomMember[] = [
  {
    principal_id: "prn_you",
    kind: "human",
    display_name: "YOU",
    handle: "@owner",
    room_role: "owner",
    status: "active",
  },
  {
    principal_id: "prn_atlas",
    kind: "bot",
    display_name: "ATLAS",
    handle: "@ATLAS",
    room_role: "member",
    status: "active",
  },
  {
    principal_id: "prn_mara",
    kind: "bot",
    display_name: "MARA",
    handle: "@MARA",
    room_role: "member",
    status: "active",
  },
  {
    principal_id: "prn_vigil",
    kind: "bot",
    display_name: "VIGIL",
    handle: "@VIGIL",
    room_role: "member",
    status: "active",
  },
  {
    principal_id: "prn_quill",
    kind: "bot",
    display_name: "QUILL",
    handle: "@QUILL",
    room_role: "member",
    status: "active",
  },
  {
    principal_id: "prn_ledger",
    kind: "bot",
    display_name: "LEDGER",
    handle: "@LEDGER",
    room_role: "member",
    status: "active",
  },
];

const PARTICIPANTS_BY_ID = Object.fromEntries(
  MEMBERS_FIXTURE.map((member) => [
    member.principal_id,
    {
      principal_id: member.principal_id,
      kind: member.kind,
      display_name: member.display_name,
      ...(member.handle ? { handle: member.handle } : {}),
    },
  ]),
);

const EVIDENCE_FIXTURE: readonly InspectorEvidenceItem[] = [
  {
    evidence_id: "evd_local_positions",
    room_id: ROOM_ID,
    source_name: "LOCAL",
    source_kind: "portfolio",
    title: "Local Portfolio Positions",
    locator: "book:2026-12-22",
    excerpt: "AAPL is 22.1% of total book ($92,400), +7.1 pts over the 15% cap.",
    observation_time: "2026-12-22T21:00:00Z",
    retrieved_at: "2026-12-22T22:41:00Z",
  },
];

const BRIEFING_FIXTURE: InspectorBriefingData = {
  artifact_id: "art_brief_aapl_v1",
  title: "Hold the line on Apple — trim forty shares before the print, don't add.",
  lede: "Adding raises a position already 7.1 pts over your 15% single-name cap inside a 31.4% tech sleeve.",
  version: 1,
  status: "current",
  created_at: "2026-12-22T22:41:09Z",
  mandate_version: 1,
  contribution_ids: ["ctb_desk_prompt", "ctb_atlas_brief"],
  evidence_ids: ["evd_local_positions"],
};

const VERDICT_FIXTURE: InspectorVerdictData = {
  artifact_id: "art_verdict_aapl_v1",
  verdict: "Hold / Trim 40 sh",
  verdict_code: "trim_concentration",
  confidence_label: "CONFIDENCE HIGH",
  stance_label: "Hold / Trim 40 sh (~$9.1k)",
  move_summary: "Sell 40 AAPL → T-bill ladder",
  window_label: "Before Thu 16:00 ET close",
  dissent: [
    {
      dissent_id: "dis_vigil_1",
      contributor: PARTICIPANTS_BY_ID.prn_vigil!,
      label: "Services margin upside",
      position: "Trimming pre-print risks missing Services margin upside",
      rationale: "If FY26 Services margin guides above 76%, trimming leaves 1.4–2.1 pts behind.",
      evidence_ids: ["evd_local_positions"],
    },
  ],
};

const TOOL_RECEIPT_FIXTURE: InspectorToolReceipt = {
  tool_call_id: "tc_mara_consensus",
  run_id: "run_mara",
  turn_id: "trn_desk_aapl",
  room_id: ROOM_ID,
  bot_id: "prn_mara",
  bot_version: 1,
  tool_id: "market.consensus.read",
  tool_version: "1.0.0",
  status: "completed",
  execution_mode: "synthetic",
  canonical_args_digest: "sha256:9c41f7b2e20b",
  safe_input_summary: '{"symbol":"AAPL","period":"Q1-FY26"}',
  outcome_summary: "Consensus EPS $2.36",
  evidence_ids: ["evd_local_positions"],
  isolation: {
    backend: "synthetic",
    network_egress: "none",
    read_only_root_fs: true,
  },
  cost: {
    tokens_used: 310,
    duration_ms: 18,
    estimated_cost_micros: 0,
    currency: "USD",
  },
  post_revocation_redacted: false,
  warnings: [],
  requested_at: "2026-12-22T22:41:08Z",
  completed_at: "2026-12-22T22:41:09Z",
};

const TAX_APPROVAL_FIXTURE: CardApprovalRequestSummary = {
  approval_id: "appr_tax_lots",
  room_id: ROOM_ID,
  turn_id: "trn_vigil_direct",
  run_id: "run_vigil_direct",
  tool_call_id: "tc_tax_lots",
  requester_bot_id: "prn_vigil",
  requester_bot_version: 1,
  requester_display_name: "VIGIL",
  owner_principal_id: "prn_you",
  purpose: "Rank tax-optimal AAPL lots for a 40-share trim.",
  action_summary: "Read AAPL tax-lot acquisition dates",
  affected_resource_summary: "AAPL lot ledger (redacted account IDs)",
  safe_input_summary: '{"symbol":"AAPL","fields":["lot_date","cost_basis"]}',
  binding: {
    binding_ref: "bnd_tax_lots_1",
    tool_id: "connector.brokerage_lots.read_tax_basis",
    tool_version: "1.0.0",
    canonical_args_digest: "sha256:7f21a904bc0219ef",
    target_resource_id: "res_aapl_lots",
    acting_principal_id: "prn_you",
    disclosure_audience: { kind: "private_owner", principal_id: "prn_you" },
    destination: { kind: "local", endpoint_id: "local-sandbox" },
    policy_revision: 4,
    max_uses: 1,
    expires_at: "2099-12-22T23:00:00Z",
  },
  status: "pending",
  revision: 1,
  uses_consumed: 0,
  created_at: "2026-12-22T22:42:16Z",
  updated_at: "2026-12-22T22:42:16Z",
};

const DESK_PROMPT: ThreadContribution = {
  contribution_id: "ctb_desk_prompt",
  room_id: ROOM_ID,
  order: 1,
  author: PARTICIPANTS_BY_ID.prn_you!,
  kind: "message",
  title: "AAPL earnings check",
  summary: "Ask desk about AAPL before earnings",
  body: "@desk Should I add to AAPL ahead of Thursday's earnings, given my tech weight?",
  status: "filed",
  stance: null,
  revision: 1,
  created_at: "2026-12-22T22:41:08Z",
  evidence_ids: [],
  root_contribution_id: "ctb_desk_prompt",
  parent_contribution_id: null,
};

const MARA_DISPATCH: ThreadContribution = {
  contribution_id: "ctb_mara_1",
  room_id: ROOM_ID,
  order: 2,
  author: PARTICIPANTS_BY_ID.prn_mara!,
  kind: "dispatch",
  title: "Consensus is pricing a clean Services beat; guidance is the trap.",
  summary: "Street expects +12% Services YoY and 46.8% gross margin.",
  body: "An in-line Q2 guide compresses the multiple faster than a beat expands it.",
  status: "filed",
  stance: "supports",
  revision: 1,
  created_at: "2026-12-22T22:41:09Z",
  evidence_ids: ["evd_local_positions"],
  latency_ms: 4200,
  latency_display: "4.2s",
  root_contribution_id: "ctb_desk_prompt",
  parent_contribution_id: "ctb_desk_prompt",
  turn_id: "trn_desk_aapl",
  in_collapsed_thread: true,
  linked_tool_call_ids: ["tc_mara_consensus"],
};

const VIGIL_DESK_DISPATCH: ThreadContribution = {
  contribution_id: "ctb_vigil_1",
  room_id: ROOM_ID,
  order: 3,
  author: PARTICIPANTS_BY_ID.prn_vigil!,
  kind: "dispatch",
  title: "Concentration is the real trade; timing the print is secondary.",
  summary: "Trimming 40 shares cuts tech sleeve to 29.8%.",
  body: "A 10% rally pushes AAPL to 23.8% of total book, breaching the 15% single-name cap.",
  status: "filed",
  stance: "challenges",
  dissent: true,
  revision: 1,
  created_at: "2026-12-22T22:41:09Z",
  evidence_ids: ["evd_local_positions"],
  latency_ms: 5100,
  latency_display: "5.1s",
  root_contribution_id: "ctb_desk_prompt",
  parent_contribution_id: "ctb_desk_prompt",
  turn_id: "trn_desk_aapl",
  in_collapsed_thread: true,
};

const QUILL_DISPATCH: ThreadContribution = {
  contribution_id: "ctb_quill_1",
  room_id: ROOM_ID,
  order: 4,
  author: PARTICIPANTS_BY_ID.prn_quill!,
  kind: "dispatch",
  title: "FY25 10-K Note 11 flags higher non-USD Services revenue share.",
  summary: "42% of Services margin originates outside USD.",
  body: "Rolling hedges step down in Q3 FY26 per accession 0000320193-25-000091.",
  status: "filed",
  stance: "supports",
  revision: 1,
  created_at: "2026-12-22T22:41:10Z",
  evidence_ids: [],
  latency_ms: 6300,
  latency_display: "6.3s",
  root_contribution_id: "ctb_desk_prompt",
  parent_contribution_id: "ctb_desk_prompt",
  turn_id: "trn_desk_aapl",
  in_collapsed_thread: true,
};

const LEDGER_DISPATCH: ThreadContribution = {
  contribution_id: "ctb_ledger_1",
  room_id: ROOM_ID,
  order: 5,
  author: PARTICIPANTS_BY_ID.prn_ledger!,
  kind: "dispatch",
  title: "Vendor EPS consensus differs $0.04 from SEC-aligned baseline.",
  summary: "Finnhub reports $2.36 vs $2.32 primary adjusted baseline.",
  body: "Stock-based compensation normalization explains the $0.04 variance.",
  status: "filed",
  stance: "neutral",
  revision: 1,
  created_at: "2026-12-22T22:41:10Z",
  evidence_ids: [],
  latency_ms: 3400,
  latency_display: "3.4s",
  root_contribution_id: "ctb_desk_prompt",
  parent_contribution_id: "ctb_desk_prompt",
  turn_id: "trn_desk_aapl",
  in_collapsed_thread: true,
};

const ATLAS_BRIEF_CONTRIBUTION: ThreadContribution = {
  contribution_id: "ctb_atlas_brief",
  room_id: ROOM_ID,
  order: 6,
  author: PARTICIPANTS_BY_ID.prn_atlas!,
  kind: "synthesis",
  title: BRIEFING_FIXTURE.title,
  summary: BRIEFING_FIXTURE.lede,
  body: BRIEFING_FIXTURE.lede,
  status: "filed",
  stance: "supports",
  revision: 1,
  created_at: "2026-12-22T22:41:09Z",
  evidence_ids: ["evd_local_positions"],
  root_contribution_id: "ctb_desk_prompt",
  parent_contribution_id: "ctb_desk_prompt",
  turn_id: "trn_desk_aapl",
  pinned_in_room: true,
  linked_briefing_artifact_id: BRIEFING_FIXTURE.artifact_id,
};

const DIRECT_VIGIL_PROMPT: ThreadContribution = {
  contribution_id: "ctb_vigil_question",
  room_id: ROOM_ID,
  order: 7,
  author: PARTICIPANTS_BY_ID.prn_you!,
  kind: "message",
  title: "AAPL tax lots",
  summary: "Ask VIGIL about lowest tax-drag AAPL lots",
  body: "@VIGIL Which AAPL lots carry the lowest tax drag if I trim 40 shares tomorrow?",
  status: "filed",
  stance: null,
  revision: 1,
  created_at: "2026-12-22T22:42:14Z",
  evidence_ids: [],
  root_contribution_id: "ctb_vigil_question",
  parent_contribution_id: null,
};

const DIRECT_VIGIL_REPLY: ThreadContribution = {
  contribution_id: "ctb_vigil_direct_reply",
  room_id: ROOM_ID,
  order: 8,
  author: PARTICIPANTS_BY_ID.prn_vigil!,
  kind: "dispatch",
  title: "Tax-lot access needed for AAPL basis ranking",
  summary: "Grant one-time read access to AAPL lot acquisition dates.",
  body: "AAPL is 22.1% of your book ($92,400, +7.1 pts over cap). Grant one-time read access to lot acquisition dates so I can rank tax-optimal lots.",
  status: "filed",
  stance: "neutral",
  revision: 1,
  created_at: "2026-12-22T22:42:16Z",
  evidence_ids: ["evd_local_positions"],
  root_contribution_id: "ctb_vigil_question",
  parent_contribution_id: "ctb_vigil_question",
  in_collapsed_thread: false,
  linked_approval_ids: ["appr_tax_lots"],
};

const APPROVE_ONCE_FOLLOWUP: ThreadContribution = {
  contribution_id: "ctb_vigil_approve_followup",
  room_id: ROOM_ID,
  order: 9,
  author: PARTICIPANTS_BY_ID.prn_vigil!,
  kind: "dispatch",
  title: "AAPL tax-lot ranking complete",
  summary: "18 Jul lot minimizes realized gain.",
  body: "Lot check complete: trimming 40 sh from the 18 Jul lot ($219.80 basis) realizes ~$266.80 gain vs ~$5,140 under FIFO. One-time grant is now closed.",
  status: "filed",
  stance: "supports",
  revision: 1,
  created_at: "2026-12-22T22:42:19Z",
  evidence_ids: ["evd_local_positions"],
  root_contribution_id: "ctb_vigil_question",
  parent_contribution_id: "ctb_vigil_direct_reply",
  in_collapsed_thread: false,
};

const COMPLETED_SUMMARY: CollapsedThreadSummary = {
  turn_id: "trn_desk_aapl",
  trigger_contribution_id: "ctb_desk_prompt",
  synthesis_contribution_id: "ctb_atlas_brief",
  briefing_artifact_id: BRIEFING_FIXTURE.artifact_id,
  participant_marks: [
    { principal_id: "prn_mara", callsign: "MARA", mark: "M", dissent: false },
    { principal_id: "prn_vigil", callsign: "VIGIL", mark: "V", dissent: true },
    { principal_id: "prn_quill", callsign: "QUILL", mark: "Q", dissent: false },
    { principal_id: "prn_ledger", callsign: "LEDGER", mark: "L", dissent: false },
  ],
  reply_count: 4,
  handoff_count: 1,
  dissent_count: 1,
  wall_time_ms: 900,
  convened_display: null,
  summary_label: "4 specialist replies + 1 handoff",
  status: "complete",
  default_collapsed: true,
  dispatch_contribution_ids: [
    "ctb_mara_1",
    "ctb_vigil_1",
    "ctb_quill_1",
    "ctb_ledger_1",
  ],
};

function buildRunningDeskTurn(): TurnActivityData {
  return {
    turn_id: "trn_desk_aapl",
    room_id: ROOM_ID,
    revision: 2,
    initiator_principal_id: "prn_you",
    trigger_contribution_id: "ctb_desk_prompt",
    root_contribution_id: "ctb_desk_prompt",
    status: "running",
    input_cutoff_seq: 1,
    policy_revision: 4,
    roster_revision: 6,
    planned_bot_principal_ids: ["prn_mara", "prn_vigil", "prn_quill", "prn_ledger"],
    runs: [
      {
        run_id: "run_mara",
        turn_id: "trn_desk_aapl",
        room_id: ROOM_ID,
        bot_principal_id: "prn_mara",
        bot_display_name: "MARA",
        status: "running",
        revision: 1,
        execution_generation: 1,
        hop_depth: 0,
        input_cutoff_seq: 1,
        tool_calls_used: 1,
        tokens_used: 200,
        created_at: "2026-12-22T22:41:08Z",
      },
      {
        run_id: "run_vigil",
        turn_id: "trn_desk_aapl",
        room_id: ROOM_ID,
        bot_principal_id: "prn_vigil",
        bot_display_name: "VIGIL",
        status: "running",
        revision: 1,
        execution_generation: 1,
        hop_depth: 0,
        input_cutoff_seq: 1,
        tool_calls_used: 0,
        tokens_used: 120,
        created_at: "2026-12-22T22:41:08Z",
      },
      {
        run_id: "run_quill",
        turn_id: "trn_desk_aapl",
        room_id: ROOM_ID,
        bot_principal_id: "prn_quill",
        bot_display_name: "QUILL",
        status: "running",
        revision: 1,
        execution_generation: 1,
        hop_depth: 0,
        input_cutoff_seq: 1,
        tool_calls_used: 0,
        tokens_used: 80,
        created_at: "2026-12-22T22:41:08Z",
      },
      {
        run_id: "run_ledger",
        turn_id: "trn_desk_aapl",
        room_id: ROOM_ID,
        bot_principal_id: "prn_ledger",
        bot_display_name: "LEDGER",
        status: "queued",
        revision: 1,
        execution_generation: 1,
        queue_position: 1,
        hop_depth: 0,
        input_cutoff_seq: 1,
        tool_calls_used: 0,
        tokens_used: 0,
        created_at: "2026-12-22T22:41:08Z",
      },
    ],
    handoffs: [],
    missing_contributions: [],
    budget_usage: {
      bot_replies_used: 0,
      max_bot_replies: 5,
      max_hop_depth_used: 0,
      max_handoff_hops: 1,
      runs_used: 4,
      max_runs: 6,
      tool_calls_used: 1,
      max_tool_calls: 12,
      tokens_used: 400,
      token_budget: 24000,
      elapsed_ms: 420,
      run_timeout_seconds: 60,
    },
    created_at: "2026-12-22T22:41:08Z",
    updated_at: "2026-12-22T22:41:09Z",
    thread_summary: {
      ...COMPLETED_SUMMARY,
      reply_count: 0,
      handoff_count: 0,
      dissent_count: 0,
      wall_time_ms: null,
      summary_label: "0/4 filed · MARA, VIGIL, QUILL running",
      status: "running",
      dispatch_contribution_ids: [],
    },
  };
}

function buildCompletedDeskTurn(): TurnActivityData {
  return {
    ...buildRunningDeskTurn(),
    revision: 5,
    status: "complete",
    runs: buildRunningDeskTurn().runs.map((run) => ({
      ...run,
      status: "completed",
      queue_position: null,
    })),
    handoffs: [
      {
        handoff_id: "hof_quill_vigil",
        turn_id: "trn_desk_aapl",
        room_id: ROOM_ID,
        requester_principal_id: "prn_quill",
        target_principal_id: "prn_vigil",
        task: "Verify whether Q4 10-K Services FX sensitivity breaches the 15.0% single-name cap.",
        parent_run_id: "run_quill",
        originating_message_id: "ctb_desk_prompt",
        child_run_id: "run_vigil",
        result_contribution_id: "ctb_vigil_1",
        hop_depth: 1,
        status: "completed",
        rejection_reason: null,
        created_at: "2026-12-22T22:41:09Z",
      },
    ],
    budget_usage: {
      ...buildRunningDeskTurn().budget_usage,
      bot_replies_used: 4,
      max_hop_depth_used: 1,
      elapsed_ms: 900,
    },
    settled_at: "2026-12-22T22:41:09Z",
    wall_time_ms: 900,
    thread_summary: COMPLETED_SUMMARY,
  };
}

const BRIEF_PIN: RoomPin = {
  pin_id: "pin_brief_v1",
  room_id: ROOM_ID,
  scope: "room",
  target_kind: "artifact",
  target_id: BRIEFING_FIXTURE.artifact_id,
  target_seq: 6,
  revision: 1,
  label: "Trim 40 AAPL (v1)",
  created_by_principal_id: "prn_you",
  created_at: "2026-12-22T22:41:10Z",
  summary_pill: "PINNED · Trim 40 AAPL (v1)",
};

function setScrollMetrics(
  element: HTMLElement,
  metrics: { readonly scrollHeight: number; readonly clientHeight: number; readonly scrollTop: number },
) {
  Object.defineProperty(element, "scrollHeight", {
    configurable: true,
    value: metrics.scrollHeight,
  });
  Object.defineProperty(element, "clientHeight", {
    configurable: true,
    value: metrics.clientHeight,
  });
  element.scrollTop = metrics.scrollTop;
}

describe("Chronological chat stream & Slack-style collapsed specialist threads (T1003, D001, D004)", () => {
  it("keeps a reply to a bot visible under its thread when only the immediate parent is loaded", () => {
    const reply: ThreadContribution = {
      ...DIRECT_VIGIL_PROMPT,
      contribution_id: "ctb_follow_up",
      order: 9,
      body: "Explain the cost basis.",
      parent_contribution_id: DIRECT_VIGIL_REPLY.contribution_id,
      root_contribution_id: null,
    };
    const { container } = render(
      <MessageThreadList
        contributions={[DIRECT_VIGIL_PROMPT, DIRECT_VIGIL_REPLY, reply]}
        turns={[]}
        participantsById={PARTICIPANTS_BY_ID}
      />,
    );
    const group = container.querySelector("[data-thread-root]")!;
    expect(Array.from(group.querySelectorAll("article"), (row) => row.dataset.contributionId))
      .toEqual([DIRECT_VIGIL_PROMPT.contribution_id, DIRECT_VIGIL_REPLY.contribution_id, reply.contribution_id]);
    expect(screen.getByText(reply.body).closest("article")?.dataset.replyLevel).toBe("1");
  });

  it.each(["desktop", "mobile"] as const)("keeps scripted authorship visible in a live workspace on %s", viewport => {
    const title = "Demo · Morning brief";
    const dispatch: ThreadContribution = {
      contribution_id: "ctb_example", room_id: ROOM_ID, order: 1, author: PARTICIPANTS_BY_ID.prn_mara!,
      kind: "dispatch", title: "Demo · First read", summary: "", body: "Sample price movement",
      status: "filed", revision: 1, created_at: "2026-12-22T22:41:09Z", evidence_ids: [],
    };
    const summary: ThreadContribution = {
      ...dispatch, contribution_id: "ctb_summary", order: 2, author: PARTICIPANTS_BY_ID.prn_atlas!,
      kind: "synthesis", title: "Demo · Desk brief", body: "Sample conclusion",
    };
    render(<RoomsWorkspaceLayout
      rooms={[{ ...ROOMS_FIXTURE[0]!, title, room_kind: "temporary" }]}
      activeRoomId={ROOM_ID} activeRoomTitle={title} activeRoomProfile="general" activeRoomMode="live"
      members={MEMBERS_FIXTURE} evidence={[]} contributions={[dispatch, summary]} viewportMode={viewport} onSelectRoom={vi.fn()}
    />);
    expect(screen.getByText("Live")).toBeTruthy();
    expect(screen.getAllByText(title).length).toBeGreaterThan(0);
    for (const item of [dispatch, summary]) {
      const article = screen.getByText(item.body).closest("article")!;
      expect(within(article).getByRole("heading", { name: item.title })).toBeTruthy();
      expect(within(article).queryByText(/live research|execution completed/i)).toBeNull();
    }
  });

  it("keeps @desk turns collapsed by default while running (live per-bot progress) and after completing (server parallel wall_time_ms & dissent badge)", () => {
    const runningTurn = buildRunningDeskTurn();
    const { rerender } = render(
      <MessageThreadList
        contributions={[DESK_PROMPT]}
        turns={[runningTurn]}
        participantsById={PARTICIPANTS_BY_ID}
      />,
    );

    const toggleBtn = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("false");
    expect(toggleBtn.textContent).toContain("3/4 running · MARA, VIGIL, QUILL");
    expect(toggleBtn.textContent).toContain("VIEW THREAD ▸");
    expect(screen.queryByTestId("thread-panel-trn_desk_aapl")).toBeNull();

    // Update turn to completed with server CollapsedThreadSummary (wall_time_ms: 900 -> 0.9s, never summing 19.0s of individual runs!)
    const completedTurn = buildCompletedDeskTurn();
    rerender(
      <MessageThreadList
        contributions={[
          DESK_PROMPT,
          MARA_DISPATCH,
          VIGIL_DESK_DISPATCH,
          QUILL_DISPATCH,
          LEDGER_DISPATCH,
          ATLAS_BRIEF_CONTRIBUTION,
        ]}
        turns={[completedTurn]}
        participantsById={PARTICIPANTS_BY_ID}
        briefingsById={{ [BRIEFING_FIXTURE.artifact_id]: BRIEFING_FIXTURE }}
        defaultVerdict={VERDICT_FIXTURE}
      />,
    );

    // Still collapsed by default after completion (D001)
    const settledToggle = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(settledToggle.getAttribute("aria-expanded")).toBe("false");
    expect(settledToggle.textContent).toContain("4 specialist replies + 1 handoff");
    expect(settledToggle.textContent).toContain("Convened in 0.9s");
    expect(settledToggle.textContent).not.toContain("19.0s");
    expect(settledToggle.textContent).toContain("1 dissent");
    expect(settledToggle.textContent).toContain("VIEW THREAD ▸");
    expect(screen.queryByTestId("thread-panel-trn_desk_aapl")).toBeNull();

    // Tucked specialist dispatches stay hidden until expanded, while inline ATLAS Brief renders in main chat
    expect(screen.queryByText(/Consensus is pricing a clean Services beat/i)).toBeNull();
    expect(
      screen.getByText(/Hold the line on Apple — trim forty shares before the print/i),
    ).toBeTruthy();
  });

  it("expands on manual VIEW THREAD click and preserves expanded state across subsequent live turn and completion updates (D001)", () => {
    const runningTurn = buildRunningDeskTurn();
    const { rerender } = render(
      <MessageThreadList
        contributions={[DESK_PROMPT, MARA_DISPATCH]}
        turns={[runningTurn]}
        participantsById={PARTICIPANTS_BY_ID}
        toolReceiptsById={{ [TOOL_RECEIPT_FIXTURE.tool_call_id]: TOOL_RECEIPT_FIXTURE }}
      />,
    );

    const toggleBtn = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("false");

    // User manually expands thread while turn is still running
    fireEvent.click(toggleBtn);
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("true");
    expect(toggleBtn.textContent).toContain("HIDE THREAD ▾");
    expect(screen.getByTestId("thread-panel-trn_desk_aapl")).toBeTruthy();

    // Intermediate live update: 1 filed, VIGIL awaiting approval
    const midRunTurn: TurnActivityData = {
      ...runningTurn,
      status: "awaiting_approval",
      runs: runningTurn.runs.map((run) =>
        run.run_id === "run_mara"
          ? { ...run, status: "completed" }
          : run.run_id === "run_vigil"
            ? { ...run, status: "awaiting_approval" }
            : run,
      ),
    };
    rerender(
      <MessageThreadList
        contributions={[DESK_PROMPT, MARA_DISPATCH]}
        turns={[midRunTurn]}
        participantsById={PARTICIPANTS_BY_ID}
        toolReceiptsById={{ [TOOL_RECEIPT_FIXTURE.tool_call_id]: TOOL_RECEIPT_FIXTURE }}
      />,
    );

    expect(screen.getByTestId("thread-toggle-trn_desk_aapl").getAttribute("aria-expanded")).toBe(
      "true",
    );
    expect(screen.getByTestId("thread-toggle-trn_desk_aapl").textContent).toContain(
      "1/4 filed · QUILL running · VIGIL awaiting approval",
    );

    // Final completion arrives with default_collapsed: true — manual expand MUST be preserved!
    const completedTurn = buildCompletedDeskTurn();
    rerender(
      <MessageThreadList
        contributions={[
          DESK_PROMPT,
          MARA_DISPATCH,
          VIGIL_DESK_DISPATCH,
          QUILL_DISPATCH,
          LEDGER_DISPATCH,
          ATLAS_BRIEF_CONTRIBUTION,
        ]}
        turns={[completedTurn]}
        participantsById={PARTICIPANTS_BY_ID}
        briefingsById={{ [BRIEFING_FIXTURE.artifact_id]: BRIEFING_FIXTURE }}
        defaultVerdict={VERDICT_FIXTURE}
        toolReceiptsById={{ [TOOL_RECEIPT_FIXTURE.tool_call_id]: TOOL_RECEIPT_FIXTURE }}
      />,
    );

    const finalToggle = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(finalToggle.getAttribute("aria-expanded")).toBe("true");
    expect(finalToggle.textContent).toContain("HIDE THREAD ▾");

    const panel = screen.getByTestId("thread-panel-trn_desk_aapl");
    expect(within(panel).getByText(/Consensus is pricing a clean Services beat/i)).toBeTruthy();
    expect(within(panel).getByText(/HANDOFF · DEPTH 1\/1/i)).toBeTruthy();
    expect(within(panel).getByText(/QUILL → VIGIL/)).toBeTruthy();
    expect(within(panel).getByText(/Concentration is the real trade/i)).toBeTruthy();

    // Expandable receipt inside specialist thread renders exact 0.00 USD without fabricating "(local)"
    const receiptBtn = within(panel).getByRole("button", { name: /market\.consensus\.read/i });
    expect(receiptBtn.textContent).toContain("0.00 USD");
    expect(receiptBtn.textContent).not.toMatch(/\(local\)/i);
    fireEvent.click(receiptBtn);
    expect(within(panel).getByText(/synthetic · none · read-only root/i)).toBeTruthy();

    // Manual collapse via HIDE THREAD ▾ closes it cleanly
    fireEvent.click(finalToggle);
    expect(finalToggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("thread-panel-trn_desk_aapl")).toBeNull();
  });

  it("renders direct 1-on-1 @VIGIL replies and approval cards inline in main chat (not buried in a collapsed @desk thread)", () => {
    const completedTurn = buildCompletedDeskTurn();

    render(
      <MessageThreadList
        contributions={[
          DESK_PROMPT,
          MARA_DISPATCH,
          VIGIL_DESK_DISPATCH,
          QUILL_DISPATCH,
          LEDGER_DISPATCH,
          ATLAS_BRIEF_CONTRIBUTION,
          DIRECT_VIGIL_PROMPT,
          DIRECT_VIGIL_REPLY,
        ]}
        turns={[completedTurn]}
        participantsById={PARTICIPANTS_BY_ID}
        briefingsById={{ [BRIEFING_FIXTURE.artifact_id]: BRIEFING_FIXTURE }}
        defaultVerdict={VERDICT_FIXTURE}
        approvalsById={{ [TAX_APPROVAL_FIXTURE.approval_id]: TAX_APPROVAL_FIXTURE }}
        roomTitle="Night Wire"
      />,
    );

    // @desk thread stays collapsed, so its specialist dispatches are not in main chat
    expect(screen.getByTestId("thread-toggle-trn_desk_aapl").getAttribute("aria-expanded")).toBe(
      "false",
    );
    expect(screen.queryByText(/Consensus is pricing a clean Services beat/i)).toBeNull();

    // Direct 1-on-1 @VIGIL question, reply, and approval card render directly inline in main chat
    expect(screen.getByText(/Which AAPL lots carry the lowest tax drag/i)).toBeTruthy();
    const vigilReplyEl = document.querySelector(
      '[data-contribution-id="ctb_vigil_direct_reply"]',
    ) as HTMLElement;
    expect(vigilReplyEl).not.toBeNull();
    expect(vigilReplyEl.getAttribute("data-in-collapsed-thread")).toBe("false");
    expect(within(vigilReplyEl).getByText(/Tax-lot access needed for AAPL basis ranking/i)).toBeTruthy();
    expect(within(vigilReplyEl).getByRole("button", { name: /Approve once/i })).toBeTruthy();
  });

  it("preserves scroll position and shows '↓ New reply' pill when scrolled > 120px above bottom on APPROVE ONCE follow-up, and jumps/clears on click (D004)", () => {
    const baseContributions: readonly ThreadContribution[] = [
      DESK_PROMPT,
      MARA_DISPATCH,
      VIGIL_DESK_DISPATCH,
      QUILL_DISPATCH,
      LEDGER_DISPATCH,
      ATLAS_BRIEF_CONTRIBUTION,
      DIRECT_VIGIL_PROMPT,
      DIRECT_VIGIL_REPLY,
    ];
    const completedTurn = buildCompletedDeskTurn();

    const { rerender } = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={baseContributions}
        turns={[completedTurn]}
        briefing={BRIEFING_FIXTURE}
        verdict={VERDICT_FIXTURE}
        pins={[BRIEF_PIN]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    const wireScroll = screen.getByTestId("rooms-wire-scroll");
    // Simulate user scrolled 400px above bottom (> 120px threshold): 1200 - 400 - 400 = 400px
    setScrollMetrics(wireScroll, { scrollHeight: 1200, clientHeight: 400, scrollTop: 400 });
    fireEvent.scroll(wireScroll);
    expect(screen.queryByTestId("new-reply-jump-pill")).toBeNull();

    // APPROVE ONCE follow-up arrives while user is scrolled up > 120px
    setScrollMetrics(wireScroll, { scrollHeight: 1380, clientHeight: 400, scrollTop: 400 });
    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[...baseContributions, APPROVE_ONCE_FOLLOWUP]}
        turns={[completedTurn]}
        briefing={BRIEFING_FIXTURE}
        verdict={VERDICT_FIXTURE}
        pins={[BRIEF_PIN]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    // Scroll position preserved untouched and accessible "↓ New reply" button rendered
    expect(wireScroll.scrollTop).toBe(400);
    const pill = screen.getByRole("button", { name: "New reply, jump to latest" }) as HTMLButtonElement;
    expect(pill.type).toBe("button");
    expect(pill.textContent).toBe("↓ New reply");

    // Clicking the pill jumps smoothly to bottom and clears the pill
    const scrollToSpy = vi.fn((options?: ScrollToOptions) => {
      if (options && typeof options.top === "number") {
        wireScroll.scrollTop = options.top;
      }
    });
    wireScroll.scrollTo = scrollToSpy as unknown as typeof wireScroll.scrollTo;

    fireEvent.click(pill);
    expect(scrollToSpy).toHaveBeenCalledWith({ top: 980, behavior: "smooth" });
    expect(wireScroll.scrollTop).toBe(980);
    expect(screen.queryByTestId("new-reply-jump-pill")).toBeNull();
  });

  it("auto-scrolls smoothly without showing '↓ New reply' when within <= 120px of bottom on APPROVE ONCE follow-up (D004)", () => {
    const baseContributions: readonly ThreadContribution[] = [
      DESK_PROMPT,
      ATLAS_BRIEF_CONTRIBUTION,
      DIRECT_VIGIL_PROMPT,
      DIRECT_VIGIL_REPLY,
    ];
    const completedTurn = buildCompletedDeskTurn();

    const { rerender } = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={baseContributions}
        turns={[completedTurn]}
        briefing={BRIEFING_FIXTURE}
        verdict={VERDICT_FIXTURE}
        pins={[BRIEF_PIN]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    const wireScroll = screen.getByTestId("rooms-wire-scroll");
    // Distance from bottom = 1200 - 720 - 400 = 80px (<= 120px threshold)
    expect(1200 - 720 - 400).toBeLessThanOrEqual(120);
    setScrollMetrics(wireScroll, { scrollHeight: 1200, clientHeight: 400, scrollTop: 720 });
    fireEvent.scroll(wireScroll);

    const scrollToSpy = vi.fn((options?: ScrollToOptions) => {
      if (options && typeof options.top === "number") {
        wireScroll.scrollTop = options.top;
      }
    });
    wireScroll.scrollTo = scrollToSpy as unknown as typeof wireScroll.scrollTo;

    // Container grows as APPROVE ONCE follow-up renders
    setScrollMetrics(wireScroll, { scrollHeight: 1360, clientHeight: 400, scrollTop: 720 });
    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[...baseContributions, APPROVE_ONCE_FOLLOWUP]}
        turns={[completedTurn]}
        briefing={BRIEFING_FIXTURE}
        verdict={VERDICT_FIXTURE}
        pins={[BRIEF_PIN]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    expect(scrollToSpy).toHaveBeenCalledWith({ top: 960, behavior: "smooth" });
    expect(wireScroll.scrollTop).toBe(960);
    expect(screen.queryByTestId("new-reply-jump-pill")).toBeNull();
  });

  it("renders inline ATLAS Brief without duplicating top synthesis card and navigates/focuses smoothly on PINNED pill click", () => {
    const completedTurn = buildCompletedDeskTurn();

    render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[
          DESK_PROMPT,
          MARA_DISPATCH,
          VIGIL_DESK_DISPATCH,
          QUILL_DISPATCH,
          LEDGER_DISPATCH,
          ATLAS_BRIEF_CONTRIBUTION,
          DIRECT_VIGIL_PROMPT,
          DIRECT_VIGIL_REPLY,
        ]}
        turns={[completedTurn]}
        briefing={BRIEFING_FIXTURE}
        verdict={VERDICT_FIXTURE}
        pins={[BRIEF_PIN]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    // Inline Brief renders inside the chat stream and does NOT duplicate the legacy top synthesis banner
    expect(screen.queryByTestId("workspace-synthesis-lede")).toBeNull();
    const inlineBriefEl = document.querySelector(
      `[data-briefing-artifact-id="${BRIEFING_FIXTURE.artifact_id}"]`,
    ) as HTMLElement;
    expect(inlineBriefEl).not.toBeNull();
    expect(inlineBriefEl.getAttribute("data-row-kind")).toBe("brief-artifact");

    const scrollIntoViewSpy = vi.fn();
    inlineBriefEl.scrollIntoView = scrollIntoViewSpy;

    const pinnedPill = screen.getByTestId("pinned-jump-pill");
    expect(pinnedPill.textContent).toBe("PINNED · Trim 40 AAPL (v1)");

    fireEvent.click(pinnedPill);
    expect(scrollIntoViewSpy).toHaveBeenCalledWith({ behavior: "smooth", block: "center" });
    expect(document.activeElement).toBe(inlineBriefEl);
    expect(inlineBriefEl.getAttribute("data-highlighted")).toBe("true");
  });

  it("clears '↓ New reply' when scrolling back within <= 120px and ignores tucked specialist dispatches while collapsed (D004)", () => {
    const runningTurn = buildRunningDeskTurn();
    const { rerender } = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[DESK_PROMPT, DIRECT_VIGIL_PROMPT, DIRECT_VIGIL_REPLY]}
        turns={[runningTurn]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    const wireScroll = screen.getByTestId("rooms-wire-scroll");
    setScrollMetrics(wireScroll, { scrollHeight: 1200, clientHeight: 400, scrollTop: 300 });
    fireEvent.scroll(wireScroll);

    // Tucked specialist dispatch arrives inside collapsed @desk thread -> no main-stream "↓ New reply" pill
    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[DESK_PROMPT, MARA_DISPATCH, DIRECT_VIGIL_PROMPT, DIRECT_VIGIL_REPLY]}
        turns={[runningTurn]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );
    expect(screen.queryByTestId("new-reply-jump-pill")).toBeNull();
    expect(wireScroll.scrollTop).toBe(300);

    // Main-stream APPROVE ONCE follow-up arrives -> shows "↓ New reply" pill
    setScrollMetrics(wireScroll, { scrollHeight: 1360, clientHeight: 400, scrollTop: 300 });
    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[
          DESK_PROMPT,
          MARA_DISPATCH,
          DIRECT_VIGIL_PROMPT,
          DIRECT_VIGIL_REPLY,
          APPROVE_ONCE_FOLLOWUP,
        ]}
        turns={[runningTurn]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );
    expect(screen.getByTestId("new-reply-jump-pill")).toBeTruthy();

    // User manually scrolls back within <= 120px of bottom (1360 - 880 - 400 = 80px) -> pill clears
    setScrollMetrics(wireScroll, { scrollHeight: 1360, clientHeight: 400, scrollTop: 880 });
    fireEvent.scroll(wireScroll);
    expect(screen.queryByTestId("new-reply-jump-pill")).toBeNull();
  });

  it("navigates and focuses a contribution-targeted PINNED pill cleanly", () => {
    const contributionPin: RoomPin = {
      ...BRIEF_PIN,
      pin_id: "pin_vigil_reply",
      target_kind: "contribution",
      target_id: DIRECT_VIGIL_REPLY.contribution_id,
      target_seq: DIRECT_VIGIL_REPLY.order,
      summary_pill: "PINNED · AAPL tax-lot request",
    };

    render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[DIRECT_VIGIL_PROMPT, DIRECT_VIGIL_REPLY]}
        pins={[contributionPin]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    const targetEl = document.querySelector(
      `[data-contribution-id="${DIRECT_VIGIL_REPLY.contribution_id}"]`,
    ) as HTMLElement;
    const scrollIntoViewSpy = vi.fn();
    targetEl.scrollIntoView = scrollIntoViewSpy;

    const pill = screen.getByTestId("pinned-jump-pill");
    expect(pill.textContent).toBe("PINNED · AAPL tax-lot request");
    fireEvent.click(pill);

    expect(scrollIntoViewSpy).toHaveBeenCalledWith({ behavior: "smooth", block: "center" });
    expect(document.activeElement).toBe(targetEl);
    expect(targetEl.getAttribute("data-highlighted")).toBe("true");
  });

  it("does not hijack ArrowUp/ArrowDown when typing inside an inline approval note textarea (F01)", () => {
    render(
      <MessageThreadList
        contributions={[DIRECT_VIGIL_PROMPT, DIRECT_VIGIL_REPLY]}
        participantsById={PARTICIPANTS_BY_ID}
        approvalsById={{ [TAX_APPROVAL_FIXTURE.approval_id]: TAX_APPROVAL_FIXTURE }}
        onDecideApproval={vi.fn()}
        roomTitle="Night Wire"
      />,
    );

    const noteTextarea = screen.getByLabelText(/Decision note/i) as HTMLTextAreaElement;
    noteTextarea.focus();
    expect(document.activeElement).toBe(noteTextarea);

    fireEvent.keyDown(noteTextarea, { key: "ArrowUp" });
    expect(document.activeElement).toBe(noteTextarea);

    fireEvent.keyDown(noteTextarea, { key: "ArrowDown" });
    expect(document.activeElement).toBe(noteTextarea);
  });

  it("formats exact receipt micros without lossy rounding or fabricated currency and surfaces safety disclosures (F02, F03)", () => {
    const subCentReceipt: InspectorToolReceipt = {
      ...TOOL_RECEIPT_FIXTURE,
      tool_call_id: "tc_subcent_disclosed",
      tool_id: "connector.sec_edgar.fetch_filing",
      cost: {
        tokens_used: 420,
        duration_ms: 42,
        estimated_cost_micros: 1500,
        currency: "USD",
      },
      post_revocation_redacted: true,
      isolation: {
        backend: "docker",
        network_egress: "brokered_allowlist",
        read_only_root_fs: true,
        limit_exceeded: "max_output_bytes",
      },
      warnings: ["Truncated payload to 64 KB", "Cached fallback header"],
      outcome_summary: "Returned redacted filing summary",
    };

    const blankCurrencyReceipt: InspectorToolReceipt = {
      ...TOOL_RECEIPT_FIXTURE,
      tool_call_id: "tc_blank_currency",
      tool_id: "local.calc.weight",
      cost: {
        tokens_used: 0,
        duration_ms: 5,
        estimated_cost_micros: 1500,
        currency: "",
      },
    };

    const replyWithReceipts: ThreadContribution = {
      ...DIRECT_VIGIL_REPLY,
      linked_approval_ids: [],
      linked_tool_call_ids: ["tc_subcent_disclosed", "tc_blank_currency"],
    };

    render(
      <MessageThreadList
        contributions={[DIRECT_VIGIL_PROMPT, replyWithReceipts]}
        participantsById={PARTICIPANTS_BY_ID}
        toolReceiptsById={{
          [subCentReceipt.tool_call_id]: subCentReceipt,
          [blankCurrencyReceipt.tool_call_id]: blankCurrencyReceipt,
        }}
      />,
    );

    const subCentEl = document.querySelector(
      '[data-inline-receipt-id="tc_subcent_disclosed"]',
    ) as HTMLElement;
    expect(subCentEl.textContent).toContain("0.0015 USD");
    expect(subCentEl.textContent).not.toMatch(/\(local\)/i);
    expect(subCentEl.textContent).toContain("Details redacted after evidence revocation");
    expect(subCentEl.textContent).toContain("Limit exceeded: max_output_bytes");
    expect(subCentEl.textContent).toContain("2 warnings");

    fireEvent.click(within(subCentEl).getByRole("button"));
    expect(within(subCentEl).getByText(/Returned redacted filing summary/)).toBeTruthy();
    expect(within(subCentEl).getByText(/Truncated payload to 64 KB · Cached fallback header/)).toBeTruthy();
    expect(within(subCentEl).getByText(/limit exceeded: max_output_bytes/)).toBeTruthy();

    const blankCurEl = document.querySelector(
      '[data-inline-receipt-id="tc_blank_currency"]',
    ) as HTMLElement;
    expect(blankCurEl.textContent).toContain("0.0015");
    expect(blankCurEl.textContent).not.toContain("USD");
  });

  it("prevents display filter from promoting hidden tucked handoffs, filters standalone handoffs, and keeps turn synthesis root visible (F04, F10)", () => {
    const attachedHandoff = {
      handoff_id: "hof_attached_to_mara",
      turn_id: "trn_desk_aapl",
      room_id: ROOM_ID,
      requester_principal_id: "prn_mara",
      target_principal_id: "prn_quill",
      task: "Cross-check Services margin footnote.",
      parent_run_id: "run_mara",
      originating_message_id: "ctb_desk_prompt",
      child_run_id: "run_quill",
      result_contribution_id: "ctb_quill_1",
      hop_depth: 1,
      status: "completed" as const,
      rejection_reason: null,
      created_at: "2026-12-22T22:41:09Z",
    };

    const unrelatedStandaloneHandoff = {
      handoff_id: "hof_quill_ledger",
      turn_id: "trn_desk_aapl",
      room_id: ROOM_ID,
      requester_principal_id: "prn_quill",
      target_principal_id: "prn_ledger",
      task: "Verify EPS variance.",
      parent_run_id: "run_quill",
      originating_message_id: "ctb_desk_prompt",
      child_run_id: "run_ledger",
      result_contribution_id: "ctb_ledger_1",
      hop_depth: 1,
      status: "completed" as const,
      rejection_reason: null,
      created_at: "2026-12-22T22:41:10Z",
    };

    const maraWithAttachedHandoff: ThreadContribution = {
      ...MARA_DISPATCH,
      handoff: attachedHandoff,
    };

    const turnWithBothHandoffs: TurnActivityData = {
      ...buildCompletedDeskTurn(),
      handoffs: [
        ...buildCompletedDeskTurn().handoffs,
        attachedHandoff,
        unrelatedStandaloneHandoff,
      ],
    };

    render(
      <MessageThreadList
        contributions={[
          DESK_PROMPT,
          maraWithAttachedHandoff,
          VIGIL_DESK_DISPATCH,
          QUILL_DISPATCH,
          LEDGER_DISPATCH,
          ATLAS_BRIEF_CONTRIBUTION,
        ]}
        turns={[turnWithBothHandoffs]}
        participantsById={PARTICIPANTS_BY_ID}
        briefingsById={{ [BRIEFING_FIXTURE.artifact_id]: BRIEFING_FIXTURE }}
        defaultVerdict={VERDICT_FIXTURE}
        filterPrincipalIds={["prn_vigil"]}
      />,
    );

    // F10: ATLAS synthesis/Brief root card stays visible because VIGIL participated in trn_desk_aapl
    expect(
      screen.getByText(/Hold the line on Apple — trim forty shares before the print/i),
    ).toBeTruthy();

    // F04: Filtered summary reflects visible VIGIL counts (1 reply + 1 handoff), not unfiltered 4 replies
    const toggleBtn = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(toggleBtn.textContent).toContain("1 specialist reply + 1 handoff");
    expect(toggleBtn.textContent).not.toContain("4 specialist replies");
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("true");
    const panel = screen.getByTestId("thread-panel-trn_desk_aapl");
    expect(within(panel).getByText(/Concentration is the real trade/i)).toBeTruthy();
    expect(panel.querySelector('[data-handoff-id="hof_quill_vigil"]')).not.toBeNull();
    // Hidden MARA's attached handoff and unrelated QUILL->LEDGER handoff are NOT rendered
    expect(panel.querySelector('[data-handoff-id="hof_attached_to_mara"]')).toBeNull();
    expect(panel.querySelector('[data-handoff-id="hof_quill_ledger"]')).toBeNull();
  });

  it("auto-expands collapsed specialist thread when jumping to a tucked contribution via PINNED pill (F07)", () => {
    const tuckedPin: RoomPin = {
      ...BRIEF_PIN,
      pin_id: "pin_tucked_vigil",
      target_kind: "contribution",
      target_id: VIGIL_DESK_DISPATCH.contribution_id,
      target_seq: VIGIL_DESK_DISPATCH.order,
      summary_pill: "PINNED · VIGIL dissent",
    };

    render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[
          DESK_PROMPT,
          MARA_DISPATCH,
          VIGIL_DESK_DISPATCH,
          QUILL_DISPATCH,
          LEDGER_DISPATCH,
          ATLAS_BRIEF_CONTRIBUTION,
        ]}
        turns={[buildCompletedDeskTurn()]}
        briefing={BRIEFING_FIXTURE}
        verdict={VERDICT_FIXTURE}
        pins={[tuckedPin]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    const toggleBtn = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("false");

    fireEvent.click(screen.getByTestId("pinned-jump-pill"));

    expect(toggleBtn.getAttribute("aria-expanded")).toBe("true");
    const tuckedEl = document.querySelector(
      `[data-contribution-id="${VIGIL_DESK_DISPATCH.contribution_id}"]`,
    ) as HTMLElement;
    expect(tuckedEl).not.toBeNull();
    expect(document.activeElement).toBe(tuckedEl);
  });

  it("does not apply defaultVerdict to historical superseded Brief cards without explicit verdict mapping (F08)", () => {
    const historicalBrief: InspectorBriefingData = {
      ...BRIEFING_FIXTURE,
      artifact_id: "art_brief_aapl_v0",
      title: "Historical prior brief (v0)",
      lede: "Earlier stance before mandate update.",
      version: 0,
      status: "superseded",
    };

    const historicalBriefContrib: ThreadContribution = {
      ...ATLAS_BRIEF_CONTRIBUTION,
      contribution_id: "ctb_atlas_brief_v0",
      order: 2,
      linked_briefing_artifact_id: historicalBrief.artifact_id,
    };

    render(
      <MessageThreadList
        contributions={[historicalBriefContrib, ATLAS_BRIEF_CONTRIBUTION]}
        participantsById={PARTICIPANTS_BY_ID}
        briefingsById={{
          [historicalBrief.artifact_id]: historicalBrief,
          [BRIEFING_FIXTURE.artifact_id]: BRIEFING_FIXTURE,
        }}
        defaultVerdict={VERDICT_FIXTURE}
      />,
    );

    const historicalEl = document.querySelector(
      `[data-briefing-artifact-id="${historicalBrief.artifact_id}"]`,
    ) as HTMLElement;
    const currentEl = document.querySelector(
      `[data-briefing-artifact-id="${BRIEFING_FIXTURE.artifact_id}"]`,
    ) as HTMLElement;

    expect(within(historicalEl).queryByTestId(`inline-brief-verdict-${historicalBrief.artifact_id}`)).toBeNull();
    expect(within(currentEl).getByTestId(`inline-brief-verdict-${BRIEFING_FIXTURE.artifact_id}`)).toBeTruthy();
  });

  it.each(["direct", "specialist"])("distinguishes two %s requests to the same bot in one second", (kind) => {
    const turn = buildRunningDeskTurn();
    const messages = [1, 2].map(order => ({
      ...DESK_PROMPT,
      contribution_id: `ctb_question_${order}`,
      root_contribution_id: `ctb_question_${order}`,
      order,
      body: kind === "direct" ? "@mara Check the source." : DESK_PROMPT.body,
    }));
    const turns = messages.map(message => ({
      ...turn,
      turn_id: `trn_question_${message.order}`,
      created_at: "2026-12-22T22:41:15Z",
      trigger_contribution_id: message.contribution_id,
      root_contribution_id: message.contribution_id,
      planned_bot_principal_ids: ["prn_mara"],
      runs: [{ ...turn.runs[0]!, run_id: `run_question_${message.order}`, turn_id: `trn_question_${message.order}` }],
      thread_summary: undefined,
    }));
    const onCancelTurn = vi.fn();
    const { rerender } = render(<MessageThreadList contributions={messages} turns={[...turns].reverse()}
      onCancelTurn={onCancelTurn} participantsById={PARTICIPANTS_BY_ID} />);
    const actions = screen.getAllByRole("button", { name: /^(Stop MARA|Cancel request)/ });
    expect(actions).toHaveLength(2);
    expect(actions[0]?.getAttribute("aria-label")).toContain("request 1");
    expect(actions[1]?.getAttribute("aria-label")).toContain("request 2 from YOU at 22:41:08 UTC");
    fireEvent.click(actions[1]!);
    expect(onCancelTurn).toHaveBeenCalledExactlyOnceWith("trn_question_2");

    // A request before this participant's history boundary must not affect numbering.
    rerender(<MessageThreadList contributions={messages} turns={turns} historyVisibleFromSeq={2}
      onCancelTurn={onCancelTurn} participantsById={PARTICIPANTS_BY_ID} />);
    expect(screen.getByRole("button", { name: /^(Stop MARA|Cancel request)/ }).getAttribute("aria-label"))
      .not.toMatch(/request [0-9]/);
  });

  it("distinguishes matching UTC clock times on different days without numbering unrelated requests", () => {
    const tomorrow = {
      ...DESK_PROMPT, order: DESK_PROMPT.order + 1, contribution_id: "ctb_tomorrow",
      root_contribution_id: "ctb_tomorrow", created_at: "2026-12-24T00:41:08+02:00",
    };
    const turn = buildRunningDeskTurn();
    const nextTurn = {
      ...turn, turn_id: "trn_tomorrow", trigger_contribution_id: tomorrow.contribution_id,
      root_contribution_id: tomorrow.contribution_id,
    };
    render(<MessageThreadList contributions={[DESK_PROMPT, tomorrow]} turns={[turn, nextTurn]}
      onCancelTurn={vi.fn()} participantsById={PARTICIPANTS_BY_ID} />);
    for (const day of ["2026-12-22", "2026-12-23"]) {
      expect(screen.getByRole("button", { name: `Cancel request from YOU at 22:41:08 UTC on ${day}` })).toBeTruthy();
    }
  });

  it("numbers responses to one prompt separately from the request and stops the selected response", () => {
    const turn = buildRunningDeskTurn();
    const onCancelTurn = vi.fn();
    render(<MessageThreadList contributions={[DESK_PROMPT]} turns={[turn, { ...turn, turn_id: "trn_other" }]}
      onCancelTurn={onCancelTurn} participantsById={PARTICIPANTS_BY_ID} />);
    const request = "Cancel request from YOU at 22:41:08 UTC";
    expect(screen.getByRole("button", { name: `${request}, response 1` })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: `${request}, response 2` }));
    expect(onCancelTurn).toHaveBeenCalledExactlyOnceWith("trn_other");
  });

  it("honors server default_collapsed=false while preserving manual collapse and clean ARIA attributes (F09, F13)", () => {
    const expandedByDefaultTurn: TurnActivityData = {
      ...buildCompletedDeskTurn(),
      thread_summary: {
        ...COMPLETED_SUMMARY,
        default_collapsed: false,
      },
    };

    const { rerender } = render(
      <MessageThreadList
        contributions={[DESK_PROMPT, MARA_DISPATCH, VIGIL_DESK_DISPATCH]}
        turns={[expandedByDefaultTurn]}
        participantsById={PARTICIPANTS_BY_ID}
      />,
    );

    const toggleBtn = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("true");
    const panel = screen.getByTestId("thread-panel-trn_desk_aapl");
    expect(toggleBtn.getAttribute("aria-controls")).toBe(panel.id);
    const request = "request from YOU at 22:41:08 UTC";
    expect(panel.getAttribute("aria-label")).toBe(`Specialist replies to ${request}`);

    // Manual collapse must remove dangling aria-controls and persist across updates
    fireEvent.click(toggleBtn);
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("false");
    expect(toggleBtn.getAttribute("aria-controls")).toBeNull();

    rerender(
      <MessageThreadList
        contributions={[DESK_PROMPT, MARA_DISPATCH, VIGIL_DESK_DISPATCH, QUILL_DISPATCH]}
        turns={[{ ...expandedByDefaultTurn, revision: 6 }]}
        participantsById={PARTICIPANTS_BY_ID}
      />,
    );
    expect(screen.getByTestId("thread-toggle-trn_desk_aapl").getAttribute("aria-expanded")).toBe(
      "false",
    );

    // Running turn places aria-live="polite" outside the toggle button (F13)
    const runningTurn = buildRunningDeskTurn();
    rerender(
      <MessageThreadList
        contributions={[DESK_PROMPT]}
        turns={[runningTurn]}
        participantsById={PARTICIPANTS_BY_ID}
        onCancelTurn={vi.fn()}
      />,
    );
    const runningBtn = screen.getByTestId("thread-toggle-trn_desk_aapl");
    expect(runningBtn.querySelector("[aria-live]")).toBeNull();
    const liveRegion = document.querySelector('[data-thread-live-region="trn_desk_aapl"]');
    expect(liveRegion?.getAttribute("aria-live")).toBe("polite");
    expect(liveRegion?.textContent).toContain(`Specialist thread for ${request}`);
    expect(liveRegion?.textContent).not.toContain(runningTurn.turn_id);
    expect(screen.getByRole("region", { name: `Specialist thread for ${request} (Running)` })).toBeTruthy();
    expect(screen.getByRole("button", { name: `Cancel ${request}` })).toBeTruthy();
    fireEvent.click(runningBtn);
    expect(screen.getByRole("region", { name: `Specialist replies to ${request}` })).toBeTruthy();
  });

  it("respects historyVisibleFromSeq for inline Brief suppression and header PINNED fallback (F05)", () => {
    render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        historyVisibleFromSeq={7}
        members={MEMBERS_FIXTURE}
        contributions={[
          DESK_PROMPT,
          ATLAS_BRIEF_CONTRIBUTION,
          DIRECT_VIGIL_PROMPT,
          DIRECT_VIGIL_REPLY,
        ]}
        briefing={BRIEFING_FIXTURE}
        verdict={VERDICT_FIXTURE}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    // ATLAS_BRIEF_CONTRIBUTION has order=6 (< historyVisibleFromSeq=7), so legacy top synthesis banner stays visible
    // and the hidden pinned contribution does NOT surface a PINNED jump pill.
    expect(screen.getByTestId("workspace-synthesis-lede")).toBeTruthy();
    expect(screen.queryByTestId("pinned-jump-pill")).toBeNull();
  });

  it("auto-scrolls tall (>120px) replies arriving before any manual scroll event and guards smooth-scroll intermediate frames (F06)", () => {
    const baseContributions: readonly ThreadContribution[] = [
      DESK_PROMPT,
      DIRECT_VIGIL_PROMPT,
      DIRECT_VIGIL_REPLY,
    ];

    const { rerender } = render(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={baseContributions}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    const wireScroll = screen.getByTestId("rooms-wire-scroll");
    // Initial geometry at bottom (scrollHeight=400, clientHeight=400, scrollTop=0) WITHOUT firing any scroll event.
    // Then a tall 300px follow-up arrives (scrollHeight grows to 700 while scrollTop is still 0!).
    // Re-sync initial baseline via a non-adding render first, then simulate tall reply arrival.
    setScrollMetrics(wireScroll, { scrollHeight: 400, clientHeight: 400, scrollTop: 0 });
    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[...baseContributions]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    const scrollToSpy = vi.fn();
    wireScroll.scrollTo = scrollToSpy as unknown as typeof wireScroll.scrollTo;

    // Tall 300px reply arrives before any manual scroll event -> pre-append distance was 0 (<= 120px)
    setScrollMetrics(wireScroll, { scrollHeight: 700, clientHeight: 400, scrollTop: 0 });
    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[...baseContributions, APPROVE_ONCE_FOLLOWUP]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    expect(scrollToSpy).toHaveBeenCalledWith({ top: 300, behavior: "smooth" });
    expect(screen.queryByTestId("new-reply-jump-pill")).toBeNull();

    // Intermediate smooth-scroll frame (scrollTop=100, still 200px from bottom) must NOT flip near-bottom to false
    wireScroll.scrollTop = 100;
    fireEvent.scroll(wireScroll);

    const secondFollowup: ThreadContribution = {
      ...APPROVE_ONCE_FOLLOWUP,
      contribution_id: "ctb_vigil_approve_followup_2",
      order: 10,
      created_at: "2026-12-22T22:42:22Z",
    };
    setScrollMetrics(wireScroll, { scrollHeight: 900, clientHeight: 400, scrollTop: 100 });
    rerender(
      <RoomsWorkspaceLayout
        rooms={ROOMS_FIXTURE}
        activeRoomId={ROOM_ID}
        activeRoomTitle="Night Wire"
        activeRoomProfile="night_wire"
        members={MEMBERS_FIXTURE}
        contributions={[...baseContributions, APPROVE_ONCE_FOLLOWUP, secondFollowup]}
        evidence={EVIDENCE_FIXTURE}
        viewportMode="desktop"
        onSelectRoom={vi.fn()}
      />,
    );

    expect(scrollToSpy).toHaveBeenCalledWith({ top: 500, behavior: "smooth" });
    expect(screen.queryByTestId("new-reply-jump-pill")).toBeNull();
  });
});
