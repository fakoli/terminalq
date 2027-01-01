import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { RoomMember, RoomPolicy } from "../src/api/rooms";
import { AddBotDialog } from "../src/components/AddBotDialog";
import { HandoffCard } from "../src/components/HandoffCard";
import { MessageBody } from "../src/components/MessageBody";
import { MessageThreadList } from "../src/components/MessageThreadList";
import {
  RoomComposer,
  type ComposerMember,
  type ComposerScenarioStarter,
} from "../src/components/RoomComposer";
import { TurnActivityBar } from "../src/components/TurnActivityBar";
import {
  useAddressingPreview,
  useRoomConversationFeed,
  type AddressingPreviewTransport,
  type BotRunCancelResult,
  type HandoffSummary,
  type ParentMessageSummary,
  type PrincipalSummary,
  type ResolvedRecipient,
  type RoomContribution,
  type RoomMessageCreateRequest,
  type RoomMessageCreateResult,
  type RoomMessagePreviewRequest,
  type RoomMessagePreviewResult,
  type RoomTurn,
  type TurnStatus,
} from "../src/hooks/useAddressingPreview";

afterEach(() => {
  cleanup();
});

it("highlights addressed handles without styling email addresses or inline code", () => {
  const { container } = render(<MessageBody body="ops@atlas (ask @atlas). @desk.team. `@quill`" />);
  const mentions = Array.from(container.querySelectorAll("[data-mention-token]"), el => el.textContent);
  expect(mentions).toEqual(["@atlas", "@desk.team"]);
});

const ROOM_ID = "room_night_wire";

const BASE_POLICY: RoomPolicy = {
  room_kind: "persistent",
  room_status: "active",
  reply_policy: {
    mode: "explicit_only",
    allow_broadcast: true,
    allow_handoffs: true,
    coordinator_principal_id: null,
  },
  execution_limits: {
    max_active_turns_per_bot: 1,
    max_bot_replies_per_message: 3,
    max_handoff_hops: 2,
    max_runs_per_turn: 6,
    max_tool_calls_per_turn: 12,
    token_budget: 24000,
    run_timeout_seconds: 60,
  },
  policy_revision: 4,
  roster_revision: 7,
  durable_memory_enabled: true,
  backup_excluded: false,
  shared_human_rooms_enabled: true,
};

const MEMBERS: readonly RoomMember[] = [
  {
    principal_id: "prn_owner_human",
    kind: "human",
    display_name: "Desk Owner",
    handle: "@owner",
    room_role: "owner",
    status: "active",
    history_visible_from_seq: 0,
    joined_at: "2026-01-10T09:00:00Z",
    removed_at: null,
    specialty: null,
  },
  {
    principal_id: "prn_reviewer_human",
    kind: "human",
    display_name: "Guest Reviewer",
    handle: "@reviewer",
    room_role: "viewer",
    status: "active",
    history_visible_from_seq: 5,
    joined_at: "2026-01-12T09:00:00Z",
    removed_at: null,
    specialty: null,
  },
  {
    principal_id: "prn_quill_bot",
    kind: "bot",
    display_name: "Quill Research",
    handle: "@quill",
    room_role: "member",
    status: "active",
    history_visible_from_seq: 0,
    joined_at: "2026-01-10T09:05:00Z",
    removed_at: null,
    specialty: "earnings and filings",
    availability_status: "available",
    availability_label: "Available",
    bot_disclosure: {
      operator_name: "TerminalQ Local Runtime",
      processing_destination: "local-loopback-synthetic",
      requested_capabilities: ["room.read", "room.dispatch"],
      effective_permissions: ["room.read", "room.dispatch"],
      personal_resource_access_granted: false,
      private_publish_permission_granted: false,
    },
  },
  {
    principal_id: "prn_vigil_bot",
    kind: "bot",
    display_name: "Vigil Risk",
    handle: "@vigil",
    room_role: "member",
    status: "active",
    history_visible_from_seq: 0,
    joined_at: "2026-01-10T09:05:00Z",
    removed_at: null,
    specialty: "mandate and exposure",
    availability_status: "available",
    availability_label: "Available",
    bot_disclosure: {
      operator_name: "TerminalQ Local Runtime",
      processing_destination: "local-loopback-synthetic",
      requested_capabilities: ["room.read", "room.dispatch"],
      effective_permissions: ["room.read", "room.dispatch"],
      personal_resource_access_granted: false,
      private_publish_permission_granted: false,
    },
  },
];

const PARTICIPANTS_BY_ID: Readonly<Record<string, PrincipalSummary>> = Object.fromEntries(
  MEMBERS.map((member) => [
    member.principal_id,
    {
      principal_id: member.principal_id,
      kind: member.kind,
      display_name: member.display_name,
      ...(member.handle ? { handle: member.handle } : {}),
    },
  ]),
);

const AUDIENCE_RECIPIENTS: readonly ResolvedRecipient[] = [
  {
    principal_id: "prn_owner_human",
    kind: "human",
    display_name: "Desk Owner",
    handle: "@owner",
    room_role: "owner",
    reason: "room_member",
    eligible_to_respond: false,
  },
  {
    principal_id: "prn_reviewer_human",
    kind: "human",
    display_name: "Guest Reviewer",
    handle: "@reviewer",
    room_role: "viewer",
    reason: "room_member",
    eligible_to_respond: false,
  },
  {
    principal_id: "prn_quill_bot",
    kind: "bot",
    display_name: "Quill Research",
    handle: "@quill",
    room_role: "member",
    reason: "room_member",
    eligible_to_respond: true,
  },
  {
    principal_id: "prn_vigil_bot",
    kind: "bot",
    display_name: "Vigil Risk",
    handle: "@vigil",
    room_role: "member",
    reason: "room_member",
    eligible_to_respond: true,
  },
];

const QUILL_RESPONDER: ResolvedRecipient = {
  principal_id: "prn_quill_bot",
  kind: "bot",
  display_name: "Quill Research",
  handle: "@quill",
  room_role: "member",
  reason: "mention",
  eligible_to_respond: true,
};

const VIGIL_RESPONDER: ResolvedRecipient = {
  principal_id: "prn_vigil_bot",
  kind: "bot",
  display_name: "Vigil Risk",
  handle: "@vigil",
  room_role: "member",
  reason: "broadcast",
  eligible_to_respond: true,
};

const STARTERS: readonly ComposerScenarioStarter[] = [
  {
    starter_id: "starter_q4_earnings",
    label: "Q4 earnings check",
    prompt: "@quill summarize Q4 margin trajectory and key filing risks",
  },
  {
    starter_id: "starter_exposure",
    label: "Mandate exposure",
    prompt: "@vigil verify single-name concentration against current mandate caps",
  },
];

function buildPreviewResult(
  overrides: Partial<RoomMessagePreviewResult> = {},
): RoomMessagePreviewResult {
  return {
    room_id: ROOM_ID,
    roster_revision: BASE_POLICY.roster_revision,
    policy_revision: BASE_POLICY.policy_revision,
    addressing_mode: "default_policy",
    audience: [...AUDIENCE_RECIPIENTS],
    responders: [QUILL_RESPONDER],
    ambiguous_mentions: [],
    broadcast_bound_exceeded: false,
    display_filter_ignored: true,
    estimated_bot_runs: 1,
    ...overrides,
  };
}

