import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ContractSchemas } from "../src/api/client";
import { BotCapabilityBadge, type BadgeBotSummary, type BadgeRuntimeBotRun } from "../src/components/BotCapabilityBadge";
import { ToolReceiptCard, type CardToolCallReceipt } from "../src/components/ToolReceiptCard";
import {
  useRuntimeControls,
  type BotList,
  type BotRunCancelResult,
  type BotSummary,
  type FetchImplementation,
  type RuntimeBotRun,
  type RuntimeBotRunList,
  type RuntimeSseEvent,
  type RuntimeStreamHandlers,
  type RuntimeStreamTransport,
  type ToolCallReceipt,
} from "../src/hooks/useRuntimeControls";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");

// Compile-time parity check against generated /api/v1 schemas.
type AssertAssignable<To, From extends To> = [To, From];
type RuntimeReceiptParity = readonly [
  AssertAssignable<CardToolCallReceipt, ContractSchemas["ToolCallReceipt"]>,
  AssertAssignable<ToolCallReceipt, ContractSchemas["ToolCallReceipt"]>,
  AssertAssignable<BadgeBotSummary, ContractSchemas["BotSummary"]>,
  AssertAssignable<BotSummary, ContractSchemas["BotSummary"]>,
  AssertAssignable<BadgeRuntimeBotRun, ContractSchemas["RuntimeBotRun"]>,
  AssertAssignable<RuntimeBotRun, ContractSchemas["RuntimeBotRun"]>,
];
const RUNTIME_RECEIPT_PARITY: RuntimeReceiptParity | null = null;
void RUNTIME_RECEIPT_PARITY;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const DIGEST_A = "a".repeat(64);
const DIGEST_B = "b".repeat(64);

function makeReceipt(overrides: Partial<ToolCallReceipt> = {}): ToolCallReceipt {
  return {
    tool_call_id: "tcall_demo_01",
    run_id: "run_demo_01",
    turn_id: "turn_demo_01",
    room_id: "room_night_wire",
    bot_id: "bot_risk_analyst",
    bot_version: 2,
    tool_id: "portfolio.concentration_calc",
    tool_version: "1.2.0",
    status: "completed",
    revision: 3,
    execution_generation: 1,
    execution_mode: "synthetic",
    canonical_args_digest: DIGEST_A,
    safe_input_summary: "Compute single-name concentration for synthetic core portfolio (read-only).",
    outcome_summary: "Top position is 22.1% vs 15.0% mandate cap.",
    approval_id: "apr_demo_01",
    approval_status: "consumed",
    evidence_ids: ["ev_portfolio_01", "ev_mandate_02"],
    calculation_lineage: {
      calculation_id: "calc_conc_01",
      calculation_name: "position_concentration_ratio",
      calculation_version: "1.2.0",
      input_evidence_ids: ["ev_portfolio_01"],
      formula_summary: "max_position_value / total_portfolio_value",
      inputs_digest: DIGEST_B,
      computed_at: "2026-12-26T09:10:00Z",
    },
    isolation: {
      backend: "docker",
      network_egress: "none",
      read_only_root_fs: true,
      limit_exceeded: null,
      vault_ref: "vlt_demo_portfolio_001",
    },
    cost: {
      tokens_used: 420,
      duration_ms: 840,
      estimated_cost_micros: 0,
      currency: "USD",
      quota_bucket: "local-standard",
    },
    post_revocation_redacted: false,
    warnings: ["Stale quote skipped for secondary ticker"],
    requested_at: "2026-12-26T09:09:58Z",
    started_at: "2026-12-26T09:09:59Z",
    completed_at: "2026-12-26T09:10:00Z",
    ...overrides,
  };
}

