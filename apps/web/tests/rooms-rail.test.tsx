import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SignIn } from "../src/accounts/SignIn";
import { AccountDialog } from "../src/accounts/AccountDialog";
import { createAccountApi, type Account } from "../src/api/accounts";
import { ApiPayloadError, ApiResponseError } from "../src/api/client";
import { useAccountAdmin } from "../src/hooks/useAccountAdmin";
import {
  createRoomsApiClient,
  inviteWithCurrentRoster,
  isRoomConflictProblemError,
  RoomConflictProblemError,
  type RoomDetail,
  type RoomInvitationPreview,
  type RoomMember,
  type RoomPresenceSnapshot,
  type RoomSummary,
  type RoomsApiClient,
} from "../src/api/rooms";
import { RoomCreateDialog } from "../src/components/RoomCreateDialog";
import { RoomInviteDialog, type InvitableBotCandidate } from "../src/components/RoomInviteDialog";
import { RoomsRail } from "../src/components/RoomsRail";
import * as nativeSession from "../src/hooks/useNativeSession";
import { useRoomsWorkspace } from "../src/hooks/useRoomsWorkspace";

afterEach(() => {
  cleanup();
});

describe("invitation roster checks", () => {
  const roomId = "room_research";
  const request = {
    invitee_principal_id: "prn_reader", invitee_kind: "human", room_role: "viewer",
    history_mode: "explicit_range", history_visible_from_seq: 19,
    expected_roster_revision: 1, idempotency_key: "idem_reader",
  } as const;
  const roster = (revision: number) => ({ room_id: roomId, roster_revision: revision, members: [] });
  const conflict = (code: "stale_roster_revision" | "invitation_unavailable") =>
    new RoomConflictProblemError({
      type: "https://terminalq.local/problems/room-conflict", title: "Conflict", status: 409,
      instance: "/api/v1/rooms/room_research/invitations", code,
      detail: "The room operation could not be completed because of a conflict.",
    }, code);

  it("rechecks the same room once when a join races the write, preserving consent and the operation key", async () => {
    const listMembers = vi.fn().mockResolvedValueOnce(roster(2)).mockResolvedValueOnce(roster(3));
    const createInvitation = vi.fn().mockRejectedValueOnce(conflict("stale_roster_revision"))
      .mockResolvedValueOnce({ invitation_id: "inv_reader" });
    await expect(inviteWithCurrentRoster({ listMembers, createInvitation }, roomId, request))
      .resolves.toEqual({ invitation_id: "inv_reader" });
    expect(createInvitation.mock.calls).toEqual([
      [roomId, { ...request, expected_roster_revision: 2 }],
      [roomId, { ...request, expected_roster_revision: 3 }],
    ]);
  });

  it("stops after a second race instead of repeatedly submitting a bot invitation", async () => {
    const listMembers = vi.fn().mockResolvedValueOnce(roster(2)).mockResolvedValueOnce(roster(3));
    const error = conflict("stale_roster_revision");
    const createInvitation = vi.fn().mockRejectedValue(error);
    const bot = {
      invitee_principal_id: "prn_bot", invitee_kind: "bot", confirm_bot_disclosure: true,
      room_role: "member", history_mode: "future_only", idempotency_key: "idem_bot",
    } as const;
    await expect(inviteWithCurrentRoster({ listMembers, createInvitation }, roomId, bot)).rejects.toBe(error);
    expect(createInvitation).toHaveBeenCalledTimes(2);
    expect(createInvitation).toHaveBeenLastCalledWith(roomId, { ...bot, expected_roster_revision: 3 });
  });

  it.each([
    ["an unrelated conflict", conflict("invitation_unavailable")],
    ["an uncertain outcome", new Error("Connection lost")],
    ["a stale rejection without a newer revision", conflict("stale_roster_revision")],
  ])(
    "does not repeat a write after %s", async (_, error) => {
      const listMembers = vi.fn().mockResolvedValue(roster(2));
      const createInvitation = vi.fn().mockRejectedValue(error);
      await expect(inviteWithCurrentRoster({ listMembers, createInvitation }, roomId, request)).rejects.toBe(error);
      expect(createInvitation).toHaveBeenCalledTimes(1);
    },
  );

  it.each([
    roster(0), { ...roster(2), room_id: "room_other" },
    { ...roster(2), roster_revision: undefined }, { ...roster(2), roster_revision: "2" },
  ])(
    "rejects an old, mismatched or malformed roster from $room_id at revision $roster_revision", async (members) => {
      const listMembers = vi.fn().mockResolvedValue(members);
      const createInvitation = vi.fn();
      await expect(inviteWithCurrentRoster({ listMembers, createInvitation }, roomId, request))
        .rejects.toBeInstanceOf(ApiPayloadError);
      expect(createInvitation).not.toHaveBeenCalled();
    },
  );
});

const ROOM_A: RoomSummary = {
  room_id: "room_night_wire",
  title: "Night Wire",
  profile: "night_wire",
  revision: 7,
  role: "owner",
  room_role: "owner",
  room_kind: "persistent",
  room_status: "active",
  participant_count: 3,
  contribution_count: 12,
  last_selected: true,
  updated_at: "2026-01-15T14:30:00Z",
  unread_counts: {
    unread_replies: 2,
    unread_mentions: 1,
    unread_approvals: 0,
  },
};

const ROOM_B: RoomSummary = {
  room_id: "room_temp_scratch",
  title: "Q4 Earnings Scratchpad",
  profile: "general",
  revision: 2,
  role: "owner",
  room_role: "owner",
  room_kind: "temporary",
  room_status: "active",
  expires_at: "2026-01-16T14:30:00Z",
  participant_count: 2,
  contribution_count: 4,
  last_selected: false,
  updated_at: "2026-01-15T13:00:00Z",
  unread_counts: {
    unread_replies: 0,
    unread_mentions: 0,
    unread_approvals: 1,
  },
};

const MEMBERS_FIXTURE: readonly RoomMember[] = [
  {
    principal_id: "prn_owner_human",
    kind: "human",
    display_name: "Demo Owner",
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
    display_name: "Desk Reviewer",
    handle: "@reviewer",
    room_role: "viewer",
    status: "active",
    history_visible_from_seq: 10,
    joined_at: "2026-01-12T09:00:00Z",
    removed_at: null,
    specialty: null,
  },
  {
    principal_id: "prn_wire_bot",
    kind: "bot",
    display_name: "Desk Wire",
    handle: "@wire",
    room_role: "member",
    status: "active",
    history_visible_from_seq: 0,
    joined_at: "2026-01-10T09:05:00Z",
    removed_at: null,
    specialty: "filings and market context",
    availability_status: "working",
    availability_label: "Working on Q4 filings",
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
    principal_id: "prn_risk_bot",
    kind: "bot",
    display_name: "Risk Desk",
    handle: "@risk",
    room_role: "member",
    status: "active",
    history_visible_from_seq: 0,
    joined_at: "2026-01-10T09:05:00Z",
    removed_at: null,
    specialty: "mandate and concentration review",
    availability_status: "available",
    availability_label: "Available for risk checks",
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
    principal_id: "prn_approval_bot",
    kind: "bot",
    display_name: "Ledger Audit",
    handle: "@audit",
    room_role: "member",
    status: "active",
    history_visible_from_seq: 0,
    joined_at: "2026-01-10T09:06:00Z",
    removed_at: null,
    specialty: "ledger verification",
    availability_status: "awaiting_approval",
    availability_label: "Awaiting approval for portfolio read",
    bot_disclosure: {
      operator_name: "TerminalQ Local Runtime",
      processing_destination: "local-loopback-synthetic",
      requested_capabilities: ["room.read", "portfolio.inspect"],
      effective_permissions: ["room.read"],
      personal_resource_access_granted: false,
      private_publish_permission_granted: false,
    },
  },
  {
    principal_id: "prn_paused_bot",
    kind: "bot",
    display_name: "Macro Desk",
    handle: "@macro",
    room_role: "member",
    status: "active",
    history_visible_from_seq: 0,
    joined_at: "2026-01-10T09:07:00Z",
    removed_at: null,
    specialty: "macro context",
    availability_status: "paused",
    availability_label: "Paused by room owner",
    bot_disclosure: {
      operator_name: "TerminalQ Local Runtime",
      processing_destination: "local-loopback-synthetic",
      requested_capabilities: ["room.read"],
      effective_permissions: ["room.read"],
      personal_resource_access_granted: false,
      private_publish_permission_granted: false,
    },
  },
];

const PRESENCE_FIXTURE: RoomPresenceSnapshot = {
  room_id: "room_night_wire",
  durable: false,
  human_presence: [
    {
      principal_id: "prn_owner_human",
      display_name: "Demo Owner",
      status: "online",
      typing: true,
      last_seen_at: "2026-01-15T14:30:00Z",
    },
    {
      principal_id: "prn_reviewer_human",
      display_name: "Desk Reviewer",
      status: "away",
      typing: false,
      last_seen_at: "2026-01-15T14:10:00Z",
    },
  ],
  bot_availability: [
    {
      principal_id: "prn_wire_bot",
      display_name: "Desk Wire",
      availability_status: "working",
      status_text: "Working on Q4 filings",
      active_turn_id: "trn_001",
      active_run_id: "run_001",
      queued_turns: 0,
    },
    {
      principal_id: "prn_risk_bot",
      display_name: "Risk Desk",
      availability_status: "available",
      status_text: "Available for risk checks",
      active_turn_id: null,
      active_run_id: null,
      queued_turns: 0,
    },
    {
      principal_id: "prn_approval_bot",
      display_name: "Ledger Audit",
      availability_status: "awaiting_approval",
      status_text: "Awaiting approval for portfolio read",
      active_turn_id: "trn_002",
      active_run_id: "run_002",
      queued_turns: 1,
    },
    {
      principal_id: "prn_paused_bot",
      display_name: "Macro Desk",
      availability_status: "paused",
      status_text: "Paused by room owner",
      active_turn_id: null,
      active_run_id: null,
      queued_turns: 0,
    },
  ],
  captured_at: "2026-01-15T14:30:00Z",
};