function buildCreateResult(body: string): RoomMessageCreateResult {
  return {
    contribution: {
      contribution_id: "ctb_human_new",
      room_id: ROOM_ID,
      order: 15,
      author: PARTICIPANTS_BY_ID.prn_owner_human!,
      kind: "message",
      title: "Question",
      summary: body,
      body,
      status: "filed",
      stance: null,
      revision: 1,
      created_at: "2026-01-15T15:00:00Z",
      evidence_ids: [],
    },
    room_revision: 9,
    watermark: {
      event_seq: 15,
      captured_at: "2026-01-15T15:00:00Z",
    },
    idempotent_replay: false,
  };
}

function buildTurn(status: TurnStatus, overrides: Partial<RoomTurn> = {}): RoomTurn {
  return {
    turn_id: "trn_q4_check",
    room_id: ROOM_ID,
    revision: 3,
    initiator_principal_id: "prn_owner_human",
    trigger_contribution_id: "ctb_root_1",
    root_contribution_id: "ctb_root_1",
    status,
    input_cutoff_seq: 10,
    policy_revision: 4,
    roster_revision: 7,
    planned_bot_principal_ids: ["prn_quill_bot", "prn_vigil_bot"],
    runs: [
      {
        run_id: "run_quill_1",
        turn_id: "trn_q4_check",
        room_id: ROOM_ID,
        bot_principal_id: "prn_quill_bot",
        bot_display_name: "Quill Research",
        status: status === "queued" ? "queued" : status === "running" ? "running" : "completed",
        revision: 2,
        execution_generation: 1,
        queue_position: status === "queued" ? 1 : null,
        parent_run_id: null,
        hop_depth: 0,
        input_cutoff_seq: 10,
        contribution_id: status === "complete" || status === "partial" ? "ctb_quill_1" : null,
        failure_reason: null,
        tool_calls_used: 1,
        tokens_used: 420,
        created_at: "2026-01-15T14:30:00Z",
      },
      {
        run_id: "run_vigil_2",
        turn_id: "trn_q4_check",
        room_id: ROOM_ID,
        bot_principal_id: "prn_vigil_bot",
        bot_display_name: "Vigil Risk",
        status:
          status === "awaiting_approval"
            ? "awaiting_approval"
            : status === "running"
              ? "running"
              : status === "cancelled"
                ? "cancelled"
                : status === "failed"
                  ? "failed"
                  : status === "partial"
                    ? "cancelled"
                    : status === "queued"
                      ? "queued"
                      : "completed",
        revision: 2,
        execution_generation: 1,
        queue_position: status === "queued" ? 2 : null,
        parent_run_id: "run_quill_1",
        hop_depth: 1,
        input_cutoff_seq: 10,
        contribution_id: status === "complete" ? "ctb_vigil_2" : null,
        failure_reason: status === "failed" ? "Adapter timeout after 60s" : null,
        tool_calls_used: 0,
        tokens_used: 180,
        created_at: "2026-01-15T14:30:05Z",
      },
    ],
    handoffs: [],
    missing_contributions: [],
    budget_usage: {
      bot_replies_used: 1,
      max_bot_replies: 3,
      max_hop_depth_used: 1,
      max_handoff_hops: 2,
      runs_used: 2,
      max_runs: 6,
      tool_calls_used: 1,
      max_tool_calls: 12,
      tokens_used: 600,
      token_budget: 24000,
      elapsed_ms: 1400,
      run_timeout_seconds: 60,
    },
    created_at: "2026-01-15T14:30:00Z",
    updated_at: "2026-01-15T14:30:10Z",
    settled_at: status === "complete" || status === "partial" || status === "failed" || status === "cancelled" ? "2026-01-15T14:30:10Z" : null,
    ...overrides,
  };
}

function createMockTransport(
  overrides: Partial<AddressingPreviewTransport> = {},
): AddressingPreviewTransport {
  return {
    previewMessage: vi.fn(async (_roomId, req: RoomMessagePreviewRequest) =>
      buildPreviewResult({
        addressing_mode: req.addressing.mode,
        responders:
          req.addressing.mode === "broadcast"
            ? [QUILL_RESPONDER, VIGIL_RESPONDER]
            : [QUILL_RESPONDER],
      }),
    ),
    createMessage: vi.fn(async (_roomId, req: RoomMessageCreateRequest) =>
      buildCreateResult(req.body),
    ),
    cancelTurn: vi.fn(async () => buildTurn("cancelled")),
    cancelBranch: vi.fn(async (_roomId, runId): Promise<BotRunCancelResult> => ({
      turn: buildTurn("partial"),
      cancelled_run_ids: [runId],
      unaffected_run_ids: ["run_quill_1"],
      invalidated_generation: 2,
      room_revision: 10,
    })),
    ...overrides,
  };
}

