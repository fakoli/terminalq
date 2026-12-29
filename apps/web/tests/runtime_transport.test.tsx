import { act, cleanup, render, renderHook, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import snapshotFixture from "../../../contracts/examples/room-snapshot.json";
import { ApiResponseError } from "../src/api/client";
import type {
  DeletionStatusList,
  MemoryItem,
  MemoryList,
  MemoryPrivacyApiClient,
  MemorySuggestion,
  MemorySuggestionList,
  RoomPrivacyPolicy,
} from "../src/api/memoryPrivacy";
import type {
  DisclosureList,
  DisclosureProposal,
  ServiceBinding,
  ServiceBindingList,
  ServicesPrivacyApiClient,
} from "../src/api/servicesPrivacy";
import {
  MAX_SSE_FRAME_BYTES,
  createRawSseFrameParser,
  subscribeBoundedSseStream,
} from "../src/api/sse";
import { ToolReceiptCard } from "../src/components/ToolReceiptCard";
import { useLastRoom } from "../src/hooks/useLastRoom";
import { useMemoryControls } from "../src/hooks/useMemoryControls";
import { usePrivacyServices } from "../src/hooks/usePrivacyServices";
import {
  useRuntimeControls,
  type ApprovalList,
  type ApprovalRequestSummary,
  type BotList,
  type BotSummary,
  type FetchImplementation,
  type RuntimeBotRun,
  type RuntimeBotRunList,
  type RuntimeStreamHandlers,
  type RuntimeStreamTransport,
  type ToolCallReceipt,
} from "../src/hooks/useRuntimeControls";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const DIGEST_A = "a".repeat(64);
const TEXT_ENCODER = new TextEncoder();

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": contentType },
  });
}

function problemResponse(status: number, code: string, detail: string): Response {
  return jsonResponse(
    {
      type:
        status === 401
          ? "https://terminalq.local/problems/unauthorized"
          : status === 403
            ? "https://terminalq.local/problems/forbidden"
            : status === 404
              ? "https://terminalq.local/problems/not-found"
              : "https://terminalq.local/problems/unavailable",
      title:
        status === 401
          ? "Unauthorized"
          : status === 403
            ? "Forbidden"
            : status === 404
              ? "Not found"
              : "Service unavailable",
      status,
      detail,
      code,
      instance: "/api/v1/rooms/room_night_wire/events",
    },
    status,
    "application/problem+json",
  );
}

function sseResponseFromChunks(
  chunks: readonly string[],
  options: { readonly keepOpen?: boolean; readonly onCancel?: () => void } = {},
): Response {
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) {
        controller.enqueue(TEXT_ENCODER.encode(chunk));
      }
      if (!options.keepOpen) {
        controller.close();
      }
    },
    cancel() {
      options.onCancel?.();
    },
  });
  return new Response(stream, {
    status: 200,
    headers: { "Content-Type": "text/event-stream; charset=utf-8" },
  });
}