function makeRoomDetail(room: RoomSummary): RoomDetail {
  return {
    room: {
      room_id: room.room_id,
      title: room.title,
      profile: room.profile,
      owner_principal_id: "prn_owner_human",
      revision: Number(room.revision),
      created_at: "2026-01-10T09:00:00Z",
      room_role: room.room_role ?? "owner",
      purpose: room.purpose ?? null,
    },
    policy: {
      room_kind: room.room_kind ?? "persistent",
      room_status: room.room_status ?? "active",
      reply_policy: {
        mode: "explicit_only",
        coordinator_principal_id: null,
        allow_broadcast: true,
        allow_handoffs: true,
      },
      execution_limits: {
        max_active_turns_per_bot: 1,
        max_bot_replies_per_message: 3,
        max_handoff_hops: 2,
        max_runs_per_turn: 6,
        max_tool_calls_per_turn: 16,
        token_budget: 32000,
        run_timeout_seconds: 60,
      },
      policy_revision: 1,
      roster_revision: 3,
      durable_memory_enabled: room.room_kind !== "temporary",
      backup_excluded: room.room_kind === "temporary",
      shared_human_rooms_enabled: false,
      expires_at: room.expires_at ?? null,
      archived_at: null,
    },
    members: [...MEMBERS_FIXTURE],
    watermark: {
      event_seq: 42,
      captured_at: "2026-01-15T14:30:00Z",
    },
    unread: {
      room_id: room.room_id,
      principal_id: "prn_owner_human",
      last_read_seq: 40,
      reading_position_contribution_id: "ctb_0002",
      unread_counts: room.unread_counts ?? {
        unread_replies: 0,
        unread_mentions: 0,
        unread_approvals: 0,
      },
      revision: 4,
      updated_at: "2026-01-15T14:29:45Z",
    },
    updated_at: room.updated_at,
  };
}

function createStubRoomsClient(): RoomsApiClient {
  return {
    listRooms: vi.fn(async () => ({ rooms: [ROOM_A, ROOM_B] })),
    createRoom: vi.fn(async () => makeRoomDetail(ROOM_B)),
    getRoom: vi.fn(async (roomId) => makeRoomDetail(roomId === ROOM_B.room_id ? ROOM_B : ROOM_A)),
    updateRoom: vi.fn(async () => makeRoomDetail(ROOM_A)),
    archiveRoom: vi.fn(),
    renewRoom: vi.fn(),
    promoteRoom: vi.fn(),
    getRoomTombstone: vi.fn(),
    listMembers: vi.fn(),
    updateMember: vi.fn(),
    removeMember: vi.fn(),
    listInvitations: vi.fn(),
    createInvitation: vi.fn(),
    revokeInvitation: vi.fn(),
    getInvitationPreview: vi.fn(),
    acceptInvitation: vi.fn(),
    getReadState: vi.fn(async (roomId) => ({
      room_id: roomId,
      principal_id: "prn_owner_human",
      last_read_seq: 40,
      reading_position_contribution_id: "ctb_0002",
      unread_counts: { unread_replies: 1, unread_mentions: 0, unread_approvals: 0 },
      revision: 4,
      updated_at: "2026-01-15T14:29:45Z",
    })),
    updateReadState: vi.fn(async (roomId, request) => ({
      room_id: roomId,
      principal_id: "prn_owner_human",
      last_read_seq: request.last_read_seq,
      reading_position_contribution_id: request.reading_position_contribution_id ?? null,
      unread_counts: { unread_replies: 0, unread_mentions: 0, unread_approvals: 0 },
      revision: (request.expected_revision ?? 0) + 1,
      updated_at: "2026-01-15T14:31:00Z",
    })),
    getDraft: vi.fn(async (roomId) => ({
      room_id: roomId,
      principal_id: "prn_owner_human",
      draft: null,
    })),
    upsertDraft: vi.fn(async (roomId, request) => ({
      room_id: roomId,
      principal_id: "prn_owner_human",
      body: request.body,
      parent_contribution_id: request.parent_contribution_id ?? null,
      addressing: request.addressing,
      starter_id: request.starter_id ?? null,
      updated_at: "2026-01-15T14:32:00Z",
    })),
    deleteDraft: vi.fn(async (roomId) => ({
      room_id: roomId,
      principal_id: "prn_owner_human",
      cleared: true,
    })),
    getPresence: vi.fn(async () => PRESENCE_FIXTURE),
    updatePresence: vi.fn(async () => PRESENCE_FIXTURE),
  };
}

const pendingRequest = { request_id: "req_" + "a".repeat(32), display_name: "Taylor Morgan", email: "reader@example.test",
  reason: "Compare filings.", created_at: "2026-01-10T12:00:00Z" };

it("keeps an older request with missing text reviewable alongside a complete one", async () => {
  const older = { ...pendingRequest, request_id: "req_" + "b".repeat(32), display_name: "", reason: "", email: "other@example.test" };
  const approveRequest = vi.fn(async () => "accepted" as const);
  const declineRequest = vi.fn(async () => {});
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), approveRequest, declineRequest, accounts: async () => [],
    mailDirectory: async () => ({ email_enabled: true, setup: [], verified: [] }),
    accessRequests: async () => ({ enabled: true, requests: declineRequest.mock.calls.length
      ? [pendingRequest] : [pendingRequest, older] }),
  });
  try {
    render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
      inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    fireEvent.click(await screen.findByText("Access requests (2)"));
    expect(screen.getByRole("button", { name: "Review request from Taylor Morgan" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Review request from other@example.test" }));
    expect(screen.getByText("Reason missing.")).toBeTruthy();
    expect(screen.getByText("Name missing")).toBeTruthy();
    const name = screen.getByLabelText("Display name") as HTMLInputElement;
    expect(name.value).toBe("");
    expect(name.validity.valueMissing).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Approve and invite" }));
    expect(approveRequest).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Decline" }));
    fireEvent.click(screen.getByRole("button", { name: "Decline request" }));
    await screen.findByText("Access requests (1)");
    expect(declineRequest).toHaveBeenCalledExactlyOnceWith(older.request_id);
    expect(screen.getByRole("button", { name: "Review request from Taylor Morgan" })).toBeTruthy();
  } finally {
    session.mockRestore();
  }
});

it("repairs lost request focus during polling without taking focus from surviving controls", async () => {
  const other = { ...pendingRequest, request_id: "req_" + "b".repeat(32), display_name: "Lee", email: "lee@example.test" };
  const requests = [pendingRequest, other];
  const accessRequests = vi.fn(async () => ({ enabled: true, requests: [...requests] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts: async () => [], accessRequests,
    mailDirectory: async () => ({ email_enabled: true, setup: [], verified: [] }),
  });
  const poll = () => act(async () => { await vi.advanceTimersByTimeAsync(10000); });
  const button = (name: string) => screen.getByRole("button", { name });
  vi.useFakeTimers();
  try {
    await act(async () => {
      render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
        inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    });
    const summary = screen.getByText("Access requests (2)");
    fireEvent.click(summary);
    const review = button("Review request from Taylor Morgan");
    review.focus();
    requests.reverse();
    await poll();
    expect(document.activeElement).toBe(review);
    requests.pop();
    await poll();
    expect(document.activeElement).toBe(summary);
    requests.pop();
    await poll();
    expect(document.activeElement).toBe(button("People"));
    requests.push(other);
    await poll();
    fireEvent.click(screen.getByText("Access requests (1)"));
    button("Review request from Lee").focus();
    accessRequests.mockRejectedValueOnce(new Error("Connection interrupted"));
    await poll();
    expect(screen.getByRole("alert")).toBeTruthy();
    expect(document.activeElement).toBe(button("People"));
    await poll();
    expect(document.activeElement).toBe(button("People"));
    fireEvent.click(screen.getByText("Access requests (1)"));
    button("Review request from Lee").focus();
    requests.pop();
    await poll();
    expect(document.activeElement).toBe(button("People"));
    button("Add member").focus();
    requests.push(other);
    await poll();
    expect(document.activeElement).toBe(button("Add member"));
  } finally {
    session.mockRestore();
    vi.useRealTimers();
  }
});

it.each([
  ["setup complete", "Resend setup email", "request list"],
  ["setup complete", "Add member", "Add member"],
  ["setup complete", "Close dialog", "Close dialog"],
  ["denied", "Add member", "People"],
  ["denied", "Resend setup email", "People"],
])("keeps focus in People on %s when %s was focused", async (change, focused, expected) => {
  const directory: Account[] = [{ principal_id: "prn_reader", display_name: "Reader", username: "reader",
    role: "member", enabled: true, must_change: true, revision: 1 }];
  const mailDirectory = vi.fn(async () => ({ email_enabled: true, setup: ["prn_reader"], verified: [] as string[] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts: async () => directory, mailDirectory,
    accessRequests: async () => ({ enabled: true, requests: [pendingRequest] }),
  });
  const button = (name: string) => screen.getByRole("button", { name });
  vi.useFakeTimers();
  try {
    await act(async () => {
      render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
        inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    });
    const summary = screen.getByText("Access requests (1)");
    const resend = button("Resend setup email");
    resend.focus();
    button(focused).focus();
    if (change === "denied") mailDirectory.mockRejectedValueOnce(new ApiResponseError(403));
    else mailDirectory.mockResolvedValueOnce({ email_enabled: true, setup: [], verified: ["prn_reader"] });
    await act(async () => { await vi.advanceTimersByTimeAsync(4000); });
    expect(resend.isConnected).toBe(false);
    expect(document.activeElement).toBe(expected === "request list" ? summary : button(expected));
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it.each(["stay", "move", "move and return"])("restores a review after a failed read only if focus stayed in place (%s)", async (choice) => {
  const accessRequests = vi.fn(async () => ({ enabled: true, requests: [pendingRequest] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts: async () => [], accessRequests,
    mailDirectory: async () => ({ email_enabled: true, setup: [], verified: [] }),
  });
  const button = (name: string) => screen.getByRole("button", { name });
  const review = "Review request from Taylor Morgan";
  vi.useFakeTimers();
  try {
    await act(async () => {
      render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
        inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    });
    fireEvent.click(screen.getByText("Access requests (1)"));
    fireEvent.click(button(review));
    accessRequests.mockRejectedValueOnce(new Error("Interrupted queue read"));
    await act(async () => { fireEvent.keyDown(document.activeElement!, { key: "Escape" }); });
    expect(screen.getByText(/Couldn’t load access requests/)).toBeTruthy();
    expect(document.activeElement).toBe(button("People"));
    if (choice !== "stay") button("Add member").focus();
    if (choice === "move and return") button("People").focus();
    const current = document.activeElement;
    await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
    const summary = screen.getByText("Access requests (1)");
    expect(summary.closest("details")?.open).toBe(choice === "stay");
    expect(document.activeElement).toBe(choice === "stay" ? button(review) : current);
  } finally {
    session.mockRestore();
    vi.useRealTimers();
  }
});

it("keeps focus in People while reloading requests and respects the owner’s next choice", async () => {
  const queue = { enabled: true, requests: [pendingRequest] };
  let finish!: (value: typeof queue) => void;
  const delayed = new Promise<typeof queue>((resolve) => { finish = resolve; });
  const accessRequests = vi.fn(() => delayed).mockResolvedValueOnce(queue);
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts: async () => [], accessRequests,
    mailDirectory: async () => ({ email_enabled: true, setup: [], verified: [] }),
  });
  try {
    render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
      inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    fireEvent.click(await screen.findByText("Access requests (1)"));
    fireEvent.click(screen.getByRole("button", { name: "Review request from Taylor Morgan" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "People" }));
    const add = screen.getByRole("button", { name: "Add member" });
    add.focus();
    await act(async () => finish(queue));
    expect(screen.getByText("Access requests (1)")).toBeTruthy();
    expect(document.activeElement).toBe(add);
  } finally {
    session.mockRestore();
  }
});

it.each(["accepted", "limited", "failed"] as const)("explains %s setup delivery after the owner approves a request", async (delivery) => {
  const request = pendingRequest;
  const approveRequest = vi.fn(async () => delivery);
  const declineRequest = vi.fn(async () => {});
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), approveRequest, declineRequest, accounts: async () => [],
    mailDirectory: async () => ({ email_enabled: true, setup: [], verified: [] }),
    accessRequests: async () => ({ enabled: true, requests: approveRequest.mock.calls.length ? [] : [request] }),
  });
  try {
    render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
      inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    fireEvent.click(await screen.findByText("Access requests (1)"));
    fireEvent.click(screen.getByRole("button", { name: "Review request from Taylor Morgan" }));
    fireEvent.click(screen.getByRole("button", { name: "Approve and invite" }));
    const notice = (await screen.findByText(/Account created\./)).textContent;
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "People" }));
    if (delivery === "accepted") expect(notice).toContain("Setup email requested.");
    if (delivery === "limited") expect(notice).toContain("Email limit reached.");
    if (delivery === "failed") {
      expect(notice).toContain("confirm delivery");
      expect(notice).toContain("check their inbox before");
      expect(notice).toContain("Resend setup email");
    }
    expect(approveRequest).toHaveBeenCalledExactlyOnceWith({
      request_id: request.request_id, display_name: "Taylor Morgan", username: "taylor-morgan",
    });
    expect(declineRequest).not.toHaveBeenCalled();
  } finally {
    session.mockRestore();
  }
});