describe("useAddressingPreview hook", () => {
  it("fetches preview via fetchImplementation and validates cancelBranch/cancelTurn endpoints", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      expect(init?.method).toBe("POST");
      if (url.endsWith(`/rooms/${ROOM_ID}/messages/preview`)) {
        return new Response(JSON.stringify(buildPreviewResult()), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      if (url.endsWith(`/rooms/${ROOM_ID}/runs/run_vigil_2/cancel`)) {
        const result: BotRunCancelResult = {
          turn: buildTurn("partial"),
          cancelled_run_ids: ["run_vigil_2"],
          unaffected_run_ids: ["run_quill_1"],
          invalidated_generation: 2,
          room_revision: 10,
        };
        return new Response(JSON.stringify(result), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      if (url.endsWith(`/rooms/${ROOM_ID}/turns/trn_q4_check/cancel`)) {
        return new Response(JSON.stringify(buildTurn("cancelled")), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("Not Found", { status: 404 });
    });

    const { result } = renderHook(() =>
      useAddressingPreview({
        roomId: ROOM_ID,
        body: "@quill check margins",
        addressing: { mode: "default_policy", mention_handles: ["@quill"] },
        rosterRevision: 7,
        policyRevision: 4,
        fetchImplementation: fetchMock,
      }),
    );

    await waitFor(() => {
      expect(result.current.preview).not.toBeNull();
    });
    expect(result.current.preview?.audience).toHaveLength(4);
    expect(result.current.preview?.responders).toHaveLength(1);
    expect(result.current.canSend).toBe(true);

    const branchResult = await act(async () =>
      result.current.cancelBranch("run_vigil_2", { reason: "slow branch" }),
    );
    expect(branchResult?.cancelled_run_ids).toEqual(["run_vigil_2"]);
    expect(branchResult?.unaffected_run_ids).toEqual(["run_quill_1"]);

    const turnResult = await act(async () =>
      result.current.cancelTurn("trn_q4_check", { reason: "user stopped turn" }),
    );
    expect(turnResult?.status).toBe("cancelled");
  });

  it("ignores display filter changes without altering audience, responders, or re-fetching preview", async () => {
    const transport = createMockTransport();
    const { result, rerender } = renderHook(
      ({ filterIds }: { readonly filterIds: readonly string[] }) =>
        useAddressingPreview({
          roomId: ROOM_ID,
          body: "@quill check Q4",
          addressing: { mode: "default_policy", mention_handles: ["@quill"] },
          rosterRevision: 7,
          policyRevision: 4,
          activeDisplayFilterPrincipalIds: filterIds,
          transport,
        }),
      { initialProps: { filterIds: [] as readonly string[] } },
    );

    await waitFor(() => {
      expect(result.current.preview).not.toBeNull();
    });
    expect(transport.previewMessage).toHaveBeenCalledTimes(1);

    rerender({ filterIds: ["prn_vigil_bot"] });
    expect(transport.previewMessage).toHaveBeenCalledTimes(1);
    expect(result.current.preview?.responders.map((r) => r.principal_id)).toEqual([
      "prn_quill_bot",
    ]);
    expect(result.current.confirmationRequired).toBe(false);
  });

  it("invalidates preview on 409 stale_roster_revision while preserving draft and requesting confirmation", async () => {
    let previewCalls = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith(`/rooms/${ROOM_ID}/messages/preview`)) {
        previewCalls += 1;
        return new Response(
          JSON.stringify(
            buildPreviewResult({
              roster_revision: previewCalls === 1 ? 7 : 8,
            }),
          ),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (url.endsWith(`/rooms/${ROOM_ID}/messages`)) {
        return new Response(
          JSON.stringify({
            type: "https://terminalq.local/problems/room-conflict",
            title: "Conflict",
            status: 409,
            detail: "The room operation could not be completed because of a conflict.",
            code: "stale_roster_revision",
            instance: `/api/v1/rooms/${ROOM_ID}/messages`,
          }),
          { status: 409, headers: { "content-type": "application/problem+json" } },
        );
      }
      return new Response("Not Found", { status: 404 });
    });

    const { result } = renderHook(() =>
      useAddressingPreview({
        roomId: ROOM_ID,
        body: "@quill preserve this exact draft",
        addressing: { mode: "default_policy", mention_handles: ["@quill"] },
        rosterRevision: 7,
        policyRevision: 4,
        fetchImplementation: fetchMock,
      }),
    );

    await waitFor(() => {
      expect(result.current.canSend).toBe(true);
    });

    const sendRes = await act(async () => result.current.sendMessage());
    expect(sendRes).toBeNull();

    await waitFor(() => {
      expect(result.current.confirmationRequired).toBe(true);
      expect(result.current.invalidationReason).toBe("roster_changed");
    });
    expect(previewCalls).toBe(2);
  });
});

describe("RoomComposer", () => {
  it.each([
    ["Paragraph", "", "p"],
    ["Heading 1", "# ", "h3"],
    ["Heading 2", "## ", "h4"],
    ["Heading 3", "### ", "h5"],
  ])("uses the same %s style in the draft, preview and posted message", async (style, prefix, tag) => {
    const transport = createMockTransport();
    render(<RoomComposer roomId={ROOM_ID} roomTitle="Research" policy={BASE_POLICY}
      members={MEMBERS} transport={transport} />);
    const draft = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
    const initial = prefix ? "Outlook" : "### Outlook";
    fireEvent.change(draft, { target: { value: initial } });
    draft.setSelectionRange(0, initial.length);
    fireEvent.click(screen.getByRole("button", { name: "Format message" }));
    const option = screen.getByRole("option", { name: style }) as HTMLOptionElement;
    fireEvent.change(screen.getByLabelText("Heading style"), { target: { value: option.value } });
    expect(draft.value).toBe(prefix + "Outlook");
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    const preview = screen.getByRole("region", { name: "Message preview" });
    expect(preview.querySelector(tag)?.textContent).toBe("Outlook");
    const send = screen.getByRole("button", { name: "Send" });
    await waitFor(() => expect(send).not.toHaveProperty("disabled", true));
    fireEvent.click(send);
    await waitFor(() => expect(transport.createMessage).toHaveBeenCalledOnce());
    const { body } = vi.mocked(transport.createMessage).mock.calls[0]![1];
    expect(body).toBe(prefix + "Outlook");
    const posted = render(<MessageBody body={body} />);
    expect(posted.container.querySelector(tag)?.textContent).toBe("Outlook");
  });

  it("previews headings and exact values without executing markup or addressing code examples", async () => {
    const transport = createMockTransport();
    render(<RoomComposer roomId={ROOM_ID} roomTitle="Research" policy={BASE_POLICY}
      members={MEMBERS} transport={transport} />);
    const area = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
    const body = "Daily close\n\n**100.000012** and `example @desk`\n\n![note](https://example.invalid/a)\n\n<img src=x>\n\n[bad](javascript:void(0))";
    fireEvent.change(area, { target: { value: body } });
    area.setSelectionRange(0, 5);
    fireEvent.click(screen.getByRole("button", { name: "Format message" }));
    fireEvent.change(screen.getByLabelText("Heading style"), { target: { value: "## " } });
    expect(area.value).toBe("## " + body);
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    const preview = screen.getByRole("region", { name: "Message preview" });
    expect(within(preview).getByRole("heading", { name: "Daily close" })).toBeTruthy();
    expect(preview.querySelector("strong")?.textContent).toBe("100.000012");
    expect(preview.querySelector("code")?.textContent).toBe("example @desk");
    expect(preview.querySelector("img, a, script")).toBeNull();
    expect(transport.createMessage).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).not.toHaveProperty("disabled", true));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(transport.createMessage).toHaveBeenCalledTimes(1));
    const request = vi.mocked(transport.createMessage).mock.calls[0]![1];
    expect(request.body).toBe("## " + body);
    expect(request.addressing.mention_handles).toBeUndefined();
    expect(request.addressing.desk_convened).toBeUndefined();
  });

  it("focuses the draft and asks the author of a bot reply without changing the text", async () => {
    const transport = createMockTransport();
    render(<RoomComposer
      roomId={ROOM_ID}
      roomTitle="Research"
      policy={BASE_POLICY}
      members={MEMBERS}
      parentContributionId="ctb_quill_1"
      parentSummary={{
        contribution_id: "ctb_quill_1",
        root_contribution_id: "ctb_root",
        restricted_by_history_boundary: false,
        author: PARTICIPANTS_BY_ID.prn_quill_bot!,
      }}
      transport={transport}
    />);
    const textarea = screen.getByLabelText("Draft message");
    expect(document.activeElement).toBe(textarea);
    const body = "What changed?";
    fireEvent.change(textarea, { target: { value: body } });
    const send = screen.getByRole("button", { name: "Send" });
    await waitFor(() => expect(send).not.toHaveProperty("disabled", true));
    fireEvent.click(send);
    const target = expect.objectContaining({
      body,
      parent_contribution_id: "ctb_quill_1",
      addressing: expect.objectContaining({
        mode: "explicit_selection",
        selected_principal_ids: ["prn_quill_bot"],
      }),
    });
    await waitFor(() => expect(vi.mocked(transport.createMessage).mock.calls[0]?.[1]).toEqual(target));
    expect(vi.mocked(transport.previewMessage).mock.calls[0]?.[1]).toEqual(target);
  });

  it("shows room visibility beside Send, previews audience and responders separately, and populates scenario starters without sending", async () => {
    const transport = createMockTransport();
    const onMessageSent = vi.fn();

    render(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Night Wire"
        roomKind="persistent"
        policy={BASE_POLICY}
        members={MEMBERS}
        starters={STARTERS}
        activeDisplayFilterPrincipalIds={["prn_vigil_bot"]}
        transport={transport}
        onMessageSent={onMessageSent}
      />,
    );

    // Must NOT fire empty preview on mount (OpenAPI minLength: 1)
    expect(transport.previewMessage).not.toHaveBeenCalled();

    // Neutral room-scope visibility shown beside send action before draft is entered
    expect(
      screen.getByText(/Visible to members of Night Wire/i),
    ).toBeTruthy();

    // Wire filter reminder confirms display-only scope
    expect(
      screen.getByText(/Messages filtered · Audience and responders unchanged/i),
    ).toBeTruthy();

    // Clicking a scenario starter populates editable draft WITHOUT sending
    const starterBtn = screen.getByRole("button", { name: "Q4 earnings check" });
    fireEvent.click(starterBtn);

    const textarea = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
    expect(textarea.value).toBe("@quill summarize Q4 margin trajectory and key filing risks");
    expect(transport.createMessage).not.toHaveBeenCalled();

    // Open Room controls popover to inspect audience and expected responders previews
    fireEvent.click(screen.getByTestId("room-controls-button"));

    await waitFor(() => {
      expect(screen.getByLabelText("Audience preview").textContent).toContain("Desk Owner");
    });

    // Server-resolved audience count shown beside send action once preview resolves
    expect(
      screen.getByText(/Visible to 4 members in Night Wire \(persistent room\)/i),
    ).toBeTruthy();

    // Separate audience and expected responders previews
    const audienceSection = screen.getByLabelText("Audience preview");
    const respondersSection = screen.getByLabelText("Expected responders preview");
    expect(within(audienceSection).getByText(/Guest Reviewer/)).toBeTruthy();
    expect(within(respondersSection).getByText(/Quill Research/)).toBeTruthy();
    expect(within(respondersSection).queryByText(/Guest Reviewer/)).toBeNull();

    // User edits populated draft before sending
    fireEvent.change(textarea, {
      target: { value: "@quill summarize Q4 margin trajectory with YoY table" },
    });

    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Send" })).not.toHaveProperty("disabled", true);
    });

    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    await waitFor(() => {
      expect(transport.createMessage).toHaveBeenCalledTimes(1);
    });
    const sentReq = (transport.createMessage as ReturnType<typeof vi.fn>).mock.calls[0]![1] as RoomMessageCreateRequest;
    expect(sentReq.body).toBe("@quill summarize Q4 margin trajectory with YoY table");
    expect(sentReq.starter_id).toBe("starter_q4_earnings");
    expect(onMessageSent).toHaveBeenCalledTimes(1);
  });

  it("shows bounded Broadcast recipient list and requires explicit confirmation before submission", async () => {
    const transport = createMockTransport();

    render(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Night Wire"
        policy={BASE_POLICY}
        members={MEMBERS}
        transport={transport}
      />,
    );

    const textarea = screen.getByLabelText("Draft message");
    fireEvent.change(textarea, { target: { value: "Review Q4 guidance across the desk" } });

    fireEvent.click(screen.getByTestId("room-controls-button"));
    fireEvent.click(screen.getByRole("button", { name: "Broadcast" }));

    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Broadcast confirmation" })).toBeTruthy();
    });

    const broadcastRegion = screen.getByRole("region", { name: "Broadcast confirmation" });
    expect(within(broadcastRegion).getByText(/bounded to max 3 bot replies/i)).toBeTruthy();
    expect(within(broadcastRegion).getByText(/Quill Research/)).toBeTruthy();
    expect(within(broadcastRegion).getByText(/Vigil Risk/)).toBeTruthy();

    const sendButton = screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
    expect(sendButton.disabled).toBe(true);

    const confirmCheckbox = screen.getByRole("checkbox", {
      name: /Confirm broadcast to 2 responders/i,
    });
    fireEvent.click(confirmCheckbox);

    await waitFor(() => {
      expect(sendButton.disabled).toBe(false);
    });

    fireEvent.click(sendButton);
    await waitFor(() => {
      expect(transport.createMessage).toHaveBeenCalledTimes(1);
    });
    const sentReq = (transport.createMessage as ReturnType<typeof vi.fn>).mock.calls[0]![1] as RoomMessageCreateRequest;
    expect(sentReq.addressing.mode).toBe("broadcast");
    expect(sentReq.addressing.broadcast_confirmed).toBe(true);
  });

  it("invalidates preview on roster/policy change or ambiguous mention, preserves draft verbatim, and requests confirmation without silently broadening recipients", async () => {
    let rosterRev = 7;
    let ambiguous = false;
    const transport = createMockTransport({
      previewMessage: vi.fn(async (_roomId, req: RoomMessagePreviewRequest) =>
        buildPreviewResult({
          roster_revision: rosterRev,
          addressing_mode: req.addressing.mode,
          responders: ambiguous ? [] : [QUILL_RESPONDER],
          ambiguous_mentions: ambiguous ? ["@desk"] : [],
        }),
      ),
    });

    const { rerender } = render(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Night Wire"
        policy={BASE_POLICY}
        members={MEMBERS}
        transport={transport}
      />,
    );

    const textarea = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
    const verbatimDraft = "@quill check Q4 margin footnote 12";
    fireEvent.change(textarea, { target: { value: verbatimDraft } });

    await waitFor(() => {
      expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(
        false,
      );
    });

    // Simulate roster change before send
    rosterRev = 8;
    rerender(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Night Wire"
        policy={{ ...BASE_POLICY, roster_revision: 8 }}
        members={MEMBERS}
        transport={transport}
      />,
    );

    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toMatch(/Room roster changed before send/i);
    });
    // Draft preserved verbatim and Send blocked until confirmed
    expect(textarea.value).toBe(verbatimDraft);
    expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(true);

    // Explicit user confirmation re-enables Send without broadening responders
    fireEvent.click(screen.getByRole("button", { name: "Confirm updated preview" }));
    await waitFor(() => {
      expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(
        false,
      );
    });

    // Ambiguous mention invalidates preview, preserves draft verbatim, and blocks Send
    ambiguous = true;
    const ambiguousDraft = "@desk compare both positions";
    fireEvent.change(textarea, { target: { value: ambiguousDraft } });

    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toMatch(/Ambiguous mention \(@desk\)/i);
    });
    expect(textarea.value).toBe(ambiguousDraft);
    expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByRole("button", { name: "Confirm updated preview" })).toBeNull();
  });

  it("omits parent text and citations when replying to a history-restricted parent", async () => {
    const restrictedParent: ParentMessageSummary = {
      contribution_id: "ctb_old_1",
      root_contribution_id: "ctb_old_1",
      restricted_by_history_boundary: true,
      excerpt: "SECRET EXCERPT THAT MUST NOT RENDER",
    };
    const transport = createMockTransport({
      previewMessage: vi.fn(async () =>
        buildPreviewResult({ parent_summary: restrictedParent }),
      ),
    });

    render(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Night Wire"
        policy={BASE_POLICY}
        members={MEMBERS}
        parentContributionId="ctb_old_1"
        parentSummary={restrictedParent}
        transport={transport}
      />,
    );

    await waitFor(() => {
      expect(
        screen.getByText(/Replying to earlier message \(restricted by history boundary\)/i),
      ).toBeTruthy();
    });
    expect(screen.queryByText(/SECRET EXCERPT/i)).toBeNull();
  });
});