function makeBot(overrides: Partial<BotSummary> = {}): BotSummary {
  return {
    bot_id: "bot_vigil",
    principal_id: "prn_bot_vigil",
    status: "active",
    current_version: 1,
    revision: 1,
    definition: {
      bot_id: "bot_vigil",
      version: 1,
      operator_principal_id: "prn_owner_demo",
      display_name: "VIGIL",
      role: "Risk officer",
      instructions_summary: "Reviews concentration and mandate compliance.",
      instructions_digest: DIGEST_A,
      harness_id: "anvil-local",
      model_selection: {
        provider_alias: "anvil-local",
        model_id: "local-analyst-v1",
      },
      declared_capabilities: ["read_room_context", "deterministic_calculation"],
      required_tools: ["portfolio.concentration_calc"],
      supported_output_types: ["contribution"],
      processing_policy: {
        default_destination: { kind: "local", endpoint_id: "anvil-local-router" },
        allowed_local_endpoints: ["anvil-local-router"],
        selected_external_destinations: [],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
      },
      created_at: "2026-12-20T10:00:00Z",
    },
    effective_permissions: {
      room_id: "room_night_wire",
      policy_revision: 1,
      granted_capabilities: ["read_room_context", "deterministic_calculation"],
      denied_capabilities: [],
      allowed_tool_ids: ["portfolio.concentration_calc"],
      effective_processing_policy: {
        default_destination: { kind: "local", endpoint_id: "anvil-local-router" },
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
    bot_id: "bot_vigil",
    bot_version: 1,
    bot_principal_id: "prn_bot_vigil",
    parent_run_id: null,
    root_run_id: "run_demo_01",
    status: "running",
    revision: 1,
    execution_generation: 1,
    execution_mode: "synthetic",
    selected_harness_id: "anvil-local",
    actual_harness_id: "anvil-local",
    selected_model_id: "local-analyst-v1",
    actual_model_id: "local-analyst-v1",
    destination: { kind: "local", endpoint_id: "anvil-local-router" },
    policy_revision: 1,
    budget: {
      remaining_time_ms: 45_000,
      remaining_tokens: 8_000,
      remaining_tool_calls: 4,
      remaining_handoffs: 1,
      elapsed_ms: 1_200,
      tokens_used: 320,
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

function makeReceipt(overrides: Partial<ToolCallReceipt> = {}): ToolCallReceipt {
  return {
    tool_call_id: "tcall_honest_01",
    run_id: "run_demo_01",
    turn_id: "turn_demo_01",
    room_id: "room_night_wire",
    bot_id: "bot_vigil",
    bot_version: 1,
    tool_id: "connector.brokerage_lots.read_tax_basis",
    tool_version: "1.0.0",
    status: "completed",
    revision: 2,
    execution_generation: 1,
    execution_mode: "live",
    canonical_args_digest: DIGEST_A,
    safe_input_summary: "Read tax lots for account acct_demo_01 (read-only).",
    outcome_summary: "Returned 4 tax lots.",
    approval_id: "apr_demo_01",
    approval_status: "consumed",
    evidence_ids: ["ev_tax_01"],
    isolation: {
      backend: "docker",
      network_egress: "brokered_allowlist",
      read_only_root_fs: true,
      limit_exceeded: null,
      vault_ref: "vlt_demo_01",
    },
    cost: {
      tokens_used: 180,
      duration_ms: 420,
      estimated_cost_micros: 0,
      currency: "USD",
      quota_bucket: "free-tier-remote",
    },
    post_revocation_redacted: false,
    warnings: [],
    requested_at: "2026-12-26T09:09:58Z",
    started_at: "2026-12-26T09:09:59Z",
    completed_at: "2026-12-26T09:10:00Z",
    ...overrides,
  };
}

function makeApproval(overrides: Partial<ApprovalRequestSummary> = {}): ApprovalRequestSummary {
  return {
    approval_id: "apr_demo_01",
    room_id: "room_night_wire",
    turn_id: "turn_demo_01",
    run_id: "run_demo_01",
    tool_call_id: "tcall_honest_01",
    requester_bot_id: "bot_vigil",
    requester_bot_version: 1,
    requester_display_name: "VIGIL",
    owner_principal_id: "prn_owner_demo",
    purpose: "Check tax lot concentration.",
    action_summary: "Read tax lots",
    affected_resource_summary: "Taxable Brokerage",
    safe_input_summary: "Read-only tax lot lookup",
    binding: {
      binding_ref: "bnd_apr_demo_01",
      tool_id: "connector.brokerage_lots.read_tax_basis",
      tool_version: "1.0.0",
      canonical_args_digest: DIGEST_A,
      target_resource_id: "srv_demo_01",
      acting_principal_id: "prn_owner_demo",
      disclosure_audience: {
        kind: "private_owner",
        principal_id: "prn_owner_demo",
        room_id: null,
      },
      destination: { kind: "local", endpoint_id: "anvil-local-router" },
      policy_revision: 1,
      max_uses: 1,
      expires_at: "2026-12-27T12:00:00Z",
    },
    status: "pending",
    revision: 1,
    uses_consumed: 0,
    created_at: "2026-12-26T09:50:00Z",
    updated_at: "2026-12-26T09:50:00Z",
    ...overrides,
  };
}

function makeMemoryItem(overrides: Partial<MemoryItem> = {}): MemoryItem {
  return {
    memory_id: "mem_private_01",
    owner_principal_id: "prn_owner_demo",
    subject: "Tax loss harvesting preference",
    content: "Avoid triggering short-term capital gains in Q4.",
    scope: "user_private",
    visibility: "owner_private",
    author_principal_id: "prn_owner_demo",
    origin_evidence_ref: "evd_filing_001",
    capture_method: "explicit_user_save",
    confidence: 0.95,
    confirmation_status: "confirmed",
    status: "active",
    excluded_from_recall: false,
    version: 1,
    revision: 1,
    policy_version: 2,
    supersedes_memory_id: null,
    superseded_by_memory_id: null,
    room_id: null,
    bot_id: null,
    recall_count: 1,
    expires_at: null,
    created_at: "2026-12-20T10:00:00Z",
    updated_at: "2026-12-20T10:00:00Z",
    ...overrides,
  };
}

function makeMemorySuggestion(overrides: Partial<MemorySuggestion> = {}): MemorySuggestion {
  return {
    suggestion_id: "msug_private_01",
    owner_principal_id: "prn_owner_demo",
    proposing_bot_id: "bot_vigil",
    proposing_bot_display_name: "VIGIL",
    room_id: "room_night_wire",
    source_run_id: "run_demo_01",
    origin_evidence_ref: "ctb_0003",
    proposed_subject: "Mandate cap threshold",
    proposed_content: "Keep single-name exposure under 15%.",
    proposed_scope: "room_bot",
    confidence: 0.88,
    status: "pending",
    revision: 1,
    created_memory_id: null,
    expires_at: "2026-12-28T12:00:00Z",
    created_at: "2026-12-25T10:00:00Z",
    updated_at: "2026-12-25T10:00:00Z",
    ...overrides,
  };
}

function makeRoomPrivacyPolicy(): RoomPrivacyPolicy {
  return {
    room_id: "room_night_wire",
    room_kind: "persistent",
    policy_version: 3,
    memory_capture_mode: "suggest_only",
    memory_recall_enabled: true,
    allow_service_invocations: true,
    allowed_service_providers: ["portfolio", "market_data"],
    default_disclosure_requires_approval: true,
    local_only_processing: true,
    paid_ai_disabled_in_v1: true,
    updated_by_principal_id: "prn_owner_demo",
    updated_at: "2026-12-25T10:00:00Z",
  };
}

function makeServiceBinding(overrides: Partial<ServiceBinding> = {}): ServiceBinding {
  return {
    binding_id: "srv_brokerage_01",
    owner_principal_id: "prn_owner_demo",
    provider: "portfolio",
    account_ref: "acct_demo_01",
    account_label: "Primary Brokerage (Read-Only)",
    granted_scopes: ["portfolio:positions:read", "portfolio:balances:read"],
    read_only: true,
    status: "connected",
    vault_ref: "vlt_brokerage_01",
    vault_status: "available",
    permitted_bot_ids: ["bot_vigil"],
    permitted_room_ids: ["room_night_wire"],
    processing_policy: {
      default_destination: { kind: "local", endpoint_id: "anvil-local-router" },
      allowed_local_endpoints: ["anvil-local-router"],
      selected_external_destinations: [],
      paid_api_opt_in: false,
      paid_api_disabled_in_v1: true,
    },
    expires_at: "2027-01-15T00:00:00Z",
    revoked_at: null,
    policy_version: 3,
    revision: 2,
    recent_activity: [],
    created_at: "2026-12-20T10:00:00Z",
    updated_at: "2026-12-25T10:00:00Z",
    ...overrides,
  };
}

function makeDisclosureProposal(overrides: Partial<DisclosureProposal> = {}): DisclosureProposal {
  return {
    disclosure_id: "dsc_private_01",
    owner_principal_id: "prn_owner_demo",
    requester_bot_id: "bot_vigil",
    requester_display_name: "VIGIL",
    initiating_principal_id: "prn_owner_demo",
    source_binding_id: "srv_brokerage_01",
    source_run_id: "run_demo_01",
    destination_room_id: "room_night_wire",
    audience_scope: "room_members",
    proposed_summary: "Share anonymized top-5 sector weights with room.",
    content_sha256: DIGEST_A,
    non_recallable_notice:
      "Once approved and published into this room, other participants can read or copy this summary and it cannot be recalled.",
    processing_destination: { kind: "local", endpoint_id: "anvil-local-router" },
    policy_version: 3,
    status: "pending",
    revision: 1,
    expires_at: "2026-12-27T12:00:00Z",
    published_contribution_id: null,
    invalidation_reason: null,
    created_at: "2026-12-26T09:00:00Z",
    updated_at: "2026-12-26T09:00:00Z",
    ...overrides,
  };
}

describe("Bounded SSE transport and useRuntimeControls resilience (TQ-124)", () => {
  it("applies bounded exponential backoff with jitter, enforces max retry cap, and tears down cleanly on unmount", async () => {
    vi.useFakeTimers();

    const subscribeTimes: number[] = [];
    const closeSpies: Array<ReturnType<typeof vi.fn>> = [];
    const handlersList: RuntimeStreamHandlers[] = [];

    const transport: RuntimeStreamTransport = {
      subscribe(_roomId, handlers) {
        subscribeTimes.push(Date.now());
        handlersList.push(handlers);
        const closeSpy = vi.fn();
        closeSpies.push(closeSpy);
        return { close: closeSpy };
      },
    };

    const { result, unmount } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        autoLoad: false,
        autoConnectStream: true,
        streamTransport: transport,
        reconnectDelaysMs: [250, 1_000, 2_500],
        maxJitterRatio: 0.2,
        random: () => 0.5, // +10% deterministic jitter -> 275ms, 1100ms, 2750ms
        pollingIntervalMs: null, // stop after max SSE retry cap
      }),
    );

    expect(subscribeTimes).toHaveLength(1);
    expect(result.current.streamStatus).toBe("connecting");

    // Failure 1 -> schedules attempt 0 after 275ms (NOT 50ms or 250ms tight loop).
    act(() => {
      handlersList[0]?.onError(new ApiResponseError(503, "Transient upstream unavailable"));
    });
    expect(result.current.error).toMatchObject({ status: 503, code: "http_503" });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(274);
    });
    expect(subscribeTimes).toHaveLength(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(subscribeTimes).toHaveLength(2);
    expect(subscribeTimes[1]! - subscribeTimes[0]!).toBe(275);

    // Failure 2 -> schedules attempt 1 after 1100ms.
    act(() => {
      handlersList[1]?.onClose?.();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_099);
    });
    expect(subscribeTimes).toHaveLength(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(subscribeTimes).toHaveLength(3);
    expect(subscribeTimes[2]! - subscribeTimes[1]!).toBe(1_100);

    // Failure 3 -> schedules attempt 2 after 2750ms.
    act(() => {
      handlersList[2]?.onClose?.();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_749);
    });
    expect(subscribeTimes).toHaveLength(3);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(subscribeTimes).toHaveLength(4);
    expect(subscribeTimes[3]! - subscribeTimes[2]!).toBe(2_750);

    // Failure 4 -> max retry cap reached! ZERO further reconnect attempts even over 60 seconds.
    act(() => {
      handlersList[3]?.onClose?.();
    });
    expect(result.current.streamStatus).toBe("error");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(subscribeTimes).toHaveLength(4);

    // Verify clean teardown on unmount with zero pending timers.
    unmount();
    expect(closeSpies.every((spy) => spy.mock.calls.length >= 1)).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("clears pending reconnect timers cleanly on unmount before backoff fires", async () => {
    vi.useFakeTimers();

    let subscribeCount = 0;
    const closeSpy = vi.fn();
    let latestHandlers: RuntimeStreamHandlers | null = null;

    const transport: RuntimeStreamTransport = {
      subscribe(_roomId, handlers) {
        subscribeCount += 1;
        latestHandlers = handlers;
        return { close: closeSpy };
      },
    };

    const { unmount } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        autoLoad: false,
        autoConnectStream: true,
        streamTransport: transport,
        reconnectDelaysMs: [500, 1_000],
      }),
    );

    act(() => {
      latestHandlers?.onClose?.();
    });
    expect(vi.getTimerCount()).toBe(1);

    unmount();
    expect(closeSpy).toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    expect(subscribeCount).toBe(1);
  });

  it("fails closed when an SSE frame exceeds MAX_SSE_FRAME_BYTES without \\n\\n and does not retry-loop", async () => {
    let cancelCount = 0;
    let streamCalls = 0;
    const oversizedPayload = "x".repeat(MAX_SSE_FRAME_BYTES + 128);

    const fetchMock = vi.fn<FetchImplementation>(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/rooms/room_night_wire/events")) {
        streamCalls += 1;
        expect(init?.cache).toBe("no-store");
        return sseResponseFromChunks([`event: toolcall.status\ndata: ${oversizedPayload}`], {
          keepOpen: true,
          onCancel: () => {
            cancelCount += 1;
          },
        });
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { result } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
        autoLoad: false,
        autoConnectStream: true,
        reconnectDelaysMs: [100, 200],
      }),
    );

    await waitFor(() => {
      expect(result.current.streamStatus).toBe("error");
    });
    expect(result.current.error?.code).toBe("invalid_payload");
    expect(cancelCount).toBe(1);
    expect(streamCalls).toBe(1);
  });

  it("cancels the active ReadableStreamDefaultReader when close() is called", async () => {
    let readerCancelled = false;
    let signalAborted = false;

    const fetchMock = vi.fn<FetchImplementation>(async (_input, init) => {
      init?.signal?.addEventListener("abort", () => {
        signalAborted = true;
      });
      return sseResponseFromChunks([": keep-alive\n\n"], {
        keepOpen: true,
        onCancel: () => {
          readerCancelled = true;
        },
      });
    });

    const onOpen = vi.fn();
    const onError = vi.fn();
    const subscription = subscribeBoundedSseStream(
      "room_night_wire",
      {
        onOpen,
        onFrame: () => false,
        onError,
      },
      {
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
      },
    );

    await waitFor(() => expect(onOpen).toHaveBeenCalledOnce());
    subscription.close();

    await waitFor(() => expect(readerCancelled).toBe(true));
    expect(signalAborted).toBe(true);
    expect(onError).not.toHaveBeenCalled();
  });

  it.each([
    ["message.created", "room_research", "open"],
    ["message.created", "room_other", "error"],
    ["unknown.event", "room_research", "error"],
  ])("checks %s in %s before applying the next tool receipt", async (name, roomId, status) => {
    const frame = (event: string, room: string, seq: number, id: string, payload: object) =>
      `id: ${seq}\nevent: ${event}\ndata: ${JSON.stringify({
        event_id: `evt_general_${seq}`, room_id: room, room_seq: seq, event_type: event,
        entity_id: id, entity_revision: 1, cause: { kind: "system" },
        occurred_at: "2026-12-26T09:15:00Z", payload,
      })}\n\n`;
    const fetchImplementation = vi.fn<FetchImplementation>(async () =>
      sseResponseFromChunks([
        frame(name, roomId, 1, "msg_question", { message_id: "msg_question" }),
        frame("toolcall.status", "room_research", 2, "tcall_calc", {
          tool_call_id: "tcall_calc", run_id: "run_demo", turn_id: "turn_demo",
          bot_id: "bot_vigil", tool_id: "portfolio.concentration_calc", tool_version: "1.0.0",
          status: "running", revision: 1, execution_generation: 1, execution_mode: "synthetic",
        }),
      ], { keepOpen: true }),
    );
    const { result } = renderHook(() => useRuntimeControls({
      roomId: "room_research", fetchImplementation, autoLoad: false, autoConnectStream: true,
    }));
    await waitFor(() => {
      expect(result.current.streamStatus).toBe(status);
      expect(result.current.receipts.map((receipt) => receipt.tool_call_id))
        .toEqual(status === "open" ? ["tcall_calc"] : []);
    });
    expect(result.current.error?.code).toBe(status === "open" ? undefined : "invalid_payload");
  });

  it("rejects non-event-stream Content-Type and fails closed on duplicate-key, missing-id, and invalid-reset SSE frames (F6/F8)", async () => {
    let cancelCount = 0;
    const fetchBadType = vi.fn<FetchImplementation>(async () =>
      new Response(
        new ReadableStream<Uint8Array>({
          start() {},
          cancel() {
            cancelCount += 1;
          },
        }),
        {
          status: 200,
          headers: { "Content-Type": "text/html" },
        },
      ),
    );

    const { result: badTypeResult, unmount: unmountBadType } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchBadType,
        autoLoad: false,
        autoConnectStream: true,
      }),
    );

    await waitFor(() => {
      expect(badTypeResult.current.streamStatus).toBe("error");
    });
    expect(badTypeResult.current.error?.code).toBe("invalid_payload");
    expect(cancelCount).toBe(1);
    unmountBadType();

    const invalidFrames: ReadonlyArray<readonly [string, string]> = [
      [
        "duplicate JSON keys",
        `id: 5\n` +
          `event: toolcall.status\n` +
          `data: {"event_id":"evt_dup_1","room_id":"room_night_wire","room_id":"room_other","room_seq":5,"event_type":"toolcall.status","entity_id":"tcall_dup_1","entity_revision":1,"occurred_at":"2026-12-26T09:15:00Z","payload":{"tool_call_id":"tcall_dup_1","run_id":"run_demo_01","turn_id":"turn_demo_01","bot_id":"bot_vigil","tool_id":"portfolio.concentration_calc","tool_version":"1.0.0","status":"running","revision":1,"execution_generation":1,"execution_mode":"synthetic"}}\n\n`,
      ],
      [
        "missing id cursor on durable runtime event",
        `event: toolcall.status\n` +
          `data: {"event_id":"evt_noid_1","room_id":"room_night_wire","room_seq":6,"event_type":"toolcall.status","entity_id":"tcall_noid_1","entity_revision":1,"occurred_at":"2026-12-26T09:15:00Z","payload":{"tool_call_id":"tcall_noid_1","run_id":"run_demo_01","turn_id":"turn_demo_01","bot_id":"bot_vigil","tool_id":"portfolio.concentration_calc","tool_version":"1.0.0","status":"running","revision":1,"execution_generation":1,"execution_mode":"synthetic"}}\n\n`,
      ],
      [
        "reset frame with required: false",
        `event: reset\n` +
          `data: {"required":false,"reason":"sequence_gap","snapshot_url":"/api/v1/rooms/room_night_wire/snapshot"}\n\n`,
      ],
      [
        "reset frame with mismatched room snapshot_url",
        `event: reset\n` +
          `data: {"required":true,"reason":"sequence_gap","snapshot_url":"/api/v1/rooms/room_other/snapshot"}\n\n`,
      ],
    ];

    for (const [_label, frame] of invalidFrames) {
      let frameCancelCount = 0;
      const fetchInvalid = vi.fn<FetchImplementation>(async () =>
        sseResponseFromChunks([frame], {
          keepOpen: true,
          onCancel: () => {
            frameCancelCount += 1;
          },
        }),
      );

      const { result, unmount } = renderHook(() =>
        useRuntimeControls({
          roomId: "room_night_wire",
          baseUrl: "http://127.0.0.1:8000/api/v1",
          fetchImplementation: fetchInvalid,
          autoLoad: false,
          autoConnectStream: true,
        }),
      );

      await waitFor(() => {
        expect(result.current.streamStatus).toBe("error");
      });
      expect(result.current.error?.code).toBe("invalid_payload");
      expect(result.current.receipts).toHaveLength(0);
      expect(frameCancelCount).toBe(1);
      expect(fetchInvalid).toHaveBeenCalledTimes(1);
      unmount();
    }
  });

  it.each([Number.NaN, Number.POSITIVE_INFINITY, 0, -1])(
    "throws RangeError when maxFrameBytes is invalid (%s) (F7)",
    (badLimit) => {
      expect(() => createRawSseFrameParser(badLimit)).toThrow(RangeError);
      expect(() =>
        subscribeBoundedSseStream(
          "room_night_wire",
          { onOpen: vi.fn(), onFrame: () => false, onError: vi.fn() },
          { maxFrameBytes: badLimit, fetchImplementation: vi.fn() },
        ),
      ).toThrow(RangeError);
      expect(() =>
        renderHook(() =>
          useRuntimeControls({
            roomId: "room_night_wire",
            autoLoad: false,
            autoConnectStream: false,
            maxFrameBytes: badLimit,
          }),
        ),
      ).toThrow(RangeError);
    },
  );

  it.each([
    [401, "unauthorized" as const],
    [403, "forbidden" as const],
    [404, "not_found" as const],
  ])(
    "preserves HTTP %i status on non-canonical application/problem+json SSE errors and triggers handleAuthLoss (F1)",
    async (status, expectedReason) => {
      vi.useFakeTimers();

      let sseCalls = 0;
      const onAuthorizationLost = vi.fn();
      const fetchNonCanonicalProblem = vi.fn<FetchImplementation>(async () => {
        sseCalls += 1;
        return new Response(JSON.stringify({ custom_error: "non-canonical proxy body" }), {
          status,
          headers: { "Content-Type": "application/problem+json" },
        });
      });

      const { result } = renderHook(() =>
        useRuntimeControls({
          roomId: "room_night_wire",
          baseUrl: "http://127.0.0.1:8000/api/v1",
          fetchImplementation: fetchNonCanonicalProblem,
          autoLoad: false,
          autoConnectStream: true,
          initialBots: [makeBot()],
          initialReceipts: [makeReceipt()],
          initialApprovals: [makeApproval()],
          onAuthorizationLost,
        }),
      );

      await act(async () => {
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
      });

      expect(result.current.streamStatus).toBe("unauthorized");
      expect(result.current.error?.status).toBe(status);
      expect(result.current.bots).toHaveLength(0);
      expect(result.current.receipts).toHaveLength(0);
      expect(result.current.approvals).toHaveLength(0);
      expect(onAuthorizationLost).toHaveBeenCalledWith(expectedReason);
      expect(sseCalls).toBe(1);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
      });
      expect(sseCalls).toBe(1);
    },
  );

  it("clears state, notifies onAuthorizationLost('not_found'), and halts polling/reconnect on 404 during reset recovery (F2)", async () => {
    vi.useFakeTimers();

    let sseCalls = 0;
    const onAuthorizationLost = vi.fn();

    const fetch404OnReset = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/rooms/room_night_wire/events")) {
        sseCalls += 1;
        return sseResponseFromChunks(
          ['event: reset\ndata: {"required":true,"reason":"sequence_gap","snapshot_url":"/api/v1/rooms/room_night_wire/snapshot"}\n\n'],
          { keepOpen: true },
        );
      }
      return problemResponse(404, "room_not_found", "The requested resource is not available.");
    });

    const { result } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetch404OnReset,
        autoLoad: false,
        autoConnectStream: true,
        initialBots: [makeBot()],
        initialRuns: [makeRun()],
        initialReceipts: [makeReceipt()],
        initialApprovals: [makeApproval()],
        onAuthorizationLost,
      }),
    );

    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(result.current.streamStatus).toBe("unauthorized");
    expect(result.current.error?.status).toBe(404);
    expect(result.current.bots).toHaveLength(0);
    expect(result.current.runs).toHaveLength(0);
    expect(result.current.receipts).toHaveLength(0);
    expect(result.current.approvals).toHaveLength(0);
    expect(onAuthorizationLost).toHaveBeenCalledWith("not_found");
    expect(sseCalls).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(sseCalls).toBe(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("discards late 200 OK non-refresh responses that resolve after 401 auth loss in useRuntimeControls (F3)", async () => {
    const deferredToolCall: { resolve?: (res: Response) => void } = {};
    const deferredApprovals: { resolve?: (res: Response) => void } = {};
    let approvalsCallCount = 0;

    const fetchMock = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/rooms/room_night_wire/tool-calls/tcall_honest_01")) {
        return new Promise<Response>((resolve) => {
          deferredToolCall.resolve = resolve;
        });
      }
      if (url.endsWith("/me/approvals?room_id=room_night_wire")) {
        approvalsCallCount += 1;
        if (approvalsCallCount === 1) {
          return new Promise<Response>((resolve) => {
            deferredApprovals.resolve = resolve;
          });
        }
        return problemResponse(401, "unauthorized", "A valid application session is required.");
      }
      return problemResponse(401, "unauthorized", "A valid application session is required.");
    });

    const { result } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
        autoLoad: false,
        initialReceipts: [makeReceipt()],
        initialApprovals: [makeApproval()],
      }),
    );

    let toolCallPromise: Promise<ToolCallReceipt | null>;
    let approvalsPromise: Promise<void>;
    await act(async () => {
      toolCallPromise = result.current.refreshToolCall("tcall_honest_01");
      approvalsPromise = result.current.refreshApprovals();
      // Trigger 401 auth loss via refresh() while those two requests are in flight.
      await result.current.refresh();
    });

    expect(result.current.error?.status).toBe(401);
    expect(result.current.receipts).toHaveLength(0);
    expect(result.current.approvals).toHaveLength(0);

    // Late 200 OK resolutions from before auth loss must NOT repopulate state or clear error.
    await act(async () => {
      deferredToolCall.resolve?.(jsonResponse(makeReceipt({ revision: 9 })));
      deferredApprovals.resolve?.(
        jsonResponse({
          principal_id: "prn_owner_demo",
          items: [makeApproval({ revision: 9 })],
          pending_count: 1,
          total: 1,
        } satisfies ApprovalList),
      );
      await Promise.all([toolCallPromise!, approvalsPromise!]);
    });

    expect(result.current.receipts).toHaveLength(0);
    expect(result.current.approvals).toHaveLength(0);
    expect(result.current.error?.status).toBe(401);
  });

  it("stops reconnecting immediately on 401 after reset and clears all cached runtime state", async () => {
    vi.useFakeTimers();

    let streamCalls = 0;
    let resetCancelledReader = false;
    const authLostSpy = vi.fn();

    const fetchMock = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/rooms/room_night_wire/events")) {
        streamCalls += 1;
        return sseResponseFromChunks(
          ['event: reset\ndata: {"required":true,"reason":"sequence_gap","snapshot_url":"/api/v1/rooms/room_night_wire/snapshot"}\n\n'],
          {
            keepOpen: true,
            onCancel: () => {
              resetCancelledReader = true;
            },
          },
        );
      }
      // Refresh triggered by reset returns 401 Unauthorized.
      return problemResponse(401, "unauthorized", "A valid application session is required.");
    });

    const { result } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
        autoLoad: false,
        autoConnectStream: true,
        initialBots: [makeBot()],
        initialRuns: [makeRun()],
        initialReceipts: [makeReceipt()],
        initialApprovals: [makeApproval()],
        onAuthorizationLost: authLostSpy,
      }),
    );

    expect(result.current.bots).toHaveLength(1);
    expect(result.current.runs).toHaveLength(1);
    expect(result.current.receipts).toHaveLength(1);
    expect(result.current.approvals).toHaveLength(1);

    // Flush microtasks for fetch + SSE reset + 401 refresh.
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(resetCancelledReader).toBe(true);
    expect(result.current.streamStatus).toBe("unauthorized");
    expect(result.current.error?.status).toBe(401);
    expect(result.current.bots).toHaveLength(0);
    expect(result.current.runs).toHaveLength(0);
    expect(result.current.receipts).toHaveLength(0);
    expect(result.current.approvals).toHaveLength(0);
    expect(authLostSpy).toHaveBeenCalledWith("unauthorized");
    expect(streamCalls).toBe(1);

    // Advance well past all backoff and polling intervals: ZERO additional SSE calls.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(streamCalls).toBe(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("stops immediately on 403 SSE response and on authorization_changed reset, clearing local state", async () => {
    vi.useFakeTimers();

    // Case A: Direct 403 on SSE endpoint
    let sseCalls403 = 0;
    const onAuthLost403 = vi.fn();
    const fetch403 = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/rooms/room_night_wire/events")) {
        sseCalls403 += 1;
        return problemResponse(403, "forbidden", "Request host, origin or authorization is not permitted.");
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { result: res403, unmount: unmount403 } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetch403,
        autoLoad: false,
        autoConnectStream: true,
        initialBots: [makeBot()],
        initialReceipts: [makeReceipt()],
        initialApprovals: [makeApproval()],
        onAuthorizationLost: onAuthLost403,
      }),
    );

    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(res403.current.streamStatus).toBe("unauthorized");
    expect(res403.current.error?.status).toBe(403);
    expect(res403.current.bots).toHaveLength(0);
    expect(res403.current.receipts).toHaveLength(0);
    expect(res403.current.approvals).toHaveLength(0);
    expect(onAuthLost403).toHaveBeenCalledWith("forbidden");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(sseCalls403).toBe(1);
    unmount403();

    // Case B: reset frame with reason "authorization_changed"
    let sseCallsAuthChanged = 0;
    const onAuthChanged = vi.fn();
    const fetchAuthChanged = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/rooms/room_night_wire/events")) {
        sseCallsAuthChanged += 1;
        return sseResponseFromChunks(
          ['event: reset\ndata: {"required":true,"reason":"authorization_changed","snapshot_url":"/api/v1/rooms/room_night_wire/snapshot"}\n\n'],
          { keepOpen: true },
        );
      }
      throw new Error(`Should not call refresh after authorization_changed: ${url}`);
    });

    const { result: resAuthChanged } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchAuthChanged,
        autoLoad: false,
        autoConnectStream: true,
        initialRuns: [makeRun()],
        initialApprovals: [makeApproval()],
        onAuthorizationLost: onAuthChanged,
      }),
    );

    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(resAuthChanged.current.streamStatus).toBe("unauthorized");
    expect(resAuthChanged.current.error).toMatchObject({ status: 403, code: "authorization_changed" });
    expect(resAuthChanged.current.runs).toHaveLength(0);
    expect(resAuthChanged.current.approvals).toHaveLength(0);
    expect(onAuthChanged).toHaveBeenCalledWith("authorization_changed");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(sseCallsAuthChanged).toBe(1);
  });

  it("keeps the newest result when overlapping refresh() requests resolve out of order", async () => {
    const firstBotsDeferred: { resolve?: (response: Response) => void } = {};
    let botsCallCount = 0;

    const staleBot = makeBot({
      bot_id: "bot_stale",
      revision: 10,
      definition: { ...makeBot().definition, bot_id: "bot_stale", display_name: "STALE BOT" },
    });
    const freshBot = makeBot({
      bot_id: "bot_fresh",
      revision: 1,
      definition: { ...makeBot().definition, bot_id: "bot_fresh", display_name: "FRESH BOT" },
    });

    // Deliberately ignore AbortSignal on the first request to simulate a late-resolving stale race.
    const fetchMock = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.endsWith("/bots?room_id=room_night_wire")) {
        botsCallCount += 1;
        if (botsCallCount === 1) {
          return new Promise<Response>((resolve) => {
            firstBotsDeferred.resolve = resolve;
          });
        }
        return jsonResponse({ items: [freshBot], room_id: "room_night_wire", total: 1 } satisfies BotList);
      }
      if (url.endsWith("/rooms/room_night_wire/runs")) {
        return jsonResponse({
          room_id: "room_night_wire",
          items: [],
          total: 0,
          watermark: { event_seq: botsCallCount === 1 ? 1 : 5, captured_at: "2026-12-26T09:10:00Z" },
        } satisfies RuntimeBotRunList);
      }
      if (url.endsWith("/me/approvals?room_id=room_night_wire")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          pending_count: 0,
          total: 0,
        } satisfies ApprovalList);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { result } = renderHook(() =>
      useRuntimeControls({
        roomId: "room_night_wire",
        baseUrl: "http://127.0.0.1:8000/api/v1",
        fetchImplementation: fetchMock,
        autoLoad: false,
      }),
    );

    let firstPromise: Promise<void>;
    let secondPromise: Promise<void>;
    await act(async () => {
      firstPromise = result.current.refresh();
      secondPromise = result.current.refresh();
      await secondPromise;
    });

    expect(result.current.bots.map((bot) => bot.bot_id)).toEqual(["bot_fresh"]);

    // Now resolve the older refresh AFTER the newer one completed: stale data must be discarded.
    await act(async () => {
      firstBotsDeferred.resolve?.(
        jsonResponse({ items: [staleBot], room_id: "room_night_wire", total: 1 } satisfies BotList),
      );
      await firstPromise!;
    });

    expect(result.current.bots.map((bot) => bot.bot_id)).toEqual(["bot_fresh"]);
    expect(result.current.refreshing).toBe(false);
    expect(result.current.loading).toBe(false);
  });
});

