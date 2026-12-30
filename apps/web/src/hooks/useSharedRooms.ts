import { useEffect, useMemo, useState } from "react";
import { createAccountApi, type Invitation, type NativeSession } from "../api/accounts";
import type { RoomSummary } from "../api/client";
import type { RoomDetail, RoomInvitationPreview, RoomInvitationAcceptRequest } from "../api/rooms";
import type { RoomsWorkspaceLayoutProps } from "../components/RoomsWorkspaceLayout";
import type { ThreadContribution } from "../components/MessageThreadList";
import { useRoomMessageLoader, type RoomMessageList } from "./useAddressingPreview";
import { accountError } from "./useNativeSession";

type SharedRooms = {
  rooms: readonly RoomSummary[];
  invitations: Invitation[];
  active?: { detail: RoomDetail; messages: RoomMessageList; role: "member" | "viewer" };
};

export function useSharedRooms(session: NativeSession) {
  const api = useMemo(() => createAccountApi(session.session_id), [session.session_id]);
  const loadMessages = useRoomMessageLoader(api.request);
  const [preview, setPreview] = useState<RoomInvitationPreview>();
  const [busy, setBusy] = useState(false);
  const [inviteError, setInviteError] = useState("");
  const [selected, select] = useState<string>();
  const [version, reload] = useState(0);
  const [data, setData] = useState<SharedRooms>();
  const [error, setError] = useState("");
  const [drafts, setDrafts] = useState<Record<string, string>>({});

  useEffect(() => {
    if (session.principal.role !== "member") return;
    const controller = new AbortController();
    const { signal } = controller;
    let timer: number;
    async function load() {
      try {
        const [list, invitations] = await Promise.all([api.rooms.listRooms(signal), api.inbox(signal)]);
        const rooms = list.rooms.filter((room) => room.room_status === "active" && room.profile === "general");
        const next: SharedRooms = { rooms, invitations };
        const roomId = (rooms.find((room) => room.room_id === selected) ?? rooms[0])?.room_id;
        if (roomId) {
          const [detail, messages] = await Promise.all([
            api.rooms.getRoom(roomId, signal),
            loadMessages(roomId, signal),
          ]);
          const role = detail.members.find((member) =>
            member.principal_id === session.principal.principal_id && member.status === "active")?.room_role;
          if (detail.room.room_id !== roomId || messages?.room_id !== roomId ||
              detail.policy.room_status !== "active" || (role !== "member" && role !== "viewer")) throw new Error();
          next.active = { detail, messages, role };
        }
        if (!signal.aborted) {
          // A newly active room never displaces a still-authorized open conversation.
          if (roomId !== selected) select(roomId);
          setData(next);
          setError("");
          setDrafts((current) => {
            const writable = new Set(rooms.filter((room) => room.room_role === "member").map((room) => room.room_id));
            return Object.keys(current).every((id) => writable.has(id)) ? current :
              Object.fromEntries(Object.entries(current).filter(([id]) => writable.has(id)));
          });
        }
      } catch (error) {
        if (signal.aborted) return;
        setData(undefined);
        setError(accountError(error));
      } finally {
        if (!signal.aborted) timer = window.setTimeout(load, 2500);
      }
    }
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, loadMessages, selected, session, version]);

  const refresh = () => reload((version) => version + 1);
  async function review(id: string) {
    setBusy(true);
    setInviteError("");
    try {
      const result = await api.rooms.getInvitationPreview(id);
      if (result.invitation.invitation_id !== id || result.invitation.invitee_principal_id !== session.principal.principal_id) {
        throw new Error();
      }
      setPreview(result);
    } catch (error) {
      setInviteError(accountError(error));
      refresh();
    } finally {
      setBusy(false);
    }
  }

  async function accept(id: string, request: RoomInvitationAcceptRequest) {
    setBusy(true);
    setInviteError("");
    try {
      const result = await api.rooms.acceptInvitation(id, request);
      setPreview(undefined);
      select(result.room_id);
      refresh();
      return true;
    } catch (error) {
      setInviteError(accountError(error));
      refresh();
      return false;
    } finally {
      setBusy(false);
    }
  }

  const active = data?.active;
  const room: RoomsWorkspaceLayoutProps | undefined = active ? {
    rooms: data?.rooms ?? [],
    activeRoomId: active.detail.room.room_id,
    activeRoomTitle: active.detail.room.title,
    activeRoomProfile: active.detail.room.profile,
    activeRoomKind: active.detail.policy.room_kind,
    activeRoomMode: session.mode,
    activeRoomStatus: active.detail.policy.room_status,
    sharedRole: active.role,
    members: active.detail.members,
    sharedHistoryStart: active.messages.history_visible_from_seq,
    contributions: active.messages.items as readonly ThreadContribution[],
    evidence: [],
    onSelectRoom: select,
    composerPolicy: active.role === "member" ? active.detail.policy : null,
    onMessageSent: refresh,
    draftValue: drafts[active.detail.room.room_id] ?? "",
    onDraftChange: (id, body) => setDrafts((current) => ({ ...current, [id]: body })),
    hasUnsentDraftByRoomId: Object.fromEntries(Object.entries(drafts).map(([id, draft]) => [id, !!draft])),
  } : undefined;

  return {
    invitations: data?.invitations, room, error, inviteError, preview, busy, review, accept,
    dismiss: () => { if (!busy) { setPreview(undefined); setInviteError(""); } },
  };
}