describe("MessageThreadList", () => {
  const ROOT_HUMAN: RoomContribution = {
    contribution_id: "ctb_root_1",
    room_id: ROOM_ID,
    order: 10,
    author: PARTICIPANTS_BY_ID.prn_owner_human!,
    kind: "message",
    title: "Q4 earnings check",
    summary: "Ask Quill about Q4 earnings",
    body: "@quill what drove the Q4 gross margin dip?",
    status: "filed",
    stance: null,
    revision: 1,
    created_at: "2026-01-15T14:30:00Z",
    evidence_ids: [],
    root_contribution_id: "ctb_root_1",
    parent_contribution_id: null,
  };

  const QUILL_DISPATCH: RoomContribution = {
    contribution_id: "ctb_quill_1",
    room_id: ROOM_ID,
    order: 11,
    author: PARTICIPANTS_BY_ID.prn_quill_bot!,
    kind: "dispatch",
    title: "Q4 gross margin filing breakdown",
    summary: "Mix shift accounted for 90 bps of compression.",
    body: "Product mix shift toward hardware reduced gross margin by 90 bps in Q4.",
    status: "filed",
    stance: "supports",
    revision: 1,
    created_at: "2026-01-15T14:30:04Z",
    evidence_ids: ["evd_10k_q4"],
    latency_display: "4s",
    root_contribution_id: "ctb_root_1",
    parent_contribution_id: "ctb_root_1",
    turn_id: "trn_q4_check",
  };

  const VIGIL_DISSENT_REPLY: RoomContribution = {
    contribution_id: "ctb_vigil_2",
    room_id: ROOM_ID,
    order: 12,
    author: PARTICIPANTS_BY_ID.prn_vigil_bot!,
    kind: "dispatch",
    title: "Exposure concentration risk",
    summary: "Position exceeds single-name cap.",
    body: "Even with margin stabilization, current exposure breaches the 15% mandate cap.",
    status: "filed",
    stance: "challenges",
    dissent: true,
    revision: 1,
    created_at: "2026-01-15T14:30:08Z",
    evidence_ids: ["evd_mandate_cap"],
    latency_display: "8s",
    root_contribution_id: "ctb_root_1",
    // Replies directly to QUILL_DISPATCH, but must still render at one visible reply level!
    parent_contribution_id: "ctb_quill_1",
    turn_id: "trn_q4_check",
  };

  const RESTRICTED_CHILD: RoomContribution = {
    contribution_id: "ctb_after_boundary",
    room_id: ROOM_ID,
    order: 13,
    author: PARTICIPANTS_BY_ID.prn_owner_human!,
    kind: "message",
    title: "Follow-up",
    summary: "Follow-up to earlier message",
    body: "Following up on the earlier thread.",
    status: "filed",
    stance: null,
    revision: 1,
    created_at: "2026-01-15T14:35:00Z",
    evidence_ids: [],
    root_contribution_id: "ctb_hidden_0",
    parent_contribution_id: "ctb_hidden_0",
  };

  it("renders human messages as compact rows, bot dispatches grouped under trigger in filing order at one reply level, and omits restricted parent text/citations", () => {
    const parentSummariesById: Readonly<Record<string, ParentMessageSummary>> = {
      ctb_hidden_0: {
        contribution_id: "ctb_hidden_0",
        root_contribution_id: "ctb_hidden_0",
        restricted_by_history_boundary: true,
        excerpt: "RESTRICTED PARENT TEXT MUST NOT APPEAR",
      },
    };

    render(
      <MessageThreadList
        // Pass out of order to verify filing-order sorting
        contributions={[VIGIL_DISSENT_REPLY, RESTRICTED_CHILD, QUILL_DISPATCH, ROOT_HUMAN]}
        parentSummariesById={parentSummariesById}
        participantsById={PARTICIPANTS_BY_ID}
        historyVisibleFromSeq={10}
      />,
    );

    const rootEl = document.querySelector('[data-contribution-id="ctb_root_1"]') as HTMLElement;
    const quillEl = document.querySelector('[data-contribution-id="ctb_quill_1"]') as HTMLElement;
    const vigilEl = document.querySelector('[data-contribution-id="ctb_vigil_2"]') as HTMLElement;

    expect(rootEl.getAttribute("data-row-kind")).toBe("human-message");
    expect(rootEl.getAttribute("data-reply-level")).toBe("0");

    expect(quillEl.getAttribute("data-row-kind")).toBe("bot-dispatch");
    expect(quillEl.getAttribute("data-reply-level")).toBe("1");

    // Deep reply renders flat at level 1 under root with immediate parent link to Quill
    expect(vigilEl.getAttribute("data-row-kind")).toBe("bot-dispatch");
    expect(vigilEl.getAttribute("data-reply-level")).toBe("1");
    expect(vigilEl.getAttribute("data-dissent")).toBe("true");
    expect(within(vigilEl).getByText("Dissent")).toBeTruthy();

    // Verify filing order inside the level-1 reply list
    const replyItems = document.querySelectorAll('[data-reply-list-level="1"] > li > article');
    expect(Array.from(replyItems).map((el) => el.getAttribute("data-contribution-id"))).toEqual([
      "ctb_quill_1",
      "ctb_vigil_2",
    ]);

    // Immediate parent link focuses parent contribution when clicked
    const parentLink = within(vigilEl).getByRole("button", {
      name: /In reply to Quill Research: Q4 gross margin filing breakdown/i,
    });
    fireEvent.click(parentLink);
    expect(document.activeElement).toBe(quillEl);

    // Restricted parent omits text and citations
    const restrictedChildEl = document.querySelector(
      '[data-contribution-id="ctb_after_boundary"]',
    ) as HTMLElement;
    expect(
      within(restrictedChildEl).getByText(
        /In reply to earlier message \(restricted by history boundary\)/i,
      ),
    ).toBeTruthy();
    expect(screen.queryByText(/RESTRICTED PARENT TEXT/i)).toBeNull();
  });

  it("renders TurnActivityBar for turns triggered by level-1 replies and preserves keyboard navigation for reply-matched roots under display filter", () => {
    const replyTurn = buildTurn("running", {
      turn_id: "trn_reply_followup",
      trigger_contribution_id: "ctb_quill_1",
      root_contribution_id: "ctb_root_1",
    });

    render(
      <MessageThreadList
        contributions={[ROOT_HUMAN, QUILL_DISPATCH, VIGIL_DISSENT_REPLY]}
        turns={[replyTurn]}
        participantsById={PARTICIPANTS_BY_ID}
        filterPrincipalIds={["prn_quill_bot"]}
      />,
    );

    // Turn triggered by level-1 reply is rendered
    expect(document.querySelector('[data-turn-id="trn_reply_followup"]')).not.toBeNull();

    // Keyboard ArrowDown from reply-matched human root moves focus to visible reply
    const rootEl = document.querySelector('[data-contribution-id="ctb_root_1"]') as HTMLElement;
    const quillEl = document.querySelector('[data-contribution-id="ctb_quill_1"]') as HTMLElement;
    rootEl.focus();
    fireEvent.keyDown(rootEl, { key: "ArrowDown" });
    expect(document.activeElement).toBe(quillEl);
  });
});