describe("Immediate 401/403 auth-loss clearing across memory, privacy, and last-room hooks (TQ-134)", () => {
  it.each([
    [401, "unauthorized" as const],
    [403, "forbidden" as const],
  ])("clears cached memories, suggestions, deletions, and room policy immediately on %i in useMemoryControls", async (status, expectedReason) => {
    let failAuth = false;
    const onAuthorizationLost = vi.fn();

    const memoryList: MemoryList = {
      principal_id: "prn_owner_demo",
      items: [makeMemoryItem()],
      policy_version: 2,
      total: 1,
      next_cursor: null,
    };
    const suggestionList: MemorySuggestionList = {
      principal_id: "prn_owner_demo",
      items: [makeMemorySuggestion()],
      pending_count: 1,
      total: 1,
      next_cursor: null,
    };
    const deletionList: DeletionStatusList = {
      principal_id: "prn_owner_demo",
      items: [],
      outstanding_count: 0,
      completed_count: 0,
      backup_retention_days: 14,
      backup_retention_notice: "14-day retention.",
      total: 0,
      next_cursor: null,
    };

    const client = {
      listMemories: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(status, `Auth failed (${status})`);
        }
        return memoryList;
      }),
      listSuggestions: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(status, `Auth failed (${status})`);
        }
        return suggestionList;
      }),
      listDeletions: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(status, `Auth failed (${status})`);
        }
        return deletionList;
      }),
      getRoomPrivacyPolicy: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(status, `Auth failed (${status})`);
        }
        return makeRoomPrivacyPolicy();
      }),
    } as unknown as MemoryPrivacyApiClient;

    const { result } = renderHook(() =>
      useMemoryControls({
        client,
        roomId: "room_night_wire",
        autoLoad: true,
        onAuthorizationLost,
      }),
    );

    await waitFor(() => expect(result.current.memories).toHaveLength(1));
    expect(result.current.suggestions).toHaveLength(1);
    expect(result.current.pendingSuggestionCount).toBe(1);
    expect(result.current.roomPrivacyPolicy).not.toBeNull();
    expect(result.current.selectedMemoryId).toBe("mem_private_01");

    failAuth = true;
    await act(async () => {
      await result.current.refresh();
    });

    expect(result.current.memories).toHaveLength(0);
    expect(result.current.selectedMemoryId).toBeNull();
    expect(result.current.selectedMemory).toBeNull();
    expect(result.current.suggestions).toHaveLength(0);
    expect(result.current.pendingSuggestionCount).toBe(0);
    expect(result.current.deletions).toHaveLength(0);
    expect(result.current.roomPrivacyPolicy).toBeNull();
    expect(result.current.error?.status).toBe(status);
    expect(onAuthorizationLost).toHaveBeenCalledWith(expectedReason);
  });

  it.each([
    [401, "unauthorized" as const],
    [403, "forbidden" as const],
  ])("clears cached services and disclosure proposals immediately on %i in usePrivacyServices", async (status, expectedReason) => {
    let failAuth = false;
    const onAuthorizationLost = vi.fn();

    const serviceList: ServiceBindingList = {
      principal_id: "prn_owner_demo",
      items: [makeServiceBinding()],
      total: 1,
      next_cursor: null,
    };
    const disclosureList: DisclosureList = {
      principal_id: "prn_owner_demo",
      items: [makeDisclosureProposal()],
      pending_count: 1,
      total: 1,
      next_cursor: null,
    };

    const client = {
      listServices: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(status, `Auth failed (${status})`);
        }
        return serviceList;
      }),
      listDisclosures: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(status, `Auth failed (${status})`);
        }
        return disclosureList;
      }),
    } as unknown as ServicesPrivacyApiClient;

    const { result } = renderHook(() =>
      usePrivacyServices({
        client,
        roomId: "room_night_wire",
        autoLoad: true,
        onAuthorizationLost,
      }),
    );

    await waitFor(() => expect(result.current.services).toHaveLength(1));
    expect(result.current.disclosures).toHaveLength(1);
    expect(result.current.pendingDisclosureCount).toBe(1);
    expect(result.current.selectedBindingId).toBe("srv_brokerage_01");

    failAuth = true;
    await act(async () => {
      await result.current.refresh();
    });

    expect(result.current.services).toHaveLength(0);
    expect(result.current.servicesTotal).toBe(0);
    expect(result.current.selectedBindingId).toBeNull();
    expect(result.current.selectedService).toBeNull();
    expect(result.current.disclosures).toHaveLength(0);
    expect(result.current.pendingDisclosureCount).toBe(0);
    expect(result.current.error?.status).toBe(status);
    expect(onAuthorizationLost).toHaveBeenCalledWith(expectedReason);
  });

  it("discards late in-flight inspectMemory and saveMemory resolutions after 401/403 auth loss (F4)", async () => {
    const deferredInspect: { resolve?: (item: MemoryItem) => void } = {};
    const deferredCreate: { resolve?: (item: MemoryItem) => void } = {};
    let failAuth = false;

    const memoryList: MemoryList = {
      principal_id: "prn_owner_demo",
      items: [makeMemoryItem()],
      policy_version: 2,
      total: 1,
      next_cursor: null,
    };
    const suggestionList: MemorySuggestionList = {
      principal_id: "prn_owner_demo",
      items: [],
      pending_count: 0,
      total: 0,
      next_cursor: null,
    };
    const deletionList: DeletionStatusList = {
      principal_id: "prn_owner_demo",
      items: [],
      outstanding_count: 0,
      completed_count: 0,
      backup_retention_days: 14,
      backup_retention_notice: "14-day retention.",
      total: 0,
      next_cursor: null,
    };

    const client = {
      listMemories: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(401, "Unauthorized");
        }
        return memoryList;
      }),
      listSuggestions: vi.fn(async () => suggestionList),
      listDeletions: vi.fn(async () => deletionList),
      getRoomPrivacyPolicy: vi.fn(async () => makeRoomPrivacyPolicy()),
      getMemory: vi.fn(
        () =>
          new Promise<MemoryItem>((resolve) => {
            deferredInspect.resolve = resolve;
          }),
      ),
      createMemory: vi.fn(
        () =>
          new Promise<MemoryItem>((resolve) => {
            deferredCreate.resolve = resolve;
          }),
      ),
    } as unknown as MemoryPrivacyApiClient;

    const { result } = renderHook(() =>
      useMemoryControls({
        client,
        roomId: "room_night_wire",
        autoLoad: true,
      }),
    );

    await waitFor(() => expect(result.current.memories).toHaveLength(1));

    let inspectPromise: Promise<MemoryItem | null>;
    let savePromise: Promise<MemoryItem | null>;
    await act(async () => {
      inspectPromise = result.current.inspectMemory("mem_private_01");
      savePromise = result.current.saveMemory({
        subject: "Late saved memory",
        content: "Must not repopulate after 401.",
        scope: "user_private",
        idempotency_key: "mem_save_late_01",
      });
      failAuth = true;
      await result.current.refresh();
    });

    expect(result.current.memories).toHaveLength(0);
    expect(result.current.error?.status).toBe(401);

    await act(async () => {
      deferredInspect.resolve?.(makeMemoryItem({ revision: 5 }));
      deferredCreate.resolve?.(makeMemoryItem({ memory_id: "mem_late_02", revision: 1 }));
      await Promise.all([inspectPromise!, savePromise!]);
    });

    expect(result.current.memories).toHaveLength(0);
    expect(result.current.selectedMemoryId).toBeNull();
    expect(result.current.error?.status).toBe(401);
  });

  it("discards late in-flight inspectService resolutions after 401/403 auth loss (F5)", async () => {
    const deferredInspect: { resolve?: (binding: ServiceBinding) => void } = {};
    let failAuth = false;

    const serviceList: ServiceBindingList = {
      principal_id: "prn_owner_demo",
      items: [makeServiceBinding()],
      total: 1,
      next_cursor: null,
    };
    const disclosureList: DisclosureList = {
      principal_id: "prn_owner_demo",
      items: [],
      pending_count: 0,
      total: 0,
      next_cursor: null,
    };

    const client = {
      listServices: vi.fn(async () => {
        if (failAuth) {
          throw new ApiResponseError(403, "Forbidden");
        }
        return serviceList;
      }),
      listDisclosures: vi.fn(async () => disclosureList),
      getService: vi.fn(
        () =>
          new Promise<ServiceBinding>((resolve) => {
            deferredInspect.resolve = resolve;
          }),
      ),
    } as unknown as ServicesPrivacyApiClient;

    const { result } = renderHook(() =>
      usePrivacyServices({
        client,
        roomId: "room_night_wire",
        autoLoad: true,
      }),
    );

    await waitFor(() => expect(result.current.services).toHaveLength(1));

    let inspectPromise: Promise<ServiceBinding | null>;
    await act(async () => {
      inspectPromise = result.current.inspectService("srv_brokerage_01");
      failAuth = true;
      await result.current.refresh();
    });

    expect(result.current.services).toHaveLength(0);
    expect(result.current.error?.status).toBe(403);

    await act(async () => {
      deferredInspect.resolve?.(makeServiceBinding({ revision: 8 }));
      await inspectPromise!;
    });

    expect(result.current.services).toHaveLength(0);
    expect(result.current.selectedBindingId).toBeNull();
    expect(result.current.error?.status).toBe(403);
  });

  it("clears useLastRoom on 401/403 and principal switches, sends cache: no-store, and maps malformed 200 snapshots to error", async () => {
    const prefsAlice = {
      principal_id: "prn_alice",
      last_selected_room_id: "room_night_wire",
      last_selected_status: "available",
      unavailable_notice: null,
      revision: 3,
      updated_at: "2026-01-15T14:30:00Z",
    };

    // 1. Principal scoping: Alice's room is immediately cleared on switch to Bob (or null).
    const deferredBobPrefs: { resolve?: (res: Response) => void } = {};
    let prefCalls = 0;
    const fetchPrincipalSwitch = vi.fn<FetchImplementation>(async (input, init) => {
      expect(init?.cache).toBe("no-store");
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/v1/preferences") {
        prefCalls += 1;
        if (prefCalls === 1) {
          return jsonResponse(prefsAlice);
        }
        return new Promise<Response>((resolve) => {
          deferredBobPrefs.resolve = resolve;
        });
      }
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        return jsonResponse(snapshotFixture);
      }
      throw new Error(`Unexpected URL: ${url}`);
    });

    const { result, rerender } = renderHook(
      ({ principalId }: { readonly principalId: string | null }) =>
        useLastRoom({ principalId, fetchImplementation: fetchPrincipalSwitch }),
      { initialProps: { principalId: "prn_alice" as string | null } },
    );

    await waitFor(() => expect(result.current.status).toBe("ready"));
    expect(result.current.roomId).toBe("room_night_wire");

    // Switching to another principal must immediately drop Alice's roomId and snapshot.
    rerender({ principalId: "prn_bob" });
    expect(result.current.status).toBe("loading");
    expect(result.current.roomId).toBeNull();
    expect(result.current.snapshot).toBeNull();

    // Switching to null (signed out) immediately enters unauthorized with null roomId/snapshot.
    rerender({ principalId: null });
    expect(result.current.status).toBe("unauthorized");
    expect(result.current.roomId).toBeNull();
    expect(result.current.snapshot).toBeNull();

    // 2. HTTP 403 on snapshot transitions to unauthorized and calls onAuthorizationLost("forbidden").
    const onAuthLost = vi.fn();
    const fetch403Snapshot = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/v1/preferences") {
        return jsonResponse(prefsAlice);
      }
      return jsonResponse({ code: "forbidden" }, 403);
    });

    const { result: res403 } = renderHook(() =>
      useLastRoom({
        principalId: "prn_alice",
        fetchImplementation: fetch403Snapshot,
        onAuthorizationLost: onAuthLost,
      }),
    );

    await waitFor(() => expect(res403.current.status).toBe("unauthorized"));
    expect(res403.current.roomId).toBeNull();
    expect(res403.current.snapshot).toBeNull();
    expect(onAuthLost).toHaveBeenCalledWith("forbidden");

    // 3. HTTP 200 malformed snapshot JSON transitions to "error", NOT "unavailable".
    const fetchMalformed200 = vi.fn<FetchImplementation>(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/v1/preferences") {
        return jsonResponse(prefsAlice);
      }
      return new Response("{not valid json", {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    });

    const { result: resMalformed } = renderHook(() =>
      useLastRoom({
        fetchImplementation: fetchMalformed200,
      }),
    );

    await waitFor(() => expect(resMalformed.current.status).toBe("error"));
    expect(resMalformed.current.notice).toBe("The saved room could not be restored.");
  });
});

