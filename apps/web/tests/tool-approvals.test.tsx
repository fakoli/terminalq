import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ContractSchemas } from "../src/api/client";
import { ToolApprovalCard, type CardApprovalRequestSummary } from "../src/components/ToolApprovalCard";
import {
  useRuntimeControls,
  type ApprovalDecisionRequest,
  type ApprovalDecisionResult,
  type ApprovalList,
  type ApprovalRequestSummary,
  type FetchImplementation,
  type RuntimeConflictProblem,
  type RuntimeSseEvent,
} from "../src/hooks/useRuntimeControls";

// Compile-time parity check against generated /api/v1 schemas.
type AssertAssignable<To, From extends To> = [To, From];
type ApprovalContractParity = readonly [
  AssertAssignable<CardApprovalRequestSummary, ContractSchemas["ApprovalRequestSummary"]>,
  AssertAssignable<ApprovalRequestSummary, ContractSchemas["ApprovalRequestSummary"]>,
  AssertAssignable<ApprovalDecisionRequest, ContractSchemas["ApprovalDecisionRequest"]>,
  AssertAssignable<ApprovalDecisionResult, ContractSchemas["ApprovalDecisionResult"]>,
  AssertAssignable<RuntimeConflictProblem, ContractSchemas["RuntimeConflictProblem"]>,
];
const APPROVAL_CONTRACT_PARITY: ApprovalContractParity | null = null;
void APPROVAL_CONTRACT_PARITY;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const DIGEST_V1 = "c".repeat(64);

function makeApproval(
  overrides: Partial<ApprovalRequestSummary> = {},
): ApprovalRequestSummary {
  return {
    approval_id: "apr_demo_01",
    room_id: "room_night_wire",
    turn_id: "turn_demo_01",
    run_id: "run_demo_01",
    tool_call_id: "tcall_demo_01",
    requester_bot_id: "bot_risk_analyst",
    requester_bot_version: 2,
    requester_display_name: "Risk Desk Analyst",
    owner_principal_id: "prn_owner_demo",
    purpose: "Check single-name concentration against room mandate cap.",
    action_summary: "Read synthetic portfolio positions",
    affected_resource_summary: "Synthetic Retirement Portfolio",
    safe_input_summary: "Read-only holdings snapshot for acct_demo_core_01",
    binding: {
      binding_ref: "bnd_apr_demo_01",
      tool_id: "portfolio.read_positions",
      tool_version: "1.0.0",
      canonical_args_digest: DIGEST_V1,
      target_resource_id: "srv_demo_portfolio_01",
      acting_principal_id: "prn_owner_demo",
      disclosure_audience: {
        kind: "private_owner",
        principal_id: "prn_owner_demo",
        room_id: null,
      },
      destination: {
        kind: "local",
        endpoint_id: "anvil-local-router",
      },
      policy_revision: 4,
      max_uses: 1,
      expires_at: "2026-12-26T12:00:00Z",
    },
    status: "pending",
    revision: 1,
    uses_consumed: 0,
    created_at: "2026-12-26T09:50:00Z",
    updated_at: "2026-12-26T09:50:00Z",
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": contentType },
  });
}