it.each(["approve", "decline"])("recovers People after one missed directory read on %s without replaying a decision", async (decision) => {
  const member = { principal_id: "prn_reader", display_name: "Taylor Morgan", username: "taylor-morgan",
    role: "member" as const, enabled: true, must_change: true, revision: 1 };
  const remaining = { ...pendingRequest, request_id: "req_" + "b".repeat(32), display_name: "Lee", email: "lee@example.test" };
  const approveRequest = vi.fn(async () => "failed" as const);
  const declineRequest = vi.fn(async () => {});
  const resendSetup = vi.fn(async () => "accepted" as const);
  const accounts = vi.fn(async () => approveRequest.mock.calls.length ? [member] : []);
  const mailDirectory = vi.fn(async () => ({ email_enabled: true, verified: [],
    setup: approveRequest.mock.calls.length ? [member.principal_id] : [] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), approveRequest, declineRequest, resendSetup, accounts, mailDirectory,
    accessRequests: async () => ({ enabled: true, requests: approveRequest.mock.calls.length ? []
      : declineRequest.mock.calls.length ? [remaining] : [pendingRequest, ...(decision === "decline" ? [remaining] : [])] }),
  });
  const button = (name: string) => screen.getByRole("button", { name });
  const advance = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  vi.useFakeTimers();
  try {
    await act(async () => {
      render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
        inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    });
    fireEvent.click(screen.getByText(/^Access requests \(/));
    fireEvent.click(button("Review request from Taylor Morgan"));
    if (decision === "approve") mailDirectory.mockRejectedValueOnce(new TypeError("Offline"));
    else {
      accounts.mockRejectedValueOnce(new ApiResponseError(503));
      fireEvent.click(button("Decline"));
    }
    await act(async () => { fireEvent.click(button(decision === "approve" ? "Approve and invite" : "Decline request")); });
    expect(document.activeElement).toBe(button("People"));
    expect(screen.queryByRole("button", { name: "Add member" })).toBeNull();
    expect(screen.queryByText(/^Access requests \(/)).toBeNull();
    expect(screen.getByText(/Couldn’t refresh People/)).toBeTruthy();
    if (decision === "approve") expect(screen.getByText(/couldn’t confirm delivery/)).toBeTruthy();
    await advance(3999);
    expect(accounts).toHaveBeenCalledTimes(2);
    await advance(1);
    expect(accounts).toHaveBeenCalledTimes(3);
    expect(mailDirectory).toHaveBeenCalledTimes(3);
    expect(screen.queryByText(/Couldn’t refresh People/)).toBeNull();
    if (decision === "approve") {
      expect(document.activeElement).toBe(button("People"));
      expect(screen.getByText(/couldn’t confirm delivery/)).toBeTruthy();
      expect(button("Resend setup email")).toBeTruthy();
    } else {
      const summary = screen.getByText("Access requests (1)");
      expect(document.activeElement).toBe(summary);
      expect(summary.closest("details")?.open).toBe(true);
      expect(button("Review request from Lee")).toBeTruthy();
    }
    await advance(30000);
    expect(approveRequest).toHaveBeenCalledTimes(decision === "approve" ? 1 : 0);
    expect(declineRequest).toHaveBeenCalledTimes(decision === "decline" ? 1 : 0);
    expect(resendSetup).not.toHaveBeenCalled();
    // After decline, the idle directory refreshes only with the three queue polls.
    if (decision === "decline") expect(accounts).toHaveBeenCalledTimes(6);
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it.each(["normal", "missed queue", "missed directory"])("finds an approval between two empty queue reads (%s)", async (state) => {
  const member: Account = { principal_id: "prn_reader", display_name: "Reader", username: "reader",
    role: "member", enabled: true, must_change: true, revision: 1 };
  const accounts = vi.fn(async () => [member]).mockResolvedValueOnce([]);
  const mail = { email_enabled: true, setup: [member.principal_id], verified: [] };
  const mailDirectory = vi.fn(async () => mail).mockResolvedValueOnce({ ...mail, setup: [] });
  const accessRequests = vi.fn(async () => ({ enabled: true, requests: [] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, mailDirectory, accessRequests,
  });
  const advance = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  vi.useFakeTimers();
  try {
    const { result } = renderHook(() => useAccountAdmin(true, undefined, false));
    await advance(9999);
    expect(accounts).toHaveBeenCalledTimes(1);
    expect(result.current.accounts).toEqual([]);
    expect(result.current.queue?.requests).toEqual([]);
    if (state === "missed queue") accessRequests.mockRejectedValueOnce(new TypeError("Offline"));
    if (state === "missed directory") accounts.mockRejectedValueOnce(new ApiResponseError(503));
    await advance(1);
    if (state === "missed queue") {
      expect(accounts).toHaveBeenCalledTimes(1);
      await advance(10000);
    } else if (state === "missed directory") {
      expect(result.current.error).toContain("Trying again");
      await advance(4000);
    }
    expect(result.current.queue?.requests).toEqual([]);
    expect(result.current.accounts).toEqual([member]);
    expect(result.current.mail).toEqual(mail);
    expect(result.current.error).toBe("");
    expect(result.current.queueError).toBe("");
    const reads = state === "missed directory" ? 3 : 2;
    expect(accounts).toHaveBeenCalledTimes(reads);
    expect(mailDirectory).toHaveBeenCalledTimes(reads);
    // Pending setup still gets the faster four-second check.
    await advance(4000);
    expect(accounts).toHaveBeenCalledTimes(reads + 1);
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it.each(["in flight", "denied", "stopped"])("does not start another People read while %s", async (state) => {
  const accessRequests = vi.fn(async () => ({ enabled: true, requests: [] }));
  const accounts = vi.fn(async (): Promise<Account[]> => []);
  let finish!: () => void;
  if (state === "in flight") accounts.mockImplementationOnce(
    () => new Promise<Account[]>((resolve) => { finish = () => resolve([]); }));
  else accounts.mockRejectedValueOnce(new ApiResponseError(state === "denied" ? 403 : 409));
  const mailDirectory = vi.fn(async () => ({ email_enabled: true, setup: [], verified: [] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, accessRequests, mailDirectory,
  });
  vi.useFakeTimers();
  try {
    renderHook(() => useAccountAdmin(true, undefined, false));
    await act(async () => { await vi.advanceTimersByTimeAsync(20000); });
    expect(accounts).toHaveBeenCalledTimes(1);
    expect(mailDirectory).toHaveBeenCalledTimes(1);
    expect(accessRequests).toHaveBeenCalledTimes(state === "denied" ? 1 : 3);
    if (state === "in flight") {
      await act(async () => finish());
      await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
      expect(accounts).toHaveBeenCalledTimes(2);
    }
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it("watches a paused queue until the last request disappears in another window", async () => {
  const requests = [pendingRequest];
  const accessRequests = vi.fn(async () => ({ enabled: false, requests: [...requests] }));
  const accounts = vi.fn(async () => []);
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, accessRequests,
    mailDirectory: async () => ({ email_enabled: false, setup: [], verified: [] }),
  });
  const advance = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  vi.useFakeTimers();
  try {
    const { result } = renderHook(() => useAccountAdmin(true, undefined, false));
    await advance(10000);
    expect(accessRequests).toHaveBeenCalledTimes(2);
    expect(result.current.queue?.requests).toEqual([pendingRequest]);
    requests.pop();
    await advance(10000);
    expect(result.current.queue?.requests).toEqual([]);
    await advance(30000);
    expect(accessRequests).toHaveBeenCalledTimes(3);
    expect(accounts).toHaveBeenCalledTimes(1);
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it("lets the owner decline a request while approvals are paused", async () => {
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts: async () => [],
    mailDirectory: async () => ({ email_enabled: false, setup: [], verified: [] }),
    accessRequests: async () => ({ enabled: false, requests: [pendingRequest] }),
  });
  try {
    render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
      inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    fireEvent.click(await screen.findByText("Access requests (1)"));
    fireEvent.click(screen.getByRole("button", { name: "Review request from Taylor Morgan" }));
    expect(screen.getByText("Approvals are paused. You can still decline this request.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Approve and invite" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Decline" }));
    expect(screen.getByRole("button", { name: "Decline request" })).toBeTruthy();
  } finally {
    session.mockRestore();
  }
});

it.each([
  ["accounts", 401], ["mail", 403], ["queue", 403],
] as const)("stops all People reads when %s returns HTTP %s", async (source, status) => {
  const denied = new ApiResponseError(status);
  const accounts = vi.fn(async () => {
    if (source === "accounts") throw denied;
    if (source === "mail") throw new TypeError("Offline");
    return [];
  });
  const mailDirectory = vi.fn(async () => {
    if (source === "mail") throw denied;
    if (source === "accounts") throw new TypeError("Offline");
    return { email_enabled: true, verified: [], setup: [] };
  });
  const accessRequests = vi.fn(async () => {
    if (source === "queue") throw denied;
    return { enabled: true, requests: [pendingRequest] };
  });
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, mailDirectory, accessRequests,
  });
  vi.useFakeTimers();
  try {
    const { result } = renderHook(() => useAccountAdmin(true, undefined, false));
    await act(async () => { await vi.advanceTimersByTimeAsync(30000); });
    expect(result.current.queue).toBeUndefined();
    expect(result.current.accounts).toBeUndefined();
    expect(result.current.error).toBe(nativeSession.accountError(new ApiResponseError(status)));
    for (const read of [accounts, mailDirectory, accessRequests]) expect(read).toHaveBeenCalledTimes(1);
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it.each([[409, 503], [503, 409]])("reports what stopped People retries for account %i and mail %i", async (directory, mail) => {
  const accounts = vi.fn(async () => { throw new ApiResponseError(directory); });
  const mailDirectory = vi.fn(async () => { throw new ApiResponseError(mail); });
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, mailDirectory, accessRequests: async () => ({ enabled: false, requests: [] }),
  });
  vi.useFakeTimers();
  try {
    const { result } = renderHook(() => useAccountAdmin(true, undefined, false));
    await act(async () => { await vi.advanceTimersByTimeAsync(12000); });
    expect(result.current.error).toBe(nativeSession.accountError(new ApiResponseError(409)));
    expect(accounts).toHaveBeenCalledTimes(1);
    expect(mailDirectory).toHaveBeenCalledTimes(1);
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it.each(["accounts", "mail"])("clears People as soon as %s denies access while the other read stalls", async (source) => {
  const directory: Account[] = [{ principal_id: "prn_reader", display_name: "Reader", username: "reader",
    role: "member", enabled: true, must_change: true, revision: 1 }];
  const mail = { email_enabled: true, verified: [], setup: ["prn_reader"] };
  const accounts = vi.fn(async (_signal?: AbortSignal) => directory);
  const mailDirectory = vi.fn(async (_signal?: AbortSignal) => mail);
  const accessRequests = vi.fn(async () => ({ enabled: true, requests: [pendingRequest] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, mailDirectory, accessRequests,
  });
  let finish!: () => void;
  const delayed = new Promise<void>((resolve) => { finish = resolve; });
  const denied = new ApiResponseError(source === "accounts" ? 401 : 403);
  const advance = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  vi.useFakeTimers();
  try {
    const { result } = renderHook(() => useAccountAdmin(true, undefined, false));
    await advance(0);
    expect(result.current.accounts).toEqual(directory);
    expect(result.current.mail).toEqual(mail);
    expect(result.current.queue?.requests).toEqual([pendingRequest]);
    if (source === "accounts") {
      accounts.mockRejectedValueOnce(denied);
      mailDirectory.mockImplementationOnce(async () => { await delayed; return mail; });
    } else {
      mailDirectory.mockRejectedValueOnce(denied);
      accounts.mockImplementationOnce(async () => { await delayed; return directory; });
    }
    await advance(4000);
    expect(result.current.error).toBe(nativeSession.accountError(denied));
    expect(result.current.accounts).toBeUndefined();
    expect(result.current.mail).toBeUndefined();
    expect(result.current.queue).toBeUndefined();
    for (const read of [accounts, mailDirectory]) expect(read.mock.lastCall?.[0]?.aborted).toBe(true);
    await advance(30000);
    expect(accounts).toHaveBeenCalledTimes(2);
    expect(mailDirectory).toHaveBeenCalledTimes(2);
    expect(accessRequests).toHaveBeenCalledTimes(1);
    await act(async () => finish());
    await advance(30000);
    expect(result.current.error).toBe(nativeSession.accountError(denied));
    expect(result.current.accounts).toBeUndefined();
    expect(result.current.mail).toBeUndefined();
    expect(result.current.queue).toBeUndefined();
    expect(accessRequests).toHaveBeenCalledTimes(1);
  } finally {
    finish();
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it("ignores a late denial from a People view that has already closed", async () => {
  let deny!: (error: ApiResponseError) => void;
  const late = new Promise<Account[]>((_, reject) => { deny = reject; });
  const accounts = vi.fn(async (): Promise<Account[]> => []).mockReturnValueOnce(late);
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts,
    mailDirectory: async () => ({ email_enabled: true, verified: [], setup: [] }),
    accessRequests: async () => ({ enabled: true, requests: [pendingRequest] }),
  });
  try {
    const { result, rerender } = renderHook((visible: boolean) => useAccountAdmin(visible, undefined, false), { initialProps: true });
    rerender(false);
    await act(async () => rerender(true));
    expect(result.current.queue?.requests).toEqual([pendingRequest]);
    await act(async () => deny(new ApiResponseError(403)));
    expect(result.current.error).toBe("");
    expect(result.current.accounts).toEqual([]);
    expect(result.current.queue?.requests).toEqual([pendingRequest]);
  } finally {
    session.mockRestore();
  }
});

it("cancels People retries and ignores an outstanding retry after leaving the view", async () => {
  const accounts = vi.fn(async (): Promise<Account[]> => []);
  const mailDirectory = vi.fn(async () => ({ email_enabled: true, verified: [], setup: [] }));
  const accessRequests = vi.fn(async () => ({ enabled: true, requests: [pendingRequest] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, mailDirectory, accessRequests,
  });
  vi.useFakeTimers();
  try {
    accounts.mockRejectedValueOnce(new TypeError("Offline"));
    const { result, rerender } = renderHook((visible: boolean) => useAccountAdmin(visible, undefined, false), { initialProps: true });
    const advance = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    await advance(0);
    rerender(false);
    await advance(30000);
    expect(accounts).toHaveBeenCalledTimes(1);
    let finish!: (directory: Account[]) => void;
    accounts.mockRejectedValueOnce(new TypeError("Offline")).mockImplementationOnce(
      () => new Promise((resolve) => { finish = resolve; }));
    rerender(true);
    await advance(4000);
    expect(accounts).toHaveBeenCalledTimes(3);
    rerender(false);
    await act(async () => finish([]));
    await advance(30000);
    expect(result.current.accounts).toBeUndefined();
    expect(result.current.queue).toBeUndefined();
    expect(accounts).toHaveBeenCalledTimes(3);
    expect(mailDirectory).toHaveBeenCalledTimes(3);
    expect(accessRequests).toHaveBeenCalledTimes(2);
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

it.each(["accepted", "limited", "failed"] as const)("does not reopen People when a late setup resend is %s", async (delivery) => {
  let finish!: () => void;
  const resendSetup = vi.fn(() => new Promise<typeof delivery>((resolve) => { finish = () => resolve(delivery); }));
  const accounts = vi.fn(async (): Promise<Account[]> => [{
    principal_id: "prn_reader", display_name: "Reader", username: "reader",
    role: "member", enabled: true, must_change: true, revision: 1,
  }]);
  const mailDirectory = vi.fn(async () => ({ email_enabled: true, setup: ["prn_reader"], verified: [] }));
  const accessRequests = vi.fn(async () => ({ enabled: true, requests: [pendingRequest] }));
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), accounts, mailDirectory, accessRequests, resendSetup, rooms: createStubRoomsClient(),
  });
  const button = (name: string) => screen.getByRole("button", { name });
  const reads = () => [accounts, mailDirectory, accessRequests].map(read => read.mock.calls.length);
  vi.useFakeTimers();
  try {
    await act(async () => {
      render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }}
        inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    });
    const resend = button("Resend setup email");
    resend.focus();
    fireEvent.click(resend);
    fireEvent.click(resend);
    expect(resendSetup).toHaveBeenCalledTimes(1);
    expect(resend.getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(resend);
    accounts.mockRejectedValueOnce(new ApiResponseError(403));
    await act(async () => { await vi.advanceTimersByTimeAsync(4000); });
    expect(screen.getByRole("alert").textContent).toContain("You don’t have access");
    expect(reads()).toEqual([2, 2, 1]);
    const people = button("People");
    expect(people.getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(people);
    fireEvent.click(people);
    await act(async () => finish());
    await act(async () => { await vi.advanceTimersByTimeAsync(30000); });
    expect(reads()).toEqual([2, 2, 1]);
    expect(resendSetup).toHaveBeenCalledTimes(1);
    expect(people.hasAttribute("aria-disabled")).toBe(false);
    expect(document.activeElement).toBe(people);
    expect(screen.getByRole("alert").textContent).toContain("You don’t have access");
    expect(screen.queryByRole("button", { name: "Add member" })).toBeNull();
    await act(async () => { fireEvent.click(button("Room access")); });
    await act(async () => { fireEvent.click(button("People")); });
    expect(button("Add member")).toBeTruthy();
    expect(accessRequests).toHaveBeenCalledTimes(2);
  } finally {
    cleanup();
    session.mockRestore();
    vi.useRealTimers();
  }
});

describe("Resend actions stay with the pending request", () => {
  afterEach(() => vi.restoreAllMocks());

  it.each(["Set up account", "Forgot password?"])("resends a code from %s without restarting sign-in", async page => {
    const request = vi.fn(async () => {});
    vi.spyOn(nativeSession, "useSignInOptions").mockReturnValue({
      email: true, request, complete: vi.fn(), passkeyError: vi.fn(),
      canUsePasskeys: false, local: null, passkeyNotice: null,
    });
    render(<SignIn productName="TerminalQ" accountError={vi.fn()} notice="" signIn={vi.fn()}
      signInWithPasskey={vi.fn()} cancelPasskey={vi.fn()} />);
    const button = (name: string) => screen.getByRole("button", { name });
    fireEvent.click(button(page));
    const username = screen.getByLabelText<HTMLInputElement>("Username");
    fireEvent.change(username, { target: { value: "reader" } });
    if (page === "Forgot password?") fireEvent.click(button("I have a code"));
    const field = screen.getByLabelText("Verification code");
    expect(request).not.toHaveBeenCalled();
    fireEvent.click(button("Resend code"));
    await screen.findByText(/Check your email for the latest code/);
    expect(request).toHaveBeenCalledExactlyOnceWith("reader");
    expect(screen.getByLabelText("Username")).toBe(username);
    expect(username.value).toBe("reader");
    expect(document.activeElement).toBe(field);
  });

  it.each(["identity", "address"])("repeats only the pending %s verification", async step => {
    const identity = step === "identity";
    const startEmail = vi.fn(async () => "accepted" as const);
    const startVerification = vi.fn(async () => "accepted" as const);
    vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
      ...createAccountApi(), startEmail, startVerification,
      security: async () => ({ email_enabled: true, passkeys: [], passkey_site: "https",
        verification: identity ? "email" : "confirmed", email: identity ? "reader@example.test" : null }),
    });
    render(<AccountDialog principal={{ display_name: "Reader", role: "member" }}
      inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: identity ? "Change email" : "Add email" }));
    if (!identity) {
      fireEvent.change(screen.getByLabelText("Email address"), { target: { value: "reader@example.test" } });
      fireEvent.click(screen.getByRole("button", { name: "Send code" }));
    }
    const resend = await screen.findByRole("button", { name: "Resend code" });
    await act(async () => { fireEvent.click(resend); });
    expect(startEmail).toHaveBeenCalledTimes(identity ? 0 : 2);
    expect(startVerification).toHaveBeenCalledTimes(identity ? 2 : 0);
    if (!identity) expect(startEmail).toHaveBeenLastCalledWith({ email: "reader@example.test" });
    expect(screen.getByLabelText("Verification code")).toBeTruthy();
  });

  it.each(["pending", "unverified", "disabled", "revoked", "mail off"])(
    "offers a reminder only for an eligible room invitation (%s)", async state => {
      const rooms = createStubRoomsClient();
      const principal = "prn_reader";
      const emailInvitation = vi.fn(async () => "accepted" as const);
      vi.mocked(rooms.listMembers).mockResolvedValue({ room_id: ROOM_B.room_id, roster_revision: 1, members: [] });
      vi.mocked(rooms.listInvitations).mockResolvedValue({ room_id: ROOM_B.room_id, invitations: [{
        invitation_id: "inv_reader", invitation_code: "code_reader", room_id: ROOM_B.room_id, room_title: ROOM_B.title,
        invitee_principal_id: principal, invitee_kind: "human", invitee_display_name: "Reader",
        invited_by_principal_id: "prn_owner_human", room_role: "viewer", status: state === "revoked" ? "revoked" : "pending",
        revision: 1, history_boundary: { mode: "future_only", visible_from_seq: 10, summary: "Future only" },
        included_context_summary: "Future only", owner_confirmed_disclosure: false,
        created_at: "2026-01-15T14:00:00Z", expires_at: "2026-01-16T14:00:00Z",
      }] });
      vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
        ...createAccountApi(), rooms, emailInvitation,
        accounts: async () => [{ principal_id: principal, username: "reader", display_name: "Reader",
          role: "member", enabled: state !== "disabled", must_change: false, revision: 1 }],
        mailDirectory: async () => ({ email_enabled: state !== "mail off", setup: [],
          verified: state === "unverified" ? [] : [principal] }),
      });
      render(<AccountDialog principal={{ display_name: "Owner", role: "owner" }} access
        initialRoom={ROOM_B.room_id} inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
      await screen.findByRole("button", { name: state === "revoked" ? "Invite" : "Revoke" });
      const resend = screen.queryByRole("button", { name: "Resend invitation" });
      expect(emailInvitation).not.toHaveBeenCalled();
      if (state === "pending") {
        await act(async () => { fireEvent.click(resend!); });
        expect(emailInvitation).toHaveBeenCalledExactlyOnceWith("inv_reader");
      } else {
        expect(resend).toBeNull();
      }
      expect(rooms.createInvitation).not.toHaveBeenCalled();
    });
});

it.each(["accepted", "limited", "failed"] as const)("waits for setup resend and explains the %s outcome", async (outcome) => {
  const principal = "prn_reviewer_human";
  let finish!: () => void;
  const delivery = new Promise<typeof outcome>((resolve) => { finish = () => resolve(outcome); });
  const resendSetup = vi.fn(() => delivery);
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({
    ...createAccountApi(), resendSetup, accessRequests: async () => ({ enabled: true, requests: [] }),
    accounts: async () => [{
      principal_id: principal, display_name: "Desk Reviewer", username: "reviewer",
      role: "member", enabled: true, must_change: true, revision: 1,
    }],
    mailDirectory: async () => ({ email_enabled: true, setup: [principal], verified: [] }),
  });
  try {
    render(<AccountDialog principal={{ display_name: "Demo Owner", role: "owner" }}
      inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    const resend = await screen.findByRole("button", { name: "Resend setup email" });
    resend.focus();
    fireEvent.click(resend);
    expect(resendSetup).toHaveBeenCalledWith(principal);
    expect(document.activeElement).toBe(resend);
    expect(resend.getAttribute("aria-disabled")).toBe("true");
    const add = () => screen.getByRole<HTMLButtonElement>("button", { name: "Add member" });
    expect(add().disabled).toBe(true);
    fireEvent.click(add());
    expect(screen.queryByLabelText("Display name")).toBeNull();
    await act(async () => finish());
    const notice = screen.getByRole(outcome === "accepted" ? "status" : "alert").textContent;
    if (outcome === "accepted") expect(notice).toBe("Email requested.");
    if (outcome === "limited") expect(notice).toBe("Email limit reached. Wait at least a minute before trying again.");
    if (outcome === "failed") {
      expect(notice).toContain("couldn’t confirm delivery");
      expect(notice).toContain("check their inbox before you use Resend setup email");
      expect(notice).not.toContain("Account created");
    }
    expect(resendSetup).toHaveBeenCalledExactlyOnceWith(principal);
    expect(document.activeElement).toBe(resend);
    expect(resend.hasAttribute("aria-disabled")).toBe(false);
    expect(add().disabled).toBe(false);
    fireEvent.click(add());
    expect(screen.getByLabelText("Display name")).toBeTruthy();
  } finally {
    session.mockRestore();
  }
});

it("keeps room focus and hides stale access actions through a failed refresh and recovery", async () => {
  const rooms = createStubRoomsClient();
  vi.mocked(rooms.listMembers).mockResolvedValue({
    room_id: ROOM_B.room_id, roster_revision: 1, members: [...MEMBERS_FIXTURE],
  });
  vi.mocked(rooms.listInvitations).mockResolvedValue({ room_id: ROOM_B.room_id, invitations: [] });
  const accounts = vi.fn(async () => [{
    principal_id: "prn_reviewer_human", display_name: "Desk Reviewer", username: "reviewer",
    role: "member" as const, enabled: true, must_change: false, revision: 1,
  }]);
  const session = vi.spyOn(nativeSession, "useRequiredAccountApi").mockReturnValue({ ...createAccountApi(), rooms, accounts,
    mailDirectory: async () => ({ email_enabled: false, setup: [], verified: [] }),
  });
  vi.useFakeTimers();
  try {
    await act(async () => {
      render(<AccountDialog principal={{ display_name: "Demo Owner", role: "owner" }} access
        initialRoom={ROOM_B.room_id} inbox={null} close={vi.fn()} signOut={vi.fn()} changePassword={vi.fn()} />);
    });
    screen.getByLabelText("Access for Desk Reviewer").focus();
    expect(accounts).toHaveBeenCalledTimes(1);
    vi.mocked(rooms.listInvitations).mockRejectedValueOnce(new Error("Connection interrupted"));
    await act(async () => { await vi.advanceTimersByTimeAsync(2500); });
    expect(screen.getByRole("alert")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove" })).toBeNull();
    expect(document.activeElement).toBe(screen.getByLabelText("Room"));
    await act(async () => { await vi.advanceTimersByTimeAsync(2500); });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByLabelText("Access for Desk Reviewer")).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByLabelText("Room"));
    expect(accounts).toHaveBeenCalledTimes(3);
  } finally {
    session.mockRestore();
    vi.useRealTimers();
  }
});

describe("Typed room REST client (apps/web/src/api/rooms.ts)", () => {
  it("calls room lifecycle, draft, read-state, and presence endpoints with same-origin credentials", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      expect(init?.credentials).toBe("same-origin");
      if (url.endsWith("/api/v1/rooms/room_night_wire/presence")) {
        return new Response(JSON.stringify(PRESENCE_FIXTURE), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire")) {
        return new Response(JSON.stringify(makeRoomDetail(ROOM_A)), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("{}", { status: 404 });
    });

    const client = createRoomsApiClient({ fetchImplementation: fetchMock });
    const detail = await client.getRoom("room_night_wire");
    const presence = await client.getPresence("room_night_wire");

    expect(detail.room.room_id).toBe("room_night_wire");
    expect(presence.durable).toBe(false);
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("accepts HTTP 200 RoomDetail from renewRoom and promoteRoom and rejects single-defect bot invitations", async () => {
    const promotedDetail = makeRoomDetail({
      ...ROOM_B,
      room_kind: "persistent",
      expires_at: null,
      revision: 3,
    });
    const validBotInvitation = {
      invitation_id: "inv_bot_1",
      room_id: "room_night_wire",
      room_title: "Night Wire",
      invitation_code: "code_valid123",
      invitee_principal_id: "prn_wire_bot",
      invitee_kind: "bot",
      invitee_display_name: "Desk Wire",
      invited_by_principal_id: "prn_owner_human",
      room_role: "member",
      status: "pending",
      revision: 1,
      history_boundary: {
        mode: "future_only",
        visible_from_seq: 10,
        summary: "Future only",
      },
      included_context_summary: "Future only",
      bot_disclosure: {
        operator_name: "TerminalQ Local Runtime",
        processing_destination: "local-loopback-synthetic",
        requested_capabilities: ["room.read"],
        effective_permissions: ["room.read"],
        personal_resource_access_granted: false,
        private_publish_permission_granted: false,
      },
      owner_confirmed_disclosure: true,
      created_at: "2026-01-15T14:00:00Z",
      expires_at: "2026-01-16T14:00:00Z",
    };

    let invitationPayload: Record<string, unknown> = validBotInvitation;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/renew") || url.endsWith("/promote")) {
        return new Response(JSON.stringify(promotedDetail), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      if (url.endsWith("/invitations")) {
        return new Response(JSON.stringify(invitationPayload), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("{}", { status: 404 });
    });

    const client = createRoomsApiClient({ fetchImplementation: fetchMock });
    const renewed = await client.renewRoom("room_temp_scratch", {
      extend_hours: 24,
      expected_revision: 2,
    });
    const promoted = await client.promoteRoom("room_temp_scratch", {
      confirm_promotion: true,
      expected_revision: 2,
    });
    expect(renewed.room.room_id).toBe("room_temp_scratch");
    expect(promoted.policy.room_kind).toBe("persistent");

    const inviteRequest = {
      invitee_principal_id: "prn_wire_bot",
      invitee_kind: "bot" as const,
      room_role: "member" as const,
      history_mode: "future_only" as const,
      confirm_bot_disclosure: true,
      idempotency_key: "idem_inv_check",
    };

    // Positive control: valid baseline bot invitation must pass validation
    await expect(client.createInvitation("room_night_wire", inviteRequest)).resolves.toMatchObject({
      invitation_id: "inv_bot_1",
    });

    // Single defect 1: invalid invitation_code (contains period)
    invitationPayload = { ...validBotInvitation, invitation_code: "bad.code" };
    await expect(client.createInvitation("room_night_wire", inviteRequest)).rejects.toBeInstanceOf(
      ApiPayloadError,
    );

    // Single defect 2: owner_confirmed_disclosure false on bot invitation
    invitationPayload = { ...validBotInvitation, owner_confirmed_disclosure: false };
    await expect(client.createInvitation("room_night_wire", inviteRequest)).rejects.toBeInstanceOf(
      ApiPayloadError,
    );

    // Single defect 3: missing bot_disclosure on bot invitation
    const { bot_disclosure: _omitted, ...withoutDisclosure } = validBotInvitation;
    void _omitted;
    invitationPayload = withoutDisclosure;
    await expect(client.createInvitation("room_night_wire", inviteRequest)).rejects.toBeInstanceOf(
      ApiPayloadError,
    );
  });

  it("parses HTTP 409 RoomConflictProblem into RoomConflictProblemError and rejects invalid IDs or payloads", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/promote")) {
        return new Response(
          JSON.stringify({
            type: "https://terminalq.local/problems/room-conflict",
            title: "Conflict",
            status: 409,
            detail: "The room operation could not be completed because of a conflict.",
            code: "room_expired",
            instance: "/api/v1/rooms/room_temp_scratch/promote",
          }),
          {
            status: 409,
            headers: { "content-type": "application/problem+json" },
          },
        );
      }
      return new Response('{"broken": true}', {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    });

    const client = createRoomsApiClient({ fetchImplementation: fetchMock });

    await expect(client.getRoom("INVALID ID")).rejects.toBeInstanceOf(RangeError);
    await expect(client.getRoom("room_night_wire")).rejects.toBeInstanceOf(ApiPayloadError);

    try {
      await client.promoteRoom("room_temp_scratch", {
        confirm_promotion: true,
        expected_revision: 2,
      });
      expect.unreachable("Expected RoomConflictProblemError");
    } catch (error) {
      expect(isRoomConflictProblemError(error)).toBe(true);
      if (isRoomConflictProblemError(error)) {
        expect(error.code).toBe("room_expired");
        expect(error.status).toBe(409);
      }
    }
  });
});

describe("useRoomsWorkspace hook (drafts, reading positions, unread isolation, background activity)", () => {
  it("preserves unsent drafts and reading positions per user and per room across switches", async () => {
    const stubClient = createStubRoomsClient();
    const { result, rerender } = renderHook(
      ({ principalId }: { principalId: string }) =>
        useRoomsWorkspace({
          principalId,
          initialRooms: [ROOM_A, ROOM_B],
          initialActiveRoomId: ROOM_A.room_id,
          roomsClient: stubClient,
          autoLoad: false,
        }),
      { initialProps: { principalId: "prn_owner_human" } },
    );

    act(() => {
      result.current.updateDraft(ROOM_A.room_id, { body: "Owner unsent question for QUILL" });
      result.current.saveReadingPosition(ROOM_A.room_id, {
        contributionId: "ctb_0009",
        scrollTop: 420,
      });
    });

    act(() => {
      result.current.selectRoom(ROOM_B.room_id, {
        contributionId: "ctb_0009",
        scrollTop: 420,
      });
    });

    expect(result.current.activeRoomId).toBe(ROOM_B.room_id);
    expect(result.current.activeDraft.body).toBe("");
    expect(result.current.hasUnsentDraftByRoomId[ROOM_A.room_id]).toBe(true);

    act(() => {
      result.current.updateDraft(ROOM_B.room_id, { body: "Temporary room comparison note" });
      result.current.saveReadingPosition(ROOM_B.room_id, {
        contributionId: "ctb_temp_3",
        scrollTop: 180,
      });
    });

    // Switch back to Room A and confirm both draft and reading position were preserved.
    act(() => {
      result.current.selectRoom(ROOM_A.room_id);
    });
    expect(result.current.activeDraft.body).toBe("Owner unsent question for QUILL");
    expect(result.current.activeReadingPosition.contributionId).toBe("ctb_0009");
    expect(result.current.activeReadingPosition.scrollTop).toBe(420);

    // Switch user principal: Room A's draft and reading position must be isolated per user.
    rerender({ principalId: "prn_reviewer_human" });
    expect(result.current.activeDraft.body).toBe("");
    expect(result.current.activeReadingPosition.scrollTop).toBe(0);

    // Switch back to original user: draft and reading position are still intact.
    rerender({ principalId: "prn_owner_human" });
    expect(result.current.activeDraft.body).toBe("Owner unsent question for QUILL");
    expect(result.current.activeReadingPosition.scrollTop).toBe(420);
  });

  it("updates background room unread counts without switching rooms or altering active reading state", async () => {
    const stubClient = createStubRoomsClient();
    const { result } = renderHook(() =>
      useRoomsWorkspace({
        principalId: "prn_owner_human",
        initialRooms: [ROOM_A, ROOM_B],
        initialActiveRoomId: ROOM_A.room_id,
        roomsClient: stubClient,
        autoLoad: false,
      }),
    );

    act(() => {
      result.current.updateDraft(ROOM_A.room_id, { body: "Still typing in Night Wire" });
      result.current.saveReadingPosition(ROOM_A.room_id, {
        contributionId: "ctb_0004",
        scrollTop: 310,
      });
    });

    act(() => {
      result.current.applyBackgroundActivity({
        roomId: ROOM_B.room_id,
        unreadCounts: {
          unread_replies: 4,
          unread_mentions: 2,
          unread_approvals: 1,
        },
        announcement: "New replies in Q4 Earnings Scratchpad",
      });
    });

    expect(result.current.activeRoomId).toBe(ROOM_A.room_id);
    expect(result.current.activeDraft.body).toBe("Still typing in Night Wire");
    expect(result.current.activeReadingPosition.scrollTop).toBe(310);
    expect(result.current.unreadByRoomId[ROOM_B.room_id]).toEqual({
      unread_replies: 4,
      unread_mentions: 2,
      unread_approvals: 1,
    });
    expect(result.current.announcement).toBe("New replies in Q4 Earnings Scratchpad");
  });

  it("advances read state monotonically without regressing last_read_seq", async () => {
    const stubClient = createStubRoomsClient();
    const { result } = renderHook(() =>
      useRoomsWorkspace({
        principalId: "prn_owner_human",
        initialRooms: [ROOM_A],
        initialActiveRoomId: ROOM_A.room_id,
        roomsClient: stubClient,
        autoLoad: false,
      }),
    );

    await act(async () => {
      await result.current.advanceReadState(ROOM_A.room_id, 45, {
        contributionId: "ctb_0045",
      });
    });
    expect(result.current.activeReadingPosition.lastReadSeq).toBe(45);

    // Attempting to send an older sequence must clamp to 45 AND preserve contributionId ctb_0045.
    await act(async () => {
      await result.current.advanceReadState(ROOM_A.room_id, 20, {
        contributionId: "ctb_0020",
      });
    });
    expect(result.current.activeReadingPosition.lastReadSeq).toBe(45);
    expect(result.current.activeReadingPosition.contributionId).toBe("ctb_0045");
    expect(stubClient.updateReadState).toHaveBeenLastCalledWith(
      ROOM_A.room_id,
      expect.objectContaining({
        last_read_seq: 45,
        reading_position_contribution_id: "ctb_0045",
      }),
    );
  });

  it("clears rooms, presence, and invitations on principal sign-out", async () => {
    const stubClient = createStubRoomsClient();
    const { result, rerender } = renderHook(
      ({ principalId }: { principalId: string | null }) =>
        useRoomsWorkspace({
          principalId,
          initialRooms: [ROOM_A, ROOM_B],
          initialActiveRoomId: ROOM_A.room_id,
          roomsClient: stubClient,
          autoLoad: false,
        }),
      { initialProps: { principalId: "prn_owner_human" as string | null } },
    );

    await act(async () => {
      await result.current.refreshPresence(ROOM_A.room_id);
    });
    expect(result.current.rooms).toHaveLength(2);
    expect(result.current.activePresence).not.toBeNull();

    rerender({ principalId: null });
    expect(result.current.rooms).toHaveLength(0);
    expect(result.current.activeRoomId).toBeNull();
    expect(result.current.activePresence).toBeNull();
    expect(result.current.unreadByRoomId).toEqual({});
  });
});

describe("RoomsRail component (unread counters, background activity, presence vs bot availability, DISSENT)", () => {
  it("displays separated unread reply/mention/approval counters and never steals focus or scrolls on background updates", () => {
    const scrollIntoViewSpy = vi.fn();
    Element.prototype.scrollIntoView = scrollIntoViewSpy;

    function Harness() {
      const [activeRoomId, setActiveRoomId] = useState<string>(ROOM_A.room_id);
      const [unread, setUnread] = useState<Record<string, NonNullable<RoomSummary["unread_counts"]>>>({
        [ROOM_A.room_id]: { unread_replies: 2, unread_mentions: 1, unread_approvals: 0 },
        [ROOM_B.room_id]: { unread_replies: 0, unread_mentions: 0, unread_approvals: 1 },
      });

      return (
        <div>
          <RoomsRail
            rooms={[ROOM_A, ROOM_B]}
            activeRoomId={activeRoomId}
            onSelectRoom={setActiveRoomId}
            unreadByRoomId={unread}
            hasUnsentDraftByRoomId={{ [ROOM_A.room_id]: true }}
            members={MEMBERS_FIXTURE}
            presence={PRESENCE_FIXTURE}
          />
          <textarea aria-label="Composer draft" defaultValue="Writing in Night Wire" />
          <button
            type="button"
            onClick={() =>
              setUnread((prev) => ({
                ...prev,
                [ROOM_B.room_id]: { unread_replies: 5, unread_mentions: 3, unread_approvals: 2 },
              }))
            }
          >
            Simulate background activity
          </button>
        </div>
      );
    }

    render(<Harness />);

    expect(screen.getByTestId(`unread-replies-${ROOM_A.room_id}`).textContent).toBe("2 unread replies");
    expect(screen.getByTestId(`unread-mentions-${ROOM_A.room_id}`).textContent).toBe("1 mention");
    expect(screen.getByTestId(`unread-approvals-${ROOM_B.room_id}`).textContent).toBe("1 approval");
    expect(screen.getByTestId(`room-draft-badge-${ROOM_A.room_id}`).textContent).toBe("Draft saved");

    const composer = screen.getByLabelText("Composer draft");
    composer.focus();
    expect(document.activeElement).toBe(composer);

    // Trigger background room activity while user is focused in composer.
    fireEvent.click(screen.getByRole("button", { name: "Simulate background activity" }));
    composer.focus();

    // Active room must still be ROOM_A, unread counts updated in ROOM_B, no scrollIntoView triggered.
    const roomAButton = screen.getByRole("button", { name: /Night Wire/i });
    expect(roomAButton.getAttribute("aria-current")).toBe("page");
    expect(screen.getByTestId(`unread-replies-${ROOM_B.room_id}`).textContent).toBe("5 unread replies");
    expect(screen.getByTestId(`unread-mentions-${ROOM_B.room_id}`).textContent).toBe("3 mentions");
    expect(screen.getByTestId(`unread-approvals-${ROOM_B.room_id}`).textContent).toBe("2 approvals");
    expect(document.activeElement).toBe(composer);
    expect(scrollIntoViewSpy).not.toHaveBeenCalled();
  });

  it("distinguishes transient human presence from bot availability/work/approval waits/pauses and keeps DISSENT separate from availability", () => {
    render(
      <RoomsRail
        rooms={[ROOM_A, ROOM_B]}
        activeRoomId={ROOM_A.room_id}
        onSelectRoom={vi.fn()}
        members={MEMBERS_FIXTURE}
        presence={PRESENCE_FIXTURE}
        botDissentNotes={[
          {
            principalId: "prn_risk_bot",
            contributionId: "ctb_dissent_1",
          },
        ]}
      />,
    );

    // Transient human presence in words
    expect(screen.getByTestId("human-presence-prn_owner_human").textContent).toContain(
      "owner · Online · typing",
    );
    expect(screen.getByTestId("human-presence-prn_reviewer_human").textContent).toContain(
      "Away",
    );

    const owner = screen.getByRole("button", { name: /4 bots/ });
    expect(owner.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("bot-availability-prn_wire_bot")).toBeNull();
    fireEvent.click(owner);
    expect(owner.getAttribute("aria-expanded")).toBe("true");
    // Bot operational availability, work, approval waits, pauses in words
    expect(screen.getByTestId("bot-availability-prn_wire_bot").textContent).toContain(
      "Working on Q4 filings",
    );
    expect(screen.getByTestId("bot-availability-prn_approval_bot").textContent).toContain(
      "Awaiting approval for portfolio read",
    );
    expect(screen.getByTestId("bot-availability-prn_paused_bot").textContent).toContain(
      "Paused by room owner",
    );

    // Risk Desk has a DISSENT on a contribution, yet its bot availability MUST remain "available"
    const riskButton = screen.getByRole("button", { name: /Risk Desk/i });
    expect(riskButton.getAttribute("data-bot-availability")).toBe("available");
    expect(screen.getByTestId("bot-availability-prn_risk_bot").textContent).toContain(
      "Available for risk checks",
    );
    expect(screen.getByTestId("bot-dissent-note-prn_risk_bot").textContent).toContain(
      "Dissent on 1 contribution (does not affect availability)",
    );
  });

  it("supports keyboard navigation across rooms and roster buttons", () => {
    render(
      <RoomsRail
        rooms={[ROOM_A, ROOM_B]}
        activeRoomId={ROOM_A.room_id}
        onSelectRoom={vi.fn()}
        members={MEMBERS_FIXTURE}
        presence={PRESENCE_FIXTURE}
      />,
    );

    const roomA = screen.getByRole("button", { name: /Night Wire/i });
    const roomB = screen.getByRole("button", { name: /Q4 Earnings Scratchpad/i });

    roomA.focus();
    fireEvent.keyDown(roomA, { key: "ArrowDown" });
    expect(document.activeElement).toBe(roomB);

    fireEvent.keyDown(roomB, { key: "Home" });
    expect(document.activeElement).toBe(roomA);

    fireEvent.keyDown(roomA, { key: "End" });
    expect(document.activeElement).toBe(roomB);
  });
});

describe("RoomCreateDialog (persistent vs temporary rules, roster presets, promotion confirmation)", () => {
  it("shows all temporary room rules before creation, requires acknowledgement, and supports preset or empty roster", async () => {
    const onCreateRoom = vi.fn();
    render(
      <RoomCreateDialog
        open
        mode="create"
        presets={[
          {
            preset_id: "preset_night_wire",
            label: "Night Wire desk",
            description: "Starts with the attributed research and risk desk bots.",
            bot_principal_ids: ["prn_wire_bot", "prn_risk_bot"],
          },
        ]}
        onClose={vi.fn()}
        onCreateRoom={onCreateRoom}
      />,
    );

    fireEvent.change(screen.getByLabelText("Room title"), {
      target: { value: "Temp Research Room" },
    });

    // Switch to temporary room
    fireEvent.click(screen.getByLabelText(/Temporary room/i));

    const rulesBox = screen.getByTestId("temporary-room-rules");
    expect(rulesBox.textContent).toContain("24 hours");
    expect(rulesBox.textContent).toContain("Excluded from workspace backups");
    expect(rulesBox.textContent).toContain("within one hour after expiry");
    expect(rulesBox.textContent).toContain("Only a record of deletion remains, without room content");
    expect(rulesBox.textContent).toContain("Saving memories is off by default");

    const submitButton = screen.getByTestId("create-room-submit") as HTMLButtonElement;
    expect(submitButton.disabled).toBe(true);

    // Acknowledge temporary rules and pick Night Wire preset
    fireEvent.click(screen.getByTestId("acknowledge-temporary-checkbox"));
    fireEvent.click(screen.getByLabelText(/Night Wire desk/i));
    expect(submitButton.disabled).toBe(false);

    fireEvent.click(submitButton);

    await waitFor(() => {
      expect(onCreateRoom).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Temp Research Room",
          room_kind: "temporary",
          ttl_hours: 24,
          acknowledge_temporary_exceptions: true,
          preset_id: "preset_night_wire",
          initial_bot_principal_ids: ["prn_wire_bot", "prn_risk_bot"],
        }),
      );
    });
  });

  it("requires explicit owner confirmation to promote a temporary room and returns focus on Escape", async () => {
    const onPromoteRoom = vi.fn();

    function PromotionHarness() {
      const [open, setOpen] = useState(false);
      return (
        <div>
          <button type="button" onClick={() => setOpen(true)}>
            Promote room trigger
          </button>
          <RoomCreateDialog
            open={open}
            mode="promote"
            promotionTarget={{
              room_id: "room_temp_scratch",
              title: "Q4 Earnings Scratchpad",
              revision: 2,
              expires_at: "2026-01-16T14:30:00Z",
            }}
            onClose={() => setOpen(false)}
            onPromoteRoom={onPromoteRoom}
          />
        </div>
      );
    }

    render(<PromotionHarness />);
    const trigger = screen.getByRole("button", { name: "Promote room trigger" });
    trigger.focus();
    fireEvent.click(trigger);

    const confirmSubmit = screen.getByTestId("confirm-promotion-submit") as HTMLButtonElement;
    expect(confirmSubmit.disabled).toBe(true);

    fireEvent.click(screen.getByTestId("confirm-promotion-checkbox"));
    expect(confirmSubmit.disabled).toBe(false);
    fireEvent.click(confirmSubmit);

    await waitFor(() => {
      expect(onPromoteRoom).toHaveBeenCalledWith(
        "room_temp_scratch",
        expect.objectContaining({
          confirm_promotion: true,
          expected_revision: 2,
        }),
      );
    });

    // Escape closes dialog and restores focus to trigger button
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });
});

describe("RoomInviteDialog (history boundary, included context, bot disclosure, accept preview)", () => {
  const BOT_CANDIDATES: readonly InvitableBotCandidate[] = [
    {
      principal_id: "prn_wire_bot",
      display_name: "Desk Wire",
      handle: "@wire",
      disclosure: {
        operator_name: "TerminalQ Local Runtime",
        processing_destination: "local-loopback-synthetic",
        requested_capabilities: ["room.read", "room.dispatch", "handoff.request"],
        effective_permissions: ["room.read", "room.dispatch"],
        personal_resource_access_granted: false,
        private_publish_permission_granted: false,
      },
    },
  ];

  it("displays role, future-only or explicit-range history boundary, included context, and bot disclosure before confirmation", async () => {
    const onCreateInvitation = vi.fn();
    render(
      <RoomInviteDialog
        open
        mode="create"
        roomTitle="Night Wire"
        currentWatermarkSeq={42}
        rosterRevision={3}
        botCandidates={BOT_CANDIDATES}
        onClose={vi.fn()}
        onCreateInvitation={onCreateInvitation}
      />,
    );

    // Default history boundary is future_only and included context is shown
    const contextBox = screen.getByTestId("invite-create-context-summary");
    expect(contextBox.textContent).toContain("Future messages only");

    // Switch to bot participant
    fireEvent.change(screen.getByLabelText("Participant type"), {
      target: { value: "bot" },
    });

    expect(screen.getByTestId("bot-disclosure-operator").textContent).toBe(
      "TerminalQ Local Runtime",
    );
    expect(screen.getByTestId("bot-disclosure-destination").textContent).toBe(
      "local-loopback-synthetic",
    );
    expect(screen.getByTestId("bot-disclosure-capabilities").textContent).toBe(
      "room.read, room.dispatch, handoff.request",
    );
    expect(screen.getByTestId("bot-disclosure-permissions").textContent).toBe(
      "room.read, room.dispatch",
    );

    const submit = screen.getByTestId("create-invite-submit") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);

    // Switch to explicit range history boundary and confirm bot disclosure
    fireEvent.click(screen.getByLabelText(/Include earlier messages/i));
    fireEvent.change(screen.getByLabelText("First visible sequence number"), {
      target: { value: "12" },
    });
    fireEvent.click(screen.getByTestId("confirm-bot-disclosure-checkbox"));
    expect(submit.disabled).toBe(false);

    fireEvent.click(submit);

    await waitFor(() => {
      expect(onCreateInvitation).toHaveBeenCalledWith(
        expect.objectContaining({
          invitee_principal_id: "prn_wire_bot",
          invitee_kind: "bot",
          room_role: "viewer",
          history_mode: "explicit_range",
          history_visible_from_seq: 12,
          confirm_bot_disclosure: true,
          expected_roster_revision: 3,
        }),
      );
    });
  });

  it("shows pre-join role, history boundary, and included context in accept mode and requires confirmation", async () => {
    const onAcceptInvitation = vi.fn();
    const preview: RoomInvitationPreview = {
      invitation: {
        invitation_id: "inv_001",
        room_id: "room_night_wire",
        room_title: "Night Wire",
        invitation_code: "code_abc123",
        invitee_principal_id: "prn_reviewer_human",
        invitee_kind: "human",
        invitee_display_name: "Desk Reviewer",
        invited_by_principal_id: "prn_owner_human",
        room_role: "viewer",
        status: "pending",
        revision: 1,
        history_boundary: {
          mode: "future_only",
          visible_from_seq: 42,
          visible_through_seq: null,
          summary: "Future messages starting at sequence 42 only.",
        },
        included_context_summary: "Active roster and future authorized dispatches.",
        owner_confirmed_disclosure: true,
        created_at: "2026-01-15T14:00:00Z",
        expires_at: "2026-01-16T14:00:00Z",
      },
      personal_resource_access_granted: false,
      private_publish_permission_granted: false,
      can_accept: true,
    };

    render(
      <RoomInviteDialog
        open
        mode="accept"
        preview={preview}
        onClose={vi.fn()}
        onAcceptInvitation={onAcceptInvitation}
      />,
    );

    expect(screen.getByTestId("invite-accept-role").textContent).toBe("viewer");
    expect(screen.getByTestId("invite-accept-boundary").textContent).toContain(
      "Future messages only",
    );
    expect(screen.getByTestId("invite-accept-context").textContent).toContain(
      "Active roster and future authorized dispatches.",
    );

    const acceptSubmit = screen.getByTestId("confirm-accept-invite-submit") as HTMLButtonElement;
    expect(acceptSubmit.disabled).toBe(true);

    fireEvent.click(screen.getByTestId("confirm-accept-invite-checkbox"));
    expect(acceptSubmit.disabled).toBe(false);
    fireEvent.click(acceptSubmit);

    await waitFor(() => {
      expect(onAcceptInvitation).toHaveBeenCalledWith(
        "inv_001",
        expect.objectContaining({
          confirm_role_and_boundary: true,
          invitation_code: "code_abc123",
        }),
      );
    });
  });

  it("rejects empty explicit-range sequence input instead of coercing to 0", () => {
    const onCreateInvitation = vi.fn();
    render(
      <RoomInviteDialog
        open
        mode="create"
        roomTitle="Night Wire"
        onClose={vi.fn()}
        onCreateInvitation={onCreateInvitation}
      />,
    );

    fireEvent.change(screen.getByLabelText("Participant ID"), {
      target: { value: "prn_reviewer_human" },
    });
    fireEvent.click(screen.getByLabelText(/Include earlier messages/i));
    fireEvent.change(screen.getByLabelText("First visible sequence number"), {
      target: { value: "" },
    });

    const form = screen.getByTestId("create-invite-submit").closest("form");
    expect(form).not.toBeNull();
    fireEvent.submit(form!);

    expect(onCreateInvitation).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toContain("non-negative sequence number");
  });

  it("invalidates bot disclosure confirmation when botCandidates is replaced while open", () => {
    const botB: InvitableBotCandidate = {
      principal_id: "prn_other_bot",
      display_name: "External Bot",
      disclosure: {
        operator_name: "External Operator",
        processing_destination: "remote-region-x",
        requested_capabilities: ["room.read"],
        effective_permissions: ["room.read"],
        personal_resource_access_granted: false,
        private_publish_permission_granted: false,
      },
    };

    const { rerender } = render(
      <RoomInviteDialog
        open
        mode="create"
        roomTitle="Night Wire"
        botCandidates={BOT_CANDIDATES}
        onClose={vi.fn()}
        onCreateInvitation={vi.fn()}
      />,
    );

    fireEvent.change(screen.getByLabelText("Participant type"), {
      target: { value: "bot" },
    });
    fireEvent.click(screen.getByTestId("confirm-bot-disclosure-checkbox"));
    expect((screen.getByTestId("create-invite-submit") as HTMLButtonElement).disabled).toBe(false);

    rerender(
      <RoomInviteDialog
        open
        mode="create"
        roomTitle="Night Wire"
        botCandidates={[botB]}
        onClose={vi.fn()}
        onCreateInvitation={vi.fn()}
      />,
    );

    expect(screen.getByTestId("bot-disclosure-operator").textContent).toBe("External Operator");
    expect((screen.getByTestId("create-invite-submit") as HTMLButtonElement).disabled).toBe(true);
  });
});