describe("Honest ToolReceiptCard cost and isolation presentation (TQ-134)", () => {
  it("displays 0.00 USD without fabricating (local) and renders dedicated Isolation metadata accurately", () => {
    const remoteZeroCostReceipt = makeReceipt({
      cost: {
        tokens_used: 180,
        duration_ms: 420,
        estimated_cost_micros: 0,
        currency: "USD",
        quota_bucket: "free-tier-remote",
      },
      isolation: {
        backend: "docker",
        network_egress: "brokered_allowlist",
        read_only_root_fs: true,
        limit_exceeded: null,
        vault_ref: "vlt_brokerage_01",
      },
    });

    const { container } = render(
      <ToolReceiptCard receipt={remoteZeroCostReceipt} botDisplayName="VIGIL" defaultExpanded />,
    );

    const text = container.textContent ?? "";
    expect(text).toContain("0.00 USD");
    expect(text).not.toContain("(local)");

    const costTerm = screen.getByText("Cost & quota");
    const costValue = costTerm.nextElementSibling?.textContent ?? "";
    expect(costValue).toContain("0.00 USD");
    expect(costValue).not.toContain("(local)");
    expect(costValue).toContain("180 tokens");
    expect(costValue).toContain("420 ms");
    expect(costValue).toContain("bucket free-tier-remote");

    const isolationTerm = screen.getByText("Isolation");
    const isolationValue = isolationTerm.nextElementSibling?.textContent ?? "";
    expect(isolationValue).toContain("docker");
    expect(isolationValue).toContain("egress: brokered_allowlist");
    expect(isolationValue).toContain("read-only root FS");
    expect(isolationValue).toContain("vault ref: vlt_brokerage_01");
  });

  it("formats positive costs accurately without altering Isolation metadata", () => {
    const paidReceipt = makeReceipt({
      cost: {
        tokens_used: 950,
        duration_ms: 1_450,
        estimated_cost_micros: 12_500,
        currency: "USD",
        quota_bucket: null,
      },
      isolation: {
        backend: "podman",
        network_egress: "none",
        read_only_root_fs: true,
        limit_exceeded: "timeout",
        vault_ref: null,
      },
    });

    render(<ToolReceiptCard receipt={paidReceipt} botDisplayName="VIGIL" defaultExpanded />);

    const costValue = screen.getByText("Cost & quota").nextElementSibling?.textContent ?? "";
    expect(costValue).toContain("0.0125 USD");
    expect(costValue).not.toContain("(local)");

    const isolationValue = screen.getByText("Isolation").nextElementSibling?.textContent ?? "";
    expect(isolationValue).toContain("podman");
    expect(isolationValue).toContain("egress: none");
    expect(isolationValue).toContain("read-only root FS");
    expect(isolationValue).toContain("limit exceeded: timeout");
  });
});