function makeBot(overrides: Partial<BotSummary> = {}): BotSummary {
  return {
    bot_id: "bot_risk_analyst",
    principal_id: "prn_bot_risk_analyst",
    status: "active",
    current_version: 2,
    revision: 4,
    definition: {
      bot_id: "bot_risk_analyst",
      version: 2,
      operator_principal_id: "prn_owner_demo",
      display_name: "Risk Desk Analyst",
      role: "Portfolio risk reviewer",
      instructions_summary: "Reviews concentration and mandate compliance using read-only tools.",
      instructions_digest: DIGEST_A,
      harness_id: "anvil-local",
      model_selection: {
        provider_alias: "anvil-local",
        model_id: "local-analyst-v1",
      },
      declared_capabilities: [
        "read_room_context",
        "inspect_portfolio",
        "deterministic_calculation",
        "delegate_handoff",
      ],
      required_tools: ["portfolio.concentration_calc"],
      supported_output_types: ["contribution", "calculation_report"],
      processing_policy: {
        default_destination: {
          kind: "local",
          endpoint_id: "anvil-local-router",
        },
        allowed_local_endpoints: ["anvil-local-router"],
        selected_external_destinations: [],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
      },
      created_at: "2026-12-20T10:00:00Z",
    },
    effective_permissions: {
      room_id: "room_night_wire",
      policy_revision: 5,
      granted_capabilities: ["read_room_context", "deterministic_calculation"],
      denied_capabilities: ["inspect_portfolio", "delegate_handoff"],
      allowed_tool_ids: ["portfolio.concentration_calc"],
      effective_processing_policy: {
        default_destination: {
          kind: "local",
          endpoint_id: "anvil-local-router",
        },
        allowed_local_endpoints: ["anvil-local-router"],
        selected_external_destinations: [],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
      },
      personal_resource_access_granted: false,
      private_publish_permission_granted: false,
    },
    updated_at: "2026-12-25T14:00:00Z",
    ...overrides,
  };
}

function makeRun(overrides: Partial<RuntimeBotRun> = {}): RuntimeBotRun {
  return {
    run_id: "run_demo_01",
    turn_id: "turn_demo_01",
    room_id: "room_night_wire",
    bot_id: "bot_risk_analyst",
    bot_version: 2,
    bot_principal_id: "prn_bot_risk_analyst",
    parent_run_id: null,
    root_run_id: "run_demo_01",
    status: "running",
    revision: 2,
    execution_generation: 1,
    execution_mode: "synthetic",
    selected_harness_id: "anvil-local",
    actual_harness_id: "anvil-local",
    selected_model_id: "local-analyst-v1",
    actual_model_id: "local-analyst-v1",
    destination: {
      kind: "local",
      endpoint_id: "anvil-local-router",
    },
    policy_revision: 5,
    budget: {
      remaining_time_ms: 45_000,
      remaining_tokens: 8_000,
      remaining_tool_calls: 4,
      remaining_handoffs: 1,
      elapsed_ms: 3_200,
      tokens_used: 420,
      tool_calls_used: 1,
    },
    has_uncertain_external_effect: false,
    completion_outcome: null,
    contribution_id: null,
    failure_code: null,
    failure_detail: null,
    started_at: "2026-12-26T09:09:55Z",
    completed_at: null,
    created_at: "2026-12-26T09:09:54Z",
    updated_at: "2026-12-26T09:09:59Z",
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": contentType },
  });
}

