import { useEffect, useState } from "react";
import type { Account } from "../api/accounts";
import type { AccessRequestList, AccountMail, Delivery } from "../api/accountAccess";
import type { RoomSummary } from "../api/client";
import {
  inviteWithCurrentRoster, type RoomInvitation, type RoomInvitationCreateRequest, type RoomMemberList,
} from "../api/rooms";
import { accountError, useRequiredAccountApi } from "./useNativeSession";

type Access = { roomId: string; roster: RoomMemberList; pending: RoomInvitation[] };

export function mailNotice(result: Delivery, label: string) {
  if (result === "accepted") return label + " requested.";
  if (result === "limited") return "Email limit reached. Wait at least a minute before trying again.";
  return "Couldn’t send the email. Try sending it again.";
}

export function useAccountAdmin(enabled: boolean, initialRoom: string | undefined, showingAccess: boolean) {
  const api = useRequiredAccountApi();
  const [accounts, setAccounts] = useState<Account[]>();
  const [queue, setQueue] = useState<AccessRequestList>();
  const [queueError, setQueueError] = useState("");
  const [mail, setMail] = useState<AccountMail>();
  const [rooms, setRooms] = useState<RoomSummary[]>();
  const [selected, selectRoom] = useState(initialRoom);
  const [access, setAccess] = useState<Access>();
  const [error, setError] = useState("");
  const [accessError, setAccessError] = useState("");
  const [version, reload] = useState(0);
  const room = rooms?.find((item) => item.room_id === selected) ?? rooms?.[0];
  const roomId = room?.room_id;

  // Only the owner’s visible People list needs private inquiries. Never
  // replace the person under review when another window changes the queue.
  useEffect(() => {
    if (!enabled || showingAccess) return;
    const controller = new AbortController();
    const { signal } = controller;
    let timer: number;
    async function loadRequests() {
      try {
        const result = await api.accessRequests(signal);
        if (signal.aborted) return;
        setQueue(result);
        setQueueError("");
        if (!result.enabled) return;
      } catch {
        if (signal.aborted) return;
        setQueue(undefined);
        setQueueError("Couldn’t load access requests. Trying again shortly.");
      }
      timer = window.setTimeout(loadRequests, 10000);
    }
    void loadRequests();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
      setQueue(undefined);
      setQueueError("");
    };
  }, [api, enabled, showingAccess, version]);

  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    const { signal } = controller;
    setError("");
    let timer: number;
    // Stop polling as soon as the last member finishes email setup.
    async function loadPeople() {
      try {
        const [directory, delivery] = await Promise.all([api.accounts(signal), api.mailDirectory(signal)]);
        if (signal.aborted) return;
        setAccounts(directory);
        setMail(delivery);
        setError("");
        if (delivery.email_enabled && directory.some((account) => account.enabled && delivery.setup.includes(account.principal_id))) {
          timer = window.setTimeout(loadPeople, 4000);
        }
      } catch (error) {
        if (!signal.aborted) setError(accountError(error));
      }
    }
    if (showingAccess) {
      void api.rooms.listRooms(signal).then((list) => {
        if (signal.aborted) return;
        setRooms(list.rooms.filter((item) => item.room_role === "owner" &&
          item.room_status === "active" && item.profile === "general"));
      }).catch((error) => { if (!signal.aborted) setError(accountError(error)); });
    } else void loadPeople();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, enabled, showingAccess, version]);

  useEffect(() => {
    if (!enabled || !roomId || !showingAccess) return;
    const controller = new AbortController();
    const { signal } = controller;
    let timer: number;
    setAccess(undefined);
    setAccessError("");
    // Only watch the visible list. Keep open forms and confirmations intact.
    const load = async () => {
      try {
        const [roster, result, directory, delivery] = await Promise.all([
          api.rooms.listMembers(roomId, signal), api.rooms.listInvitations(roomId, signal), api.accounts(signal),
          api.mailDirectory(signal),
        ]);
        if (signal.aborted) return;
        if (roster.room_id !== roomId || result.room_id !== roomId) throw new Error();
        // Another owner window can create or disable people without a roster change.
        setAccounts(directory);
        setMail(delivery);
        setAccess({ roomId, roster, pending: result.invitations.filter((item) => item.status === "pending") });
        setAccessError("");
      } catch (error) {
        if (signal.aborted) return;
        setAccess(undefined);
        setAccessError(accountError(error));
      }
      timer = window.setTimeout(load, 2500);
    };
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, enabled, roomId, showingAccess, version]);

  const current = roomId === access?.roomId ? access : undefined;
  const members = current?.roster.members.filter((m) => m.status === "active" && m.kind === "human" && m.room_role !== "owner") ?? [];
  const pending = current?.pending.filter((item) => item.invitee_kind === "human") ?? [];
  const eligible = accounts?.filter((a) => a.role === "member" && a.enabled &&
    !members.some((m) => a.principal_id === m.principal_id) &&
    !pending.some((invite) => a.principal_id === invite.invitee_principal_id)) ?? [];

  return {
    accounts, queue, queueError, mail, rooms, room, current, members, pending, eligible, accountError, mailNotice,
    error: enabled ? error || (showingAccess ? accessError : "") : "",
    refresh() {
      // Retire both revisions before another action can use either one.
      setAccounts(undefined);
      setAccess(undefined);
      reload((version) => version + 1);
    },
    selectRoom,
    create: api.create,
    approveRequest: (request_id: string, username: string, display_name: string) =>
      api.approveRequest({ request_id, username, display_name }),
    declineRequest: api.declineRequest,
    inviteAccount: api.inviteAccount,
    resendSetup: api.resendSetup,
    emailInvitation: api.emailInvitation,
    update: api.update,
    async invite(data: RoomInvitationCreateRequest) {
      const saved = await inviteWithCurrentRoster(api.rooms, current!.roomId, data);
      if (saved.invitee_kind !== "human" || !mail?.email_enabled || !mail.verified.includes(saved.invitee_principal_id)) return;
      // The room invitation already exists even if mail is unavailable. Only retry delivery.
      return api.emailInvitation(saved.invitation_id).catch(() => "failed" as const);
    },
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