describe("ToolApprovalCard", () => {
  it("displays requester, purpose, action, affected resource, audience, destination, expiry and single-use binding", () => {
    const approval = makeApproval();

    render(
      <ToolApprovalCard
        approval={approval}
        roomTitle="Night Wire"
        nowIso="2026-12-26T10:00:00Z"
        onDecide={vi.fn()}
      />,
    );

    const card = document.querySelector('[data-approval-id="apr_demo_01"]');
    expect(card).toBeTruthy();
    const text = card?.textContent ?? "";

    expect(text).toContain("Risk Desk Analyst");
    expect(text).toContain("bot_risk_analyst");
    expect(text).toContain("Check single-name concentration against room mandate cap.");
    expect(text).toContain("Read synthetic portfolio positions");
    expect(text).toContain("portfolio.read_positions");
    expect(text).toContain("Synthetic Retirement Portfolio");
    expect(text).toContain("srv_demo_portfolio_01");
    expect(text).toContain("Owner only (private to prn_owner_demo)");
    expect(text).toContain("Local Anvil router (anvil-local-router)");
    expect(text).toContain("2026-12-26T12:00:00Z");
    expect(text).toContain("Single-use only (max 1 use)");
    expect(text).toContain("uses consumed: 0/1");
    expect(text).toContain("bnd_apr_demo_01");
    expect(text).toContain("v4");
  });

  it("submits human Approve and Deny decisions exclusively through useRuntimeControls", async () => {
    const initialApproval = makeApproval();
    const recordedBodies: ApprovalDecisionRequest[] = [];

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
          watermark: { event_seq: 1, captured_at: "2026-12-26T09:50:00Z" },
        });
      }
      if (url.endsWith("/me/approvals?room_id=room_night_wire")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [initialApproval],
          pending_count: 1,
          total: 1,
        } satisfies ApprovalList);
      }
      if (url.endsWith("/me/approvals/apr_demo_01/decision") && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as ApprovalDecisionRequest;
        recordedBodies.push(body);
        const approved: ApprovalRequestSummary = {
          ...initialApproval,
          status: body.decision === "approve" ? "approved" : "denied",
          revision: 2,
          decision: {
            authorizer_principal_id: "prn_owner_demo",
            decision: body.decision,
            policy_revision: body.expected_policy_revision,
            note: body.note ?? null,
            decided_at: "2026-12-26T10:01:00Z",
          },
          updated_at: "2026-12-26T10:01:00Z",
        };
        return jsonResponse({
          approval: approved,
          idempotent_replay: false,
        } satisfies ApprovalDecisionResult);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    function ApprovalProbe() {
      const controls = useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
      });

      return (
        <div>
          {controls.approvals.map((approval) => (
            <ToolApprovalCard
              key={approval.approval_id}
              approval={approval}
              nowIso="2026-12-26T10:00:00Z"
              busy={controls.busyApprovalIds.has(approval.approval_id)}
              conflict={controls.conflictByApprovalId[approval.approval_id] ?? null}
              onDecide={controls.decideApproval}
              onRefreshState={() => controls.refreshApprovals()}
            />
          ))}
        </div>
      );
    }

    render(<ApprovalProbe />);

    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Approve once" })).toBeTruthy();
    });

    fireEvent.change(screen.getByLabelText("Decision note (optional)"), {
      target: { value: "Verified read-only concentration scope" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Approve once" }));

    await waitFor(() => {
      expect(screen.getByText("Approved once")).toBeTruthy();
    });

    expect(recordedBodies).toHaveLength(1);
    expect(recordedBodies[0]).toMatchObject({
      decision: "approve",
      expected_policy_revision: 4,
      expected_canonical_args_digest: DIGEST_V1,
      note: "Verified read-only concentration scope",
    });
    expect(typeof recordedBodies[0]?.idempotency_key).toBe("string");
    expect(screen.getByText(/Verified read-only concentration scope/)).toBeTruthy();
  });

  it("surfaces 409 RuntimeConflictProblem cleanly and recovers via Refresh approval state", async () => {
    const staleApproval = makeApproval({ revision: 1 });
    const refreshedExpiredApproval = makeApproval({ status: "expired", revision: 2 });
    let refreshCount = 0;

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
          watermark: { event_seq: 1, captured_at: "2026-12-26T09:50:00Z" },
        });
      }
      if (url.endsWith("/me/approvals?room_id=room_night_wire")) {
        refreshCount += 1;
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [refreshCount === 1 ? staleApproval : refreshedExpiredApproval],
          pending_count: refreshCount === 1 ? 1 : 0,
          total: 1,
        } satisfies ApprovalList);
      }
      if (url.endsWith("/me/approvals/apr_demo_01/decision") && init?.method === "POST") {
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/runtime-conflict",
            title: "Conflict",
            status: 409,
            code: "approval_expired",
            detail: "The runtime operation could not be completed because of a conflict.",
          },
          409,
          "application/problem+json",
        );
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    function ConflictProbe() {
      const controls = useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
      });
      return (
        <div>
          {controls.approvals.map((approval) => (
            <ToolApprovalCard
              key={approval.approval_id}
              approval={approval}
              nowIso="2026-12-26T10:00:00Z"
              busy={controls.busyApprovalIds.has(approval.approval_id)}
              conflict={controls.conflictByApprovalId[approval.approval_id] ?? null}
              onDecide={controls.decideApproval}
              onRefreshState={() => controls.refreshApprovals()}
            />
          ))}
        </div>
      );
    }

    render(<ConflictProbe />);

    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Approve once" })).toBeTruthy();
    });

    fireEvent.click(screen.getByRole("button", { name: "Approve once" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Conflict (approval_expired)");
    expect(alert.textContent).toContain("single-use approval expired");

    const refreshButton = screen.getByRole("button", { name: "Refresh approval state" });
    expect(document.activeElement).toBe(refreshButton);
    expect((screen.getByRole("button", { name: "Approve once" }) as HTMLButtonElement).disabled).toBe(
      true,
    );

    fireEvent.click(refreshButton);

    await waitFor(() => {
      expect(screen.getByText("Approval expired")).toBeTruthy();
    });
    expect(screen.queryByRole("button", { name: "Approve once" })).toBeNull();
  });

  it("blocks decisions locally when the approval clock has passed expires_at", () => {
    const approval = makeApproval({
      binding: {
        ...makeApproval().binding,
        expires_at: "2026-12-26T09:55:00Z",
      },
    });
    const onDecide = vi.fn();

    render(
      <ToolApprovalCard
        approval={approval}
        nowIso="2026-12-26T10:00:00Z"
        onDecide={onDecide}
      />,
    );

    expect(screen.getByRole("alert").textContent).toContain("Approval expired");
    const approveButton = screen.getByRole("button", { name: "Approve once" }) as HTMLButtonElement;
    const denyButton = screen.getByRole("button", { name: "Deny" }) as HTMLButtonElement;
    expect(approveButton.disabled).toBe(true);
    expect(denyButton.disabled).toBe(true);

    fireEvent.click(approveButton);
    expect(onDecide).not.toHaveBeenCalled();
  });

  it("deduplicates approval.requested and approval.resolved SSE events across reconnects", () => {
    const requestedEvent: RuntimeSseEvent = {
      event_id: "evt_apr_req_1",
      room_id: "room_night_wire",
      room_seq: 20,
      event_type: "approval.requested",
      entity_id: "apr_sse_01",
      entity_revision: 1,
      occurred_at: "2026-12-26T10:00:00Z",
      payload: {
        approval_id: "apr_sse_01",
        run_id: "run_demo_01",
        tool_call_id: "tcall_demo_01",
        requester_bot_id: "bot_risk_analyst",
        owner_principal_id: "prn_owner_demo",
        tool_id: "portfolio.read_positions",
        tool_version: "1.0.0",
        canonical_args_digest: DIGEST_V1,
        target_resource_id: "srv_demo_portfolio_01",
        disclosure_audience_kind: "room",
        destination_kind: "local",
        policy_revision: 4,
        max_uses: 1,
        expires_at: "2026-12-26T12:00:00Z",
        revision: 1,
        purpose: "Inspect holdings for room briefing.",
      },
    };

    const resolvedEvent: RuntimeSseEvent = {
      event_id: "evt_apr_res_1",
      room_id: "room_night_wire",
      room_seq: 21,
      event_type: "approval.resolved",
      entity_id: "apr_sse_01",
      entity_revision: 2,
      occurred_at: "2026-12-26T10:01:00Z",
      payload: {
        approval_id: "apr_sse_01",
        run_id: "run_demo_01",
        tool_call_id: "tcall_demo_01",
        status: "denied",
        revision: 2,
        policy_revision: 4,
        uses_consumed: 0,
        authorizer_principal_id: "prn_owner_demo",
        decision: "deny",
        resolved_at: "2026-12-26T10:01:00Z",
      },
    };

    let pushEvent: ((event: RuntimeSseEvent) => void) | null = null;

    function SseApprovalProbe() {
      const controls = useRuntimeControls({
        roomId: "room_night_wire",
        autoLoad: false,
      });
      pushEvent = controls.applyRuntimeEvent;
      return (
        <div>
          {controls.approvals.map((approval) => (
            <ToolApprovalCard
              key={approval.approval_id}
              approval={approval}
              nowIso="2026-12-26T10:02:00Z"
            />
          ))}
        </div>
      );
    }

    render(<SseApprovalProbe />);

    act(() => {
      pushEvent?.(requestedEvent);
      pushEvent?.(requestedEvent); // duplicate event_id
      pushEvent?.(resolvedEvent);
      // Stale replay with new event_id must not downgrade resolved status or create duplicate.
      pushEvent?.({ ...requestedEvent, event_id: "evt_apr_req_replay", room_seq: 22 });
    });

    const cards = document.querySelectorAll('[data-approval-id="apr_sse_01"]');
    expect(cards.length).toBe(1);
    expect(cards[0]?.getAttribute("data-approval-status")).toBe("denied");
    expect(cards[0]?.textContent).toContain("Denied");
  });
});