describe("ToolReceiptCard", () => {
  it.each([
    ["synthetic", "completed", "Synthetic mode", "Completed"],
    ["live", "completed", "Live mode", "Completed"],
    ["live", "failed", "Live mode", "Failed"],
  ] as const)("preserves %s mode and %s outcome on a saved receipt", (execution_mode, status, mode, outcome) => {
    const receipt = makeReceipt({ execution_mode, status, outcome_summary: status === "failed"
      ? "Quote unavailable" : "Calculation complete" });
    render(<ToolReceiptCard receipt={receipt} />);
    expect(screen.getByText(mode)).toBeTruthy();
    expect(screen.getByText(outcome)).toBeTruthy();
    if (status === "failed") expect(screen.queryByText("Completed")).toBeNull();
  });

  it("renders a bounded keyboard-expandable receipt with progress, cost, isolation and evidence links", () => {
    const onSelectEvidence = vi.fn();
    const onSelectCalculation = vi.fn();
    const receipt = makeReceipt();

    render(
      <ToolReceiptCard
        receipt={receipt}
        botDisplayName="Risk Desk Analyst"
        onSelectEvidence={onSelectEvidence}
        onSelectCalculation={onSelectCalculation}
      />,
    );

    const toggleButton = screen.getByRole("button", { name: "Inspect receipt" });
    expect(toggleButton.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByText("Completed")).toBeTruthy();
    expect(screen.getByText("Single-use consumed")).toBeTruthy();
    expect(screen.queryByRole("region", { name: /Tool receipt details/i })).toBeNull();

    // Expand with keyboard interaction and confirm focus stays on toggle.
    toggleButton.focus();
    fireEvent.click(toggleButton);
    expect(document.activeElement).toBe(toggleButton);
    expect(toggleButton.getAttribute("aria-expanded")).toBe("true");
    expect(toggleButton.textContent).toBe("Hide receipt");

    const details = screen.getByRole("region", { name: /Tool receipt details/i });
    expect(details.textContent).toContain("Execution completed");
    expect(details.textContent).toContain("Top position is 22.1% vs 15.0% mandate cap.");
    expect(details.textContent).toContain("Single-use consumed (apr_demo_01)");
    expect(details.textContent).toContain("420 tokens");
    expect(details.textContent).toContain("840 ms");
    expect(details.textContent).toContain("local-standard");
    expect(details.textContent).toContain("docker");
    expect(details.textContent).toContain("read-only root FS");
    expect(details.textContent).toContain("position_concentration_ratio");
    expect(details.textContent).toContain("Stale quote skipped for secondary ticker");

    fireEvent.click(within(details).getByRole("button", { name: "ev_portfolio_01" }));
    expect(onSelectEvidence).toHaveBeenCalledWith("ev_portfolio_01");

    fireEvent.click(within(details).getByRole("button", { name: "Calculation calc_conc_01" }));
    expect(onSelectCalculation).toHaveBeenCalledWith("calc_conc_01");
  });

  it("never renders raw process streams, credentials, hidden instructions or private reasoning", () => {
    const untrustedReceipt = {
      ...makeReceipt({ post_revocation_redacted: true }),
      raw_stdout: "LEAKED_STDOUT_STREAM",
      raw_stderr: "LEAKED_STDERR_STREAM",
      credentials: "LEAKED_API_SECRET_TOKEN",
      hidden_instructions: "LEAKED_SYSTEM_PROMPT",
      private_reasoning: "LEAKED_CHAIN_OF_THOUGHT",
    } as unknown as ToolCallReceipt;

    const { container } = render(<ToolReceiptCard receipt={untrustedReceipt} defaultExpanded />);
    const text = container.textContent ?? "";

    expect(text).toContain("Restricted details withheld after evidence revocation");
    expect(text).not.toContain("LEAKED_STDOUT_STREAM");
    expect(text).not.toContain("LEAKED_STDERR_STREAM");
    expect(text).not.toContain("LEAKED_API_SECRET_TOKEN");
    expect(text).not.toContain("LEAKED_SYSTEM_PROMPT");
    expect(text).not.toContain("LEAKED_CHAIN_OF_THOUGHT");
  });

  it("renders static non-interactive evidence and calculation badges when selection callbacks are omitted", () => {
    render(<ToolReceiptCard receipt={makeReceipt()} defaultExpanded />);

    expect(screen.queryByRole("button", { name: "ev_portfolio_01" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Calculation calc_conc_01" })).toBeNull();
    expect(screen.getByText("ev_portfolio_01")).toBeTruthy();
    expect(screen.getByText("Calculation calc_conc_01")).toBeTruthy();
  });
});

describe("BotCapabilityBadge & run cancellation", () => {
  it.each([false, true])("shows capabilities and confirms the selected task when concurrent is %s", async (concurrent) => {
    const bot = makeBot();
    const run = makeRun();
    const runs = concurrent ? [
      makeRun({ run_id: "run_finished", status: "completed" }),
      makeRun({ run_id: "run_other", bot_id: "bot_other" }),
      makeRun({ run_id: "run_first", status: "queued" }),
      run,
    ] : [run];

    const fetchMock = vi.fn<FetchImplementation>(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/bots?room_id=room_night_wire")) {
        return jsonResponse({ items: [bot], room_id: "room_night_wire", total: 1 } satisfies BotList);
      }
      if (url.endsWith("/rooms/room_night_wire/runs")) {
        return jsonResponse({
          room_id: "room_night_wire",
          items: runs,
          total: runs.length,
          watermark: { event_seq: 10, captured_at: "2026-12-26T09:10:00Z" },
        } satisfies RuntimeBotRunList);
      }
      if (url.endsWith("/me/approvals?room_id=room_night_wire")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          pending_count: 0,
          total: 0,
        });
      }
      if (url.endsWith("/rooms/room_night_wire/runs/run_demo_01/cancel") && init?.method === "POST") {
        const result: BotRunCancelResult = {
          turn: {
            turn_id: "turn_demo_01",
            room_id: "room_night_wire",
            revision: 3,
            initiator_principal_id: "prn_owner_demo",
            trigger_contribution_id: "ctb_demo_01",
            root_contribution_id: "ctb_demo_01",
            status: "cancelled",
            input_cutoff_seq: 10,
            policy_revision: 5,
            roster_revision: 2,
            planned_bot_principal_ids: ["prn_bot_risk_analyst"],
            runs: [],
            handoffs: [],
            missing_contributions: [],
            budget_usage: {
              bot_replies_used: 0,
              max_bot_replies: 4,
              max_hop_depth_used: 0,
              max_handoff_hops: 2,
              runs_used: 1,
              max_runs: 4,
              tool_calls_used: 1,
              max_tool_calls: 6,
              tokens_used: 420,
              token_budget: 8000,
              elapsed_ms: 3200,
              run_timeout_seconds: 120,
            },
            created_at: "2026-12-26T09:09:54Z",
            updated_at: "2026-12-26T09:10:05Z",
          },
          cancelled_run_ids: ["run_demo_01"],
          unaffected_run_ids: concurrent ? ["run_first"] : [],
          invalidated_generation: 1,
          room_revision: 8,
        };
        return jsonResponse(result);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    function RuntimeBotProbe() {
      const controls = useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
      });

      return (
        <div>
          {controls.bots.map((item) => (
            <BotCapabilityBadge
              key={item.bot_id}
              bot={item}
              activeRuns={controls.runs}
              busyRunIds={controls.busyRunIds}
              cancelConflictByRunId={controls.conflictByRunId}
              onCancelRun={(runId, expectedRevision) =>
                controls.cancelRun(runId, { expected_revision: expectedRevision })
              }
            />
          ))}
          {controls.announcement ? <output>{controls.announcement}</output> : null}
        </div>
      );
    }

    render(<RuntimeBotProbe />);

    await waitFor(() => {
      expect(screen.getByRole("heading", { name: "Risk Desk Analyst" })).toBeTruthy();
    });

    const table = screen.getByRole("table", { name: "Declared capabilities and room permissions" });
    for (const name of ["Inspect portfolio", "Delegate handoff"]) {
      const row = screen.getByRole("rowheader", { name }).closest("tr");
      expect(table.contains(row)).toBe(true);
      expect(row?.textContent).toContain("Denied");
      expect(row?.textContent).not.toContain("Granted");
    }
    for (const name of ["Read room context", "Deterministic calculation"]) {
      const row = screen.getByRole("rowheader", { name }).closest("tr");
      expect(table.contains(row)).toBe(true);
      expect(row?.textContent).toContain("Granted");
      expect(row?.textContent).not.toContain("Denied");
    }

    expect(screen.getAllByText(/Local \(anvil-local-router\)/).length).toBeGreaterThanOrEqual(1);

    const cancelButton = screen.getByRole("button", {
      name: concurrent ? "Cancel task 2 for Risk Desk Analyst" : "Cancel task for Risk Desk Analyst",
    });
    fireEvent.click(cancelButton);

    const subject = concurrent ? "Risk Desk Analyst, task 2" : "Risk Desk Analyst";
    expect(await screen.findByText(`${subject}. 1 task stopped.`)).toBeTruthy();
    expect(screen.queryAllByRole("button", { name: /^Cancel task/ })).toHaveLength(concurrent ? 1 : 0);
  });

  it("distinguishes concurrent tasks by position and reserves run IDs for technical details", () => {
    const onCancelRun = vi.fn();
    render(<BotCapabilityBadge bot={makeBot()} activeRuns={[
      makeRun(), makeRun({ run_id: "run_second", turn_id: "turn_second", revision: 7, status: "awaiting_approval" }),
    ]} onCancelRun={onCancelRun} />);
    expect(screen.getByRole("button", { name: "Cancel task 1 for Risk Desk Analyst" })).toBeTruthy();
    const second = screen.getByRole("button", { name: "Cancel task 2 for Risk Desk Analyst" });
    expect(screen.getByText("Task 2 · Awaiting approval")).toBeTruthy();
    const details = screen.getByText("run_second").closest("details");
    expect(details?.open).toBe(false);
    expect(screen.getByText("turn_second").closest("details")).toBe(details);
    fireEvent.click(second);
    expect(onCancelRun).toHaveBeenCalledWith("run_second", 7);
  });

  it("disables Cancel task on 409 conflict and exposes a focused Refresh runtime state recovery button", () => {
    const onRefreshState = vi.fn();
    render(
      <BotCapabilityBadge
        bot={makeBot()}
        activeRuns={[makeRun()]}
        cancelConflictByRunId={{
          run_demo_01: {
            code: "stale_revision",
            detail: "Run state changed while cancelling. Refresh runtime state to see the latest status.",
            requiresRefresh: true,
          },
        }}
        onCancelRun={vi.fn()}
        onRefreshState={onRefreshState}
      />,
    );

    const cancelButton = screen.getByRole("button", {
      name: "Cancel task for Risk Desk Analyst",
    }) as HTMLButtonElement;
    expect(cancelButton.disabled).toBe(true);

    const refreshButton = screen.getByRole("button", { name: "Refresh runtime state" });
    expect(document.activeElement).toBe(refreshButton);
    fireEvent.click(refreshButton);
    expect(onRefreshState).toHaveBeenCalledOnce();
  });
});