describe("HandoffCard", () => {
  it("displays requester, target, task, parent run, originating message, linked result, and cycle/limit rejection", () => {
    const completedHandoff: HandoffSummary = {
      handoff_id: "hof_1",
      turn_id: "trn_q4_check",
      room_id: ROOM_ID,
      requester_principal_id: "prn_quill_bot",
      target_principal_id: "prn_vigil_bot",
      task: "Check single-name concentration exposure after Q4 margin dip",
      parent_run_id: "run_quill_1",
      originating_message_id: "ctb_root_1",
      child_run_id: "run_vigil_2",
      result_contribution_id: "ctb_vigil_2",
      hop_depth: 1,
      status: "completed",
      rejection_reason: null,
      created_at: "2026-01-15T14:30:05Z",
    };

    const rejectedHandoff: HandoffSummary = {
      handoff_id: "hof_2",
      turn_id: "trn_q4_check",
      room_id: ROOM_ID,
      requester_principal_id: "prn_vigil_bot",
      target_principal_id: "prn_quill_bot",
      task: "Loop back to Quill for second pass",
      parent_run_id: "run_vigil_2",
      originating_message_id: "ctb_root_1",
      child_run_id: null,
      result_contribution_id: null,
      hop_depth: 2,
      status: "rejected",
      rejection_reason: "Cycle rejected: prn_quill_bot already participated in this handoff chain",
      created_at: "2026-01-15T14:30:09Z",
    };

    const onSelectMessage = vi.fn();
    const onSelectResult = vi.fn();

    render(
      <div>
        <HandoffCard
          handoff={completedHandoff}
          participantsById={PARTICIPANTS_BY_ID}
          onSelectMessage={onSelectMessage}
          onSelectResult={onSelectResult}
        />
        <HandoffCard handoff={rejectedHandoff} participantsById={PARTICIPANTS_BY_ID} />
      </div>,
    );

    const card1 = document.querySelector('[data-handoff-id="hof_1"]') as HTMLElement;
    expect(within(card1).getByText(/Quill Research \(@quill\)/)).toBeTruthy();
    expect(within(card1).getByText(/Vigil Risk \(@vigil\)/)).toBeTruthy();
    expect(within(card1).getByText(/Check single-name concentration exposure/)).toBeTruthy();
    expect(within(card1).getByText("run_quill_1")).toBeTruthy();
    expect(within(card1).getByText("Completed")).toBeTruthy();

    fireEvent.click(within(card1).getByRole("button", { name: "ctb_root_1" }));
    expect(onSelectMessage).toHaveBeenCalledWith("ctb_root_1");

    fireEvent.click(within(card1).getByRole("button", { name: "ctb_vigil_2" }));
    expect(onSelectResult).toHaveBeenCalledWith("ctb_vigil_2");

    const card2 = document.querySelector('[data-handoff-id="hof_2"]') as HTMLElement;
    expect(within(card2).getByText("Rejected")).toBeTruthy();
    expect(
      within(card2).getByText(/Cycle rejected: prn_quill_bot already participated/i),
    ).toBeTruthy();
    expect(within(card2).getByText(/No result \(handoff rejected\)/i)).toBeTruthy();
  });
});

