import { useEffect, useState } from "react";
import type { Account } from "../api/accounts";
import type { RoomSummary } from "../api/client";
import type { RoomInvitation, RoomInvitationCreateRequest, RoomMemberList } from "../api/rooms";
import { accountError, useAccountApi } from "./useNativeSession";

type Access = { roomId: string; roster: RoomMemberList; pending: RoomInvitation[] };

export function useAccountAdmin(enabled: boolean, initialRoom?: string) {
  const api = useAccountApi();
  if (!api) throw new Error("Account settings need a signed-in workspace.");
  const [accounts, setAccounts] = useState<Account[]>();
  const [rooms, setRooms] = useState<RoomSummary[]>();
  const [selected, selectRoom] = useState(initialRoom);
  const [access, setAccess] = useState<Access>();
  const [error, setError] = useState("");
  const [version, reload] = useState(0);
  const room = rooms?.find((item) => item.room_id === selected) ?? rooms?.[0];
  const roomId = room?.room_id;

  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    const { signal } = controller;
    setError("");
    void Promise.all([api.accounts(signal), api.rooms.listRooms(signal)]).then(([accounts, list]) => {
      if (signal.aborted) return;
      setAccounts(accounts);
      setRooms(list.rooms.filter((item) => item.room_role === "owner" &&
        item.room_status === "active" && item.profile === "general"));
    }).catch((error) => { if (!signal.aborted) setError(accountError(error)); });
    return () => controller.abort();
  }, [api, enabled, version]);

  useEffect(() => {
    if (!enabled || !roomId) return;
    const controller = new AbortController();
    const { signal } = controller;
    setAccess(undefined);
    void Promise.all([api.rooms.listMembers(roomId, signal), api.rooms.listInvitations(roomId, signal)])
      .then(([roster, result]) => {
        if (signal.aborted) return;
        if (roster.room_id !== roomId || result.room_id !== roomId) throw new Error();
        setAccess({ roomId, roster, pending: result.invitations.filter((item) => item.status === "pending") });
      }).catch((error) => { if (!signal.aborted) setError(accountError(error)); });
    return () => controller.abort();
  }, [api, enabled, roomId, version]);

  const current = roomId === access?.roomId ? access : undefined;
  const members = current?.roster.members.filter((m) => m.status === "active" && m.kind === "human" && m.room_role !== "owner") ?? [];
  const pending = current?.pending.filter((item) => item.invitee_kind === "human") ?? [];
  const eligible = accounts?.filter((a) => a.role === "member" && a.enabled &&
    !members.some((m) => a.principal_id === m.principal_id) &&
    !pending.some((invite) => a.principal_id === invite.invitee_principal_id)) ?? [];

  return {
    accounts, rooms, room, current, error, members, pending, eligible, accountError,
    refresh() {
      // Retire both revisions before another action can use either one.
      setAccounts(undefined);
      setAccess(undefined);
      reload((version) => version + 1);
    },
    selectRoom,
    create: api.create,
    update: api.update,
    invite: (data: RoomInvitationCreateRequest) => api.rooms.createInvitation(current!.roomId, data),
    revoke: (id: string) => api.rooms.revokeInvitation(current!.roomId, id, {
      expected_roster_revision: current!.roster.roster_revision, idempotency_key: crypto.randomUUID(),
    }),
    remove: (id: string) => api.rooms.removeMember(
      current!.roomId, id, undefined, current!.roster.roster_revision,
    ),
    setRole: (id: string, role: "viewer" | "member") => api.rooms.updateMember(current!.roomId, id, {
      room_role: role, expected_roster_revision: current!.roster.roster_revision, idempotency_key: crypto.randomUUID(),
    }),
  };
}