describe("useRuntimeControls SSE reconnect deduplication", () => {
  it("survives SSE reconnects and replayed toolcall.status frames without duplicate receipts", async () => {
    const handlersList: RuntimeStreamHandlers[] = [];
    const transport: RuntimeStreamTransport = {
      subscribe(_roomId, handlers) {
        handlersList.push(handlers);
        queueMicrotask(() => handlers.onOpen());
        return { close: vi.fn() };
      },
    };

    const eventRunning: RuntimeSseEvent = {
      event_id: "evt_tool_1",
      room_id: "room_night_wire",
      room_seq: 11,
      event_type: "toolcall.status",
      entity_id: "tcall_stream_01",
      entity_revision: 1,
      occurred_at: "2026-12-26T09:15:00Z",
      payload: {
        tool_call_id: "tcall_stream_01",
        run_id: "run_demo_01",
        turn_id: "turn_demo_01",
        bot_id: "bot_risk_analyst",
        tool_id: "portfolio.concentration_calc",
        tool_version: "1.2.0",
        status: "running",
        revision: 1,
        execution_generation: 1,
        execution_mode: "synthetic",
        safe_input_summary: "Checking concentration limits.",
      },
    };

    const eventCompleted: RuntimeSseEvent = {
      ...eventRunning,
      event_id: "evt_tool_2",
      room_seq: 12,
      entity_revision: 2,
      occurred_at: "2026-12-26T09:15:02Z",
      payload: {
        ...eventRunning.payload,
        status: "completed",
        revision: 2,
        outcome_summary: "Concentration within 15% limit.",
        evidence_ids: ["ev_calc_99"],
      },
    };

    function StreamReceiptsProbe() {
      const controls = useRuntimeControls({
        roomId: "room_night_wire",
        autoLoad: false,
        autoConnectStream: true,
        streamTransport: transport,
      });
      return (
        <div>
          <span data-testid="stream-status">{controls.streamStatus}</span>
          {controls.receipts.map((receipt) => (
            <ToolReceiptCard key={receipt.tool_call_id} receipt={receipt} defaultExpanded />
          ))}
        </div>
      );
    }

    render(<StreamReceiptsProbe />);

    await waitFor(() => {
      expect(screen.getByTestId("stream-status").textContent).toBe("open");
    });

    const handlers = handlersList[0];
    if (!handlers) {
      throw new Error("Expected SSE subscription");
    }

    act(() => {
      handlers.onEvent(eventRunning);
      handlers.onEvent(eventCompleted);
      // Simulate reconnect replay of both older and duplicate frames.
      handlers.onEvent(eventRunning);
      handlers.onEvent(eventCompleted);
      handlers.onEvent({
        ...eventRunning,
        event_id: "evt_tool_stale_replay",
        room_seq: 13,
      });
    });

    const cards = document.querySelectorAll('[data-tool-call-id="tcall_stream_01"]');
    expect(cards.length).toBe(1);
    expect(cards[0]?.getAttribute("data-tool-status")).toBe("completed");
    expect(cards[0]?.textContent).toContain("Concentration within 15% limit.");
  });

  it("keeps runtime UI components free of direct fetch or EventSource calls", () => {
    const componentFiles = [
      "src/components/ToolReceiptCard.tsx",
      "src/components/ToolApprovalCard.tsx",
      "src/components/BotCapabilityBadge.tsx",
    ];
    for (const relPath of componentFiles) {
      const source = readFileSync(resolve(WEB_ROOT, relPath), "utf8");
      expect(source).not.toMatch(/\bfetch\s*\(/);
      expect(source).not.toMatch(/\bEventSource\b/);
    }
  });

  it("reconnects with updated cursor after canonical reset and fails closed on malformed SSE frames", async () => {
    let streamCalls = 0;
    const seenLastEventIds: Array<string | null> = [];

    const makeSseBody = (chunks: string[]) =>
      new ReadableStream<Uint8Array>({
        start(controller) {
          const encoder = new TextEncoder();
          for (const chunk of chunks) {
            controller.enqueue(encoder.encode(chunk));
          }
          controller.close();
        },
      });

    const fetchMock = vi.fn<FetchImplementation>(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/bots?room_id=room_night_wire")) {
        return jsonResponse({ items: [], room_id: "room_night_wire", total: 0 });
      }
      if (url.endsWith("/rooms/room_night_wire/runs")) {
        return jsonResponse({
          room_id: "room_night_wire",
          items: [],
          total: 0,
          watermark: { event_seq: 42, captured_at: "2026-12-26T09:20:00Z" },
        } satisfies RuntimeBotRunList);
      }
      if (url.endsWith("/me/approvals?room_id=room_night_wire")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          pending_count: 0,
          total: 0,
        });
      }
      if (url.endsWith("/rooms/room_night_wire/events")) {
        streamCalls += 1;
        const headers = init?.headers as Record<string, string> | undefined;
        seenLastEventIds.push(headers?.["Last-Event-ID"] ?? null);
        if (streamCalls === 1) {
          const resetFrame =
            `event: reset\n` +
            `data: {"required":true,"reason":"sequence_gap","snapshot_url":"/api/v1/rooms/room_night_wire/snapshot"}\n\n`;
          return new Response(makeSseBody([resetFrame]), {
            status: 200,
            headers: { "Content-Type": "text/event-stream" },
          });
        }
        const malformedFrame =
          `id: 43\n` +
          `event: toolcall.status\n` +
          `data: ${JSON.stringify({
            event_id: "evt_bad_1",
            room_id: "room_night_wire",
            room_seq: 43,
            event_type: "toolcall.status",
            entity_id: "tcall_bad_1",
            entity_revision: 1,
            occurred_at: "2026-12-26T09:19:00Z",
            payload: { tool_call_id: "tcall_bad_1", status: "not_a_real_status" },
          })}\n\n`;
        return new Response(makeSseBody([malformedFrame]), {
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
        });
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    function FetchStreamProbe() {
      const controls = useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
        autoLoad: false,
        autoConnectStream: true,
      });
      return (
        <div>
          <span data-testid="receipt-count">{controls.receipts.length}</span>
          <span data-testid="stream-status">{controls.streamStatus}</span>
        </div>
      );
    }

    render(<FetchStreamProbe />);

    await waitFor(() => {
      expect(streamCalls).toBe(2);
      expect(screen.getByTestId("stream-status").textContent).toBe("error");
    });
    expect(screen.getByTestId("receipt-count").textContent).toBe("0");
    expect(seenLastEventIds[1]).toBe("42");
  });
});