describe("TurnActivityBar", () => {
  it("names a direct reply and stops only the chosen request", () => {
    const onCancelTurn = vi.fn();
    const turn = buildTurn("running");
    const turns = turn.runs.map(run => ({
      ...turn, turn_id: `trn_${run.bot_principal_id}`, runs: [{ ...run, status: "running" as const }],
      planned_bot_principal_ids: [run.bot_principal_id],
    }));
    render(<>{turns.map(request => (
      <TurnActivityBar key={request.turn_id} compactChat turn={request}
        participantsById={PARTICIPANTS_BY_ID} onCancelTurn={onCancelTurn} />
    ))}</>);
    const reply = "Vigil Risk’s reply to Desk Owner at 14:30:00 UTC";
    expect(screen.getByRole("region", { name: `${reply} (Running)` })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: `Stop ${reply}` }));
    expect(onCancelTurn).toHaveBeenCalledExactlyOnceWith("trn_prn_vigil_bot");
  });

  it("invokes Stop branch and Cancel request independently", () => {
    const onStopBranch = vi.fn();
    const onCancelTurn = vi.fn();

    render(
      <TurnActivityBar
        turn={buildTurn("running")}
        onStopBranch={onStopBranch}
        onCancelTurn={onCancelTurn}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Stop branch for Vigil Risk" }));
    expect(onStopBranch).toHaveBeenCalledWith("run_vigil_2", "trn_q4_check");
    expect(onCancelTurn).not.toHaveBeenCalled();

    const activity = screen.getByRole("region", { name: "Activity for request at 14:30:00 UTC (Running)" });
    fireEvent.click(within(activity).getByRole("button", { name: "Cancel request at 14:30:00 UTC" }));
    expect(onCancelTurn).toHaveBeenCalledWith("trn_q4_check");
  });

  it("renders all 7 turn outcomes in words and displays missing voices", () => {
    const cases: readonly { readonly status: TurnStatus; readonly label: string }[] = [
      { status: "queued", label: "Queued" },
      { status: "running", label: "Running" },
      { status: "awaiting_approval", label: "Awaiting approval" },
      { status: "complete", label: "Complete" },
      { status: "partial", label: "Partial" },
      { status: "failed", label: "Failed" },
      { status: "cancelled", label: "Cancelled" },
    ];

    for (const testCase of cases) {
      cleanup();
      render(
        <TurnActivityBar
          turn={buildTurn(testCase.status, {
            missing_contributions:
              testCase.status === "partial"
                ? [
                    {
                      principal_id: "prn_vigil_bot",
                      display_name: "Vigil Risk",
                      reason: "cancelled",
                      detail: "Stopped by operator before publication.",
                    },
                  ]
                : [],
          })}
        />,
      );

      const statusBadge = document.querySelector(
        `[data-turn-status-label="${testCase.status}"]`,
      ) as HTMLElement;
      expect(statusBadge.textContent).toBe(testCase.label);

      if (testCase.status === "partial") {
        const missingBox = screen.getByRole("status", { name: "Missing voices" });
        expect(within(missingBox).getByText(/Vigil Risk/)).toBeTruthy();
        expect(within(missingBox).getByText(/Cancelled/)).toBeTruthy();
        expect(
          within(missingBox).getByText(/Stopped by operator before publication\./),
        ).toBeTruthy();
      }
    }
  });

  it("validates Rust RoomTurn and Contribution payloads including PRD-09 thread fields without ApiPayloadError", async () => {
    const rustPreview = buildPreviewResult({
      room_id: "room_private_desk",
      roster_revision: 1,
      policy_revision: 1,
      addressing_mode: "default_policy",
    });
    const rustCreateResponse = {
      contribution: {
        contribution_id: "cnt_live_1",
        room_id: "room_private_desk",
        order: 1,
        author: {
          principal_id: "prn_local_owner",
          kind: "human",
          display_name: "Local Owner",
          handle: "@owner",
        },
        kind: "message",
        title: "",
        summary: "",
        body: "Hello all @mara",
        status: "filed",
        stance: null,
        revision: 1,
        created_at: "2026-12-27T07:40:00Z",
        evidence_ids: [],
        root_contribution_id: null,
        parent_contribution_id: null,
        audience: [],
        addressed_principal_ids: ["prn_mara_bot"],
        turn_id: "turn_live_1",
        bot_run_id: null,
        pinned_by_me: false,
        pinned_in_room: false,
        in_collapsed_thread: false,
        linked_briefing_artifact_id: null,
      },
      turn: {
        turn_id: "turn_live_1",
        room_id: "room_private_desk",
        revision: 1,
        initiator_principal_id: "prn_local_owner",
        trigger_contribution_id: "cnt_live_1",
        root_contribution_id: "cnt_live_1",
        status: "queued",
        input_cutoff_seq: 1,
        policy_revision: 1,
        roster_revision: 1,
        mandate_version_id: null,
        rebrief_of_artifact_id: null,
        planned_bot_principal_ids: ["prn_mara_bot"],
        runs: [],
        handoffs: [],
        missing_contributions: [],
        budget_usage: {
          bot_replies_used: 1,
          max_bot_replies: 5,
          max_hop_depth_used: 0,
          max_handoff_hops: 1,
          runs_used: 1,
          max_runs: 5,
          tool_calls_used: 0,
          max_tool_calls: 10,
          tokens_used: 0,
          token_budget: 32000,
          elapsed_ms: 0,
          run_timeout_seconds: 60,
        },
        coordinator_synthesis_contribution_id: null,
        created_at: "2026-12-27T07:40:00Z",
        updated_at: "2026-12-27T07:40:00Z",
        settled_at: null,
        wall_time_ms: 0,
        convened_display: "Convened in 0.0s",
        thread_summary: {
          turn_id: "turn_live_1",
          trigger_contribution_id: "cnt_live_1",
          synthesis_contribution_id: null,
          briefing_artifact_id: null,
          participant_marks: [
            {
              principal_id: "prn_mara_bot",
              callsign: "MARA",
              mark: "M",
              dissent: false,
            },
          ],
          reply_count: 0,
          handoff_count: 0,
          dissent_count: 0,
          wall_time_ms: 0,
          convened_display: "Convened in 0.0s",
          summary_label: "0 specialist replies",
          status: "queued",
          default_collapsed: true,
          dispatch_contribution_ids: [],
        },
      },
      room_revision: 2,
      watermark: {
        event_seq: 4,
        captured_at: "2026-12-27T07:40:00Z",
      },
      idempotent_replay: false,
    };

    const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.endsWith("/messages/preview")) {
        return new Response(JSON.stringify(rustPreview), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response(JSON.stringify(rustCreateResponse), {
        status: 201,
        headers: { "content-type": "application/json" },
      });
    });

    const { result } = renderHook(() =>
      useAddressingPreview({
        roomId: "room_private_desk",
        body: "Hello all @mara",
        addressing: { mode: "default_policy", mention_handles: ["@mara"] },
        rosterRevision: 1,
        policyRevision: 1,
        fetchImplementation: fetchImpl,
      }),
    );

    await waitFor(() => expect(result.current.canSend).toBe(true));

    let created: RoomMessageCreateResult | null = null;
    await act(async () => {
      created = await result.current.sendMessage();
    });
    expect(result.current.error).toBeNull();
    expect(created).not.toBeNull();
    expect(created!.contribution.contribution_id).toBe("cnt_live_1");
    expect(created!.turn?.wall_time_ms).toBe(0);
  });

  it("shows @ mention autocomplete with bot descriptions in RoomComposer and inserts the chosen handle", async () => {
    const membersWithDescriptions: readonly ComposerMember[] = [
      {
        principal_id: "prn_owner",
        kind: "human",
        display_name: "Local Owner",
        handle: "@owner",
        room_role: "owner",
        status: "active",
      },
      {
        principal_id: "prn_mara_bot",
        kind: "bot",
        display_name: "Mara",
        handle: "@mara",
        room_role: "member",
        status: "active",
        description: "Macro Strategist — Tracks rates, liquidity, and regime shifts",
      },
      {
        principal_id: "prn_vigil_bot",
        kind: "bot",
        display_name: "Vigil",
        handle: "@vigil",
        room_role: "member",
        status: "active",
        description: "Risk Officer — Evaluates drawdowns and concentration risk",
      },
    ];

    const transport = createMockTransport();

    render(
      <RoomComposer
        roomId="room_private_desk"
        roomTitle="Private Desk"
        policy={BASE_POLICY}
        members={membersWithDescriptions}
        transport={transport}
      />,
    );

    const textarea = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "Hello @ma", selectionStart: 9 } });

    const popover = screen.getByTestId("composer-mention-popover");
    expect(within(popover).getByText("@mara")).toBeTruthy();
    expect(
      within(popover).getByText(/Macro Strategist — Tracks rates, liquidity, and regime shifts/),
    ).toBeTruthy();
    expect(within(popover).queryByText("@vigil")).toBeNull();

    fireEvent.click(within(popover).getByRole("option", { name: /@mara/i }));
    expect(textarea.value).toBe("Hello @mara ");
  });

  it("ignores recordCreatedMessage when useRoomConversationFeed is disabled (night_wire rooms)", () => {
    const { result } = renderHook(() =>
      useRoomConversationFeed({
        roomId: "room_night_wire",
        enabled: false,
      }),
    );

    act(() => {
      result.current.recordCreatedMessage({
        contribution: buildCreateResult("Keep night wire history intact").contribution,
      });
    });

    expect(result.current.loadedRoomId).toBeNull();
    expect(result.current.contributions).toHaveLength(0);
  });

  it("refreshes general-room messages in launcher mode when another tab posts out of band", async () => {
    vi.useFakeTimers();
    try {
      let messagesCalls = 0;
      const outOfBand = buildCreateResult("Posted from another launcher window").contribution;
      const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/messages")) {
          messagesCalls += 1;
          return new Response(
            JSON.stringify({
              room_id: "room_general_1",
              items: messagesCalls >= 2 ? [outOfBand] : [],
              history_visible_from_seq: 0,
              total_visible: messagesCalls >= 2 ? 1 : 0,
              watermark: {
                event_seq: messagesCalls >= 2 ? 1 : 0,
                captured_at: "2026-12-31T17:00:00Z",
              },
              next_cursor: null,
            }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          );
        }
        return new Response(
          JSON.stringify({
            room_id: "room_general_1",
            turns: [],
            watermark: {
              event_seq: 0,
              captured_at: "2026-12-31T17:00:00Z",
            },
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      });

      const { result } = renderHook(() =>
        useRoomConversationFeed({
          roomId: "room_general_1",
          enabled: true,
          fetchImplementation: fetchMock as unknown as typeof fetch,
          activePollMs: 1500,
        }),
      );

      await act(async () => {
        await Promise.resolve();
      });
      expect(result.current.contributions).toHaveLength(0);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(2000);
      });
      expect(result.current.contributions).toHaveLength(1);
      expect(result.current.contributions[0]?.body).toBe("Posted from another launcher window");
    } finally {
      vi.useRealTimers();
    }
  });

  it("renders green-up/red-down trend icons, bundled Twemoji SVGs, callout cards, and leaves code literal", () => {
    const body = [
      "### Earnings & Risk Snapshot 📊",
      "",
      "- **NVDA** :up: +3.4% on stronger gross margin ✅",
      "- **AMD** 📉 -1.8% into guidance ⚠️",
      "- **Cash** :flat: unchanged 📄",
      "",
      "> [!RISK] Supply-chain concentration remains unhedged.",
      "",
      "- [x] Verified 10-Q figures",
      "- [ ] Review Q4 outlook",
      "",
      "Literal code stays raw: `:up: 📈 :down:`",
    ].join("\n");

    const { container } = render(<MessageBody body={body} />);
    expect(container.querySelector('[data-trend-icon="up"]')).not.toBeNull();
    expect(container.querySelector('[data-trend-icon="down"]')).not.toBeNull();
    expect(container.querySelector('[data-trend-icon="flat"]')).not.toBeNull();
    expect(container.querySelector('[data-emoji-id="chart"]')).not.toBeNull();
    expect(container.querySelector('[data-emoji-id="check"]')).not.toBeNull();
    expect(container.querySelector('[data-emoji-id="warn"]')).not.toBeNull();
    expect(container.querySelector('[data-emoji-id="filing"]')).not.toBeNull();
    expect(container.querySelector('[data-callout-kind="risk"]')).not.toBeNull();
    expect(container.querySelectorAll(".tq-task-box.is-checked")).toHaveLength(1);
    expect(container.querySelectorAll(".tq-task-box")).toHaveLength(2);
    expect(container.querySelector("code")?.textContent).toBe(":up: 📈 :down:");
  });

  it("lets operators choose bot characters in AddBotDialog library and custom creation", () => {
    const onSelectBotAvatar = vi.fn();
    const onCreateBot = vi.fn();

    render(
      <AddBotDialog
        open
        roomTitle="Private Desk"
        bots={[
          {
            bot_id: "bot_mara",
            principal_id: "prn_mara_bot",
            status: "active",
            display_name: "Mara",
            role: "Macro Strategist",
            instructions_summary: "Tracks rates and cross-asset regimes.",
            model_id: "NemoChonk-Nano-95B-A7B-Preview",
            provider_alias: "local",
            declared_capabilities: ["room.read", "room.dispatch"],
          },
        ]}
        activeMemberPrincipalIds={[]}
        defaultModelId="NemoChonk-Nano-95B-A7B-Preview"
        onSelectBotAvatar={onSelectBotAvatar}
        onClose={vi.fn()}
        onAddBotToRoom={vi.fn()}
        onCreateBot={onCreateBot}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Use Sentinel character for Mara" }));
    expect(onSelectBotAvatar).toHaveBeenCalledWith("prn_mara_bot", "vigil");

    fireEvent.click(screen.getByRole("button", { name: /Create bot/i }));
    const picker = screen.getByTestId("bot-character-picker");
    fireEvent.click(within(picker).getByRole("radio", { name: /Archivist/i }));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Filings Desk" } });
    fireEvent.change(screen.getByLabelText("Role"), { target: { value: "SEC analyst" } });
    fireEvent.change(screen.getByLabelText("Instructions"), {
      target: { value: "Summarize 10-K filings concisely." },
    });
    fireEvent.click(screen.getByTestId("submit-create-bot-button"));

    expect(onCreateBot).toHaveBeenCalledWith(
      expect.objectContaining({
        display_name: "Filings Desk",
        avatar_character: "quill",
      }),
    );
  });

  it("renders direct 1-on-1 bot replies flush inline like Slack without collapsing or showing completed telemetry chrome", () => {
    const humanPrompt = {
      contribution_id: "ctb_direct_q",
      room_id: ROOM_ID,
      order: 1,
      author: PARTICIPANTS_BY_ID.prn_owner_human!,
      kind: "message" as const,
      title: "",
      summary: "",
      body: "What is the ticker for Pinterest?",
      status: "filed" as const,
      stance: null,
      revision: 1,
      created_at: "2026-01-15T15:00:00Z",
      evidence_ids: [],
      root_contribution_id: "ctb_direct_q",
      parent_contribution_id: null,
      turn_id: "trn_direct_1",
      bot_run_id: null,
    };

    const botReply = {
      contribution_id: "ctb_direct_a",
      room_id: ROOM_ID,
      order: 2,
      author: PARTICIPANTS_BY_ID.prn_quill_bot!,
      kind: "dispatch" as const,
      title: "Quill Research Dispatch",
      summary: "Pinterest trades under PINS.",
      body: "Pinterest trades under PINS.",
      status: "filed" as const,
      stance: null,
      revision: 1,
      created_at: "2026-01-15T15:00:04Z",
      evidence_ids: [],
      root_contribution_id: "ctb_direct_q",
      parent_contribution_id: "ctb_direct_q",
      turn_id: "trn_direct_1",
      bot_run_id: "run_direct_1",
    };

    const runningTurn: RoomTurn = {
      ...buildTurn("running", {
        turn_id: "trn_direct_1",
        trigger_contribution_id: "ctb_direct_q",
        root_contribution_id: "ctb_direct_q",
        planned_bot_principal_ids: ["prn_quill_bot"],
        runs: [
          {
            run_id: "run_direct_1",
            turn_id: "trn_direct_1",
            room_id: ROOM_ID,
            bot_principal_id: "prn_quill_bot",
            bot_display_name: "Quill Research",
            status: "running",
            revision: 1,
            execution_generation: 1,
            hop_depth: 0,
            input_cutoff_seq: 1,
            tool_calls_used: 0,
            tokens_used: 0,
            created_at: "2026-01-15T15:00:00Z",
          },
        ],
        handoffs: [],
      }),
    };

    const { rerender } = render(
      <MessageThreadList
        contributions={[humanPrompt]}
        turns={[runningTurn]}
        participantsById={PARTICIPANTS_BY_ID}
      />,
    );

    // While running, shows compact Slack-style thinking indicator (not a collapsed thread).
    expect(document.querySelector('[data-collapsed-thread="true"]')).toBeNull();
    expect(screen.getByText(/Thinking…/i)).toBeTruthy();

    // Once completed and inline reply is visible, hides redundant completed turn chrome and generic "Dispatch" heading.
    const completedTurn: RoomTurn = {
      ...runningTurn,
      status: "complete",
      runs: [
        {
          ...runningTurn.runs[0]!,
          status: "completed",
          contribution_id: "ctb_direct_a",
        },
      ],
    };

    rerender(
      <MessageThreadList
        contributions={[humanPrompt, botReply]}
        turns={[completedTurn]}
        participantsById={PARTICIPANTS_BY_ID}
      />,
    );

    expect(document.querySelector('[data-collapsed-thread="true"]')).toBeNull();
    expect(document.querySelector('[data-turn-id="trn_direct_1"]')).toBeNull();
    expect(screen.getByText("Pinterest trades under PINS.")).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Quill Research Dispatch" })).toBeNull();
  });

  it("supports quick @desk insertion and room-owner Desk Chief selection in RoomComposer", async () => {
    const onUpdateReplyPolicy = vi.fn().mockResolvedValue(undefined);
    const transport = {
      previewMessage: vi.fn().mockResolvedValue({
        room_id: "rm_desk",
        roster_revision: 1,
        policy_revision: 1,
        addressing_mode: "default_policy" as const,
        audience: [],
        responders: [],
        ambiguous_mentions: [],
        broadcast_bound_exceeded: false,
        display_filter_ignored: true as const,
        estimated_bot_runs: 1,
      }),
      createMessage: vi.fn(),
    };
    const deskPolicy = {
      room_kind: "persistent" as const,
      room_status: "active" as const,
      reply_policy: {
        mode: "coordinator_opt_in" as const,
        coordinator_principal_id: "prn_bot_a",
        allow_broadcast: true,
        allow_handoffs: true,
      },
      execution_limits: { max_bot_replies_per_message: 4 },
      policy_revision: 1,
      roster_revision: 1,
    };
    const deskMembers = [
      {
        principal_id: "prn_owner",
        kind: "human" as const,
        display_name: "Owner",
        room_role: "owner" as const,
        status: "active" as const,
      },
      {
        principal_id: "prn_bot_a",
        kind: "bot" as const,
        display_name: "Atlas",
        handle: "@atlas",
        room_role: "member" as const,
        status: "active" as const,
      },
      {
        principal_id: "prn_bot_b",
        kind: "bot" as const,
        display_name: "Mara",
        handle: "@mara",
        room_role: "member" as const,
        status: "active" as const,
      },
    ];

    render(
      <RoomComposer
        roomId="rm_desk"
        roomTitle="Dev Lounge"
        policy={deskPolicy}
        members={deskMembers}
        canManageDeskChief
        onUpdateReplyPolicy={onUpdateReplyPolicy}
        transport={transport}
      />,
    );

    expect(screen.getByText("Desk Chief · Atlas")).toBeTruthy();
    fireEvent.click(screen.getByTestId("composer-desk-swarm-btn"));
    expect((screen.getByLabelText("Draft message") as HTMLTextAreaElement).value).toBe("@desk ");
    expect(screen.getByText("@desk swarm · Atlas synthesizes")).toBeTruthy();

    fireEvent.click(screen.getByTestId("room-controls-button"));
    fireEvent.change(screen.getByTestId("room-controls-desk-chief-select"), {
      target: { value: "prn_bot_b" },
    });
    expect(onUpdateReplyPolicy).toHaveBeenCalledWith({
      mode: "coordinator_opt_in",
      coordinator_principal_id: "prn_bot_b",
      allow_broadcast: true,
      allow_handoffs: true,
    });
  });
});
