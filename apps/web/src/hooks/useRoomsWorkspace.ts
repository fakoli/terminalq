import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { subscribeRoomList } from "../api/sse";
import { useAccountApi } from "./useNativeSession";
import { ApiResponseError } from "../api/client";
import {
  createRoomsApiClient,
  inviteWithCurrentRoster,
  type AddressingSelection,
  type Identifier,
  type RoomArchiveRequest,
  type RoomCreateRequest,
  type RoomDetail,
  type RoomDraft,
  type RoomDraftUpsertRequest,
  type RoomInvitation,
  type RoomInvitationAcceptRequest,
  type RoomInvitationAcceptResult,
  type RoomInvitationCreateRequest,
  type RoomInvitationPreview,
  type RoomInvitationRevokeRequest,
  type RoomLifecycleResult,
  type RoomMember,
  type RoomPresenceSnapshot,
  type RoomPresenceUpdateRequest,
  type RoomPromoteRequest,
  type RoomReadState,
  type RoomRenewRequest,
  type RoomSummary,
  type RoomsApiClient,
  type UnreadCounts,
} from "../api/rooms";

export interface RoomDraftState {
  readonly body: string;
  readonly parent_contribution_id: string | null;
  readonly addressing: AddressingSelection;
  readonly starter_id: string | null;
  readonly updated_at: string | null;
  readonly dirty: boolean;
}

export interface RoomReadingPosition {
  readonly contributionId: string | null;
  readonly scrollTop: number;
  readonly lastReadSeq: number;
  readonly revision: number;
}

export interface BackgroundRoomActivity {
  readonly roomId: Identifier;
  readonly unreadCounts?: UnreadCounts;
  readonly presence?: RoomPresenceSnapshot;
  readonly summaryPatch?: Partial<Pick<RoomSummary, "title" | "updated_at" | "contribution_count">>;
  readonly announcement?: string;
}

export type RoomsAuthorizationLossReason = "unauthorized" | "forbidden";

export interface UseRoomsWorkspaceOptions {
  readonly principalId: Identifier | null;
  readonly baseUrl?: string;
  readonly initialRooms?: readonly RoomSummary[];
  readonly initialActiveRoomId?: Identifier | null;
  readonly roomsClient?: RoomsApiClient;
  readonly autoLoad?: boolean;
  readonly presencePollIntervalMs?: number | null;
  readonly onAuthorizationLost?: (reason: RoomsAuthorizationLossReason) => void;
}

export interface RoomsWorkspaceState {
  readonly rooms: readonly RoomSummary[];
  readonly activeRoomId: Identifier | null;
  readonly activeRoomDetail: RoomDetail | null;
  readonly activeMembers: readonly RoomMember[];
  readonly activeDraft: RoomDraftState;
  readonly activeReadingPosition: RoomReadingPosition;
  readonly activePresence: RoomPresenceSnapshot | null;
  readonly roomDetailsById: Readonly<Record<string, RoomDetail>>;
  readonly unreadByRoomId: Readonly<Record<string, UnreadCounts>>;
  readonly presenceByRoomId: Readonly<Record<string, RoomPresenceSnapshot>>;
  readonly invitationsByRoomId: Readonly<Record<string, readonly RoomInvitation[]>>;
  readonly hasUnsentDraftByRoomId: Readonly<Record<string, boolean>>;
  readonly loading: boolean;
  readonly error: string | null;
  readonly announcement: string | null;
  readonly selectRoom: (
    roomId: Identifier,
    currentReadingSnapshot?: { readonly contributionId?: string | null; readonly scrollTop?: number },
  ) => void;
  readonly refreshRooms: () => Promise<void>;
  readonly refreshActiveRoom: () => Promise<void>;
  readonly updateDraft: (roomId: Identifier, patch: Partial<RoomDraftUpsertRequest>) => void;
  readonly saveDraft: (roomId: Identifier) => Promise<RoomDraft | null>;
  readonly clearDraft: (roomId: Identifier) => Promise<void>;
  readonly getDraftForRoom: (roomId: Identifier) => RoomDraftState;
  readonly getReadingPositionForRoom: (roomId: Identifier) => RoomReadingPosition;
  readonly saveReadingPosition: (
    roomId: Identifier,
    position: { readonly contributionId?: string | null; readonly scrollTop?: number },
  ) => void;
  readonly advanceReadState: (
    roomId: Identifier,
    lastReadSeq: number,
    options?: { readonly contributionId?: string | null; readonly markAllRead?: boolean },
  ) => Promise<RoomReadState | null>;
  readonly updateHumanPresence: (
    roomId: Identifier,
    request: RoomPresenceUpdateRequest,
  ) => Promise<RoomPresenceSnapshot | null>;
  readonly refreshPresence: (roomId: Identifier) => Promise<RoomPresenceSnapshot | null>;
  readonly applyBackgroundActivity: (activity: BackgroundRoomActivity) => void;
  readonly createRoom: (request: RoomCreateRequest) => Promise<RoomDetail>;
  readonly updateRoomReplyPolicy: (
    roomId: string,
    replyPolicy: {
      readonly mode: "explicit_only" | "coordinator_opt_in";
      readonly coordinator_principal_id: string | null;
      readonly allow_broadcast: boolean;
      readonly allow_handoffs: boolean;
    },
    expectedRevision: number,
    expectedPolicyRevision?: number,
  ) => Promise<RoomDetail>;
  readonly promoteRoom: (
    roomId: Identifier,
    request: RoomPromoteRequest,
  ) => Promise<RoomDetail>;
  readonly renewRoom: (
    roomId: Identifier,
    request: RoomRenewRequest,
  ) => Promise<RoomDetail>;
  readonly archiveRoom: (
    roomId: Identifier,
    request: RoomArchiveRequest,
  ) => Promise<RoomLifecycleResult>;
  readonly createInvitation: (
    roomId: Identifier,
    request: RoomInvitationCreateRequest,
  ) => Promise<RoomInvitation>;
  readonly revokeInvitation: (
    roomId: Identifier,
    invitationId: Identifier,
    request: RoomInvitationRevokeRequest,
  ) => Promise<RoomInvitation>;
  readonly loadInvitationPreview: (invitationId: Identifier) => Promise<RoomInvitationPreview>;
  readonly acceptInvitation: (
    invitationId: Identifier,
    request: RoomInvitationAcceptRequest,
  ) => Promise<RoomInvitationAcceptResult>;
  readonly setBotPaused: (roomId: string, principalId: string, paused: boolean, revision: number) => Promise<void>;
  readonly attachBotToRoom: (
    roomId: Identifier,
    botPrincipalId: Identifier,
    expectedRosterRevision?: number,
  ) => Promise<void>;
}

const DEFAULT_ADDRESSING: AddressingSelection = {
  mode: "default_policy",
};

const EMPTY_DRAFT: RoomDraftState = {
  body: "",
  parent_contribution_id: null,
  addressing: DEFAULT_ADDRESSING,
  starter_id: null,
  updated_at: null,
  dirty: false,
};

const EMPTY_READING_POSITION: RoomReadingPosition = {
  contributionId: null,
  scrollTop: 0,
  lastReadSeq: 0,
  revision: 0,
};

const ZERO_UNREAD: UnreadCounts = {
  unread_replies: 0,
  unread_mentions: 0,
  unread_approvals: 0,
};

function scopeKey(principalId: Identifier | null, roomId: Identifier): string {
  return `${principalId ?? "__anonymous__"}::${roomId}`;
}

function unreadMapFromRooms(rooms: readonly RoomSummary[]): Record<string, UnreadCounts> {
  const map: Record<string, UnreadCounts> = {};
  for (const room of rooms) {
    if (room.unread_counts) {
      map[room.room_id] = room.unread_counts;
    }
  }
  return map;
}

function isActiveRoom(room: RoomSummary): boolean {
  return room.room_status !== "archived" && room.room_status !== "expired";
}

function pickInitialRoomId(
  rooms: readonly RoomSummary[],
  explicitId: Identifier | null | undefined,
): Identifier | null {
  if (explicitId !== undefined) {
    return explicitId;
  }
  const lastSelected = rooms.find((room) => room.last_selected && isActiveRoom(room));
  if (lastSelected) {
    return lastSelected.room_id;
  }
  // Automatically start in the user's private active Night Wire room by default,
  // falling back to the first active owned room, then any active room.
  const privateNightWire = rooms.find(
    (room) => room.profile === "night_wire" && room.role === "owner" && isActiveRoom(room),
  );
  if (privateNightWire) {
    return privateNightWire.room_id;
  }
  const activeOwned = rooms.find((room) => room.role === "owner" && isActiveRoom(room));
  if (activeOwned) {
    return activeOwned.room_id;
  }
  return rooms.find(isActiveRoom)?.room_id ?? rooms[0]?.room_id ?? null;
}

function summaryFromDetail(detail: RoomDetail, lastSelected: boolean): RoomSummary {
  const role: RoomSummary["role"] = detail.room.room_role === "owner" ? "owner" : "member";
  return {
    room_id: detail.room.room_id,
    title: detail.room.title,
    profile: detail.room.profile,
    revision: detail.room.revision,
    role,
    participant_count: detail.members.filter((m) => m.status !== "removed").length,
    contribution_count: 0,
    last_selected: lastSelected,
    updated_at: detail.updated_at,
    room_kind: detail.policy.room_kind,
    room_status: detail.policy.room_status,
    ...(detail.room.room_role ? { room_role: detail.room.room_role } : {}),
    ...(detail.room.purpose !== undefined ? { purpose: detail.room.purpose } : {}),
    reply_policy: detail.policy.reply_policy,
    ...(detail.policy.expires_at !== undefined ? { expires_at: detail.policy.expires_at } : {}),
    ...(detail.policy.archived_at !== undefined ? { archived_at: detail.policy.archived_at } : {}),
    unread_counts: detail.unread.unread_counts,
    execution_limits: detail.policy.execution_limits,
  };
}

function authLossReasonFromError(error: unknown): RoomsAuthorizationLossReason | null {
  if (!(error instanceof ApiResponseError)) {
    return null;
  }
  if (error.status === 401) {
    return "unauthorized";
  }
  if (error.status === 403) {
    return "forbidden";
  }
  return null;
}

export function useRoomsWorkspace({
  principalId,
  baseUrl,
  initialRooms = [],
  initialActiveRoomId,
  roomsClient,
  autoLoad = true,
  presencePollIntervalMs = null,
  onAuthorizationLost,
}: UseRoomsWorkspaceOptions): RoomsWorkspaceState {
  const onAuthorizationLostRef = useRef(onAuthorizationLost);
  onAuthorizationLostRef.current = onAuthorizationLost;
  const nativeApi = useAccountApi();
  const resolvedClient = useMemo(
    () => roomsClient ?? nativeApi?.rooms ?? createRoomsApiClient(baseUrl ? { baseUrl } : undefined),
    [baseUrl, roomsClient, nativeApi],
  );

  const [ownerPrincipalId, setOwnerPrincipalId] = useState<Identifier | null>(principalId);
  const [rooms, setRooms] = useState<readonly RoomSummary[]>(() =>
    principalId ? initialRooms : [],
  );
  const [activeRoomId, setActiveRoomId] = useState<Identifier | null>(() =>
    principalId ? pickInitialRoomId(initialRooms, initialActiveRoomId) : null,
  );
  const [roomDetailsById, setRoomDetailsById] = useState<Readonly<Record<string, RoomDetail>>>({});
  const [unreadByRoomId, setUnreadByRoomId] = useState<Readonly<Record<string, UnreadCounts>>>(() =>
    principalId ? unreadMapFromRooms(initialRooms) : {},
  );
  const [presenceByRoomId, setPresenceByRoomId] = useState<
    Readonly<Record<string, RoomPresenceSnapshot>>
  >({});
  const [invitationsByRoomId, setInvitationsByRoomId] = useState<
    Readonly<Record<string, readonly RoomInvitation[]>>
  >({});
  const [draftsByScopeKey, setDraftsByScopeKey] = useState<
    Readonly<Record<string, RoomDraftState>>
  >({});
  const [readingPositionsByScopeKey, setReadingPositionsByScopeKey] = useState<
    Readonly<Record<string, RoomReadingPosition>>
  >({});
  const [loading, setLoading] = useState<boolean>(
    Boolean(principalId) && autoLoad && initialRooms.length === 0,
  );
  const [error, setError] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<string | null>(null);

  const isCurrentPrincipal = ownerPrincipalId === principalId;
  const scopedRooms = isCurrentPrincipal
    ? rooms
    : principalId && !autoLoad
      ? initialRooms
      : [];
  const scopedActiveRoomId = isCurrentPrincipal
    ? activeRoomId
    : principalId && !autoLoad
      ? pickInitialRoomId(initialRooms, initialActiveRoomId)
      : null;

  const draftsRef = useRef(draftsByScopeKey);
  draftsRef.current = draftsByScopeKey;
  const draftEditVersionRef = useRef<Record<string, number>>({});
  const readingPositionsRef = useRef(readingPositionsByScopeKey);
  readingPositionsRef.current = readingPositionsByScopeKey;
  const activeRoomIdRef = useRef(scopedActiveRoomId);
  activeRoomIdRef.current = scopedActiveRoomId;
  const principalIdRef = useRef(principalId);
  principalIdRef.current = principalId;
  const prevPrincipalIdRef = useRef<Identifier | null>(principalId);

  // Clear all principal-scoped room, invitation, unread, and presence state on principal change
  // or sign-out so data from a prior principal can never leak across user switches.
  useEffect(() => {
    if (prevPrincipalIdRef.current === principalId) {
      return;
    }
    prevPrincipalIdRef.current = principalId;
    setOwnerPrincipalId(principalId);
    setRooms(principalId && !autoLoad ? initialRooms : []);
    setActiveRoomId(
      principalId && !autoLoad ? pickInitialRoomId(initialRooms, initialActiveRoomId) : null,
    );
    setRoomDetailsById({});
    setUnreadByRoomId(principalId && !autoLoad ? unreadMapFromRooms(initialRooms) : {});
    setPresenceByRoomId({});
    setInvitationsByRoomId({});
    setError(null);
    setAnnouncement(null);
    setLoading(Boolean(principalId) && autoLoad);
  }, [autoLoad, initialActiveRoomId, initialRooms, principalId]);

  const loadRoomResources = useCallback(
    async (roomId: Identifier, signal?: AbortSignal): Promise<void> => {
      const capturedPrincipal = principalIdRef.current;
      if (!capturedPrincipal) {
        return;
      }
      const key = scopeKey(capturedPrincipal, roomId);
      const capturedDraftVersion = draftEditVersionRef.current[key] ?? 0;

      const [detailResult, draftResult, presenceResult] = await Promise.allSettled([
        resolvedClient.getRoom(roomId, signal),
        resolvedClient.getDraft(roomId, signal),
        resolvedClient.getPresence(roomId, signal),
      ]);

      if (signal?.aborted || principalIdRef.current !== capturedPrincipal) {
        return;
      }

      const authLossReason =
        (detailResult.status === "rejected" ? authLossReasonFromError(detailResult.reason) : null) ??
        (draftResult.status === "rejected" ? authLossReasonFromError(draftResult.reason) : null) ??
        (presenceResult.status === "rejected"
          ? authLossReasonFromError(presenceResult.reason)
          : null);
      if (authLossReason !== null) {
        setRooms([]);
        setActiveRoomId(null);
        setRoomDetailsById({});
        setUnreadByRoomId({});
        setPresenceByRoomId({});
        setInvitationsByRoomId({});
        setError("Authorization required.");
        onAuthorizationLostRef.current?.(authLossReason);
        return;
      }

      if (detailResult.status === "fulfilled") {
        const detail = detailResult.value;
        setRoomDetailsById((prev) => ({ ...prev, [roomId]: detail }));
        setUnreadByRoomId((prev) => ({ ...prev, [roomId]: detail.unread.unread_counts }));
        setReadingPositionsByScopeKey((prev) => {
          const existing = prev[key];
          const nextLastReadSeq = Math.max(existing?.lastReadSeq ?? 0, detail.unread.last_read_seq);
          const nextRevision = Math.max(existing?.revision ?? 0, detail.unread.revision);
          const nextContributionId =
            existing?.contributionId ?? detail.unread.reading_position_contribution_id ?? null;
          return {
            ...prev,
            [key]: {
              contributionId: nextContributionId,
              scrollTop: existing?.scrollTop ?? 0,
              lastReadSeq: nextLastReadSeq,
              revision: nextRevision,
            },
          };
        });
      }

      if (
        draftResult.status === "fulfilled" &&
        draftResult.value.draft &&
        (draftEditVersionRef.current[key] ?? 0) === capturedDraftVersion
      ) {
        const serverDraft = draftResult.value.draft;
        setDraftsByScopeKey((prev) => {
          if (
            prev[key]?.dirty ||
            (draftEditVersionRef.current[key] ?? 0) !== capturedDraftVersion
          ) {
            return prev;
          }
          return {
            ...prev,
            [key]: {
              body: serverDraft.body,
              parent_contribution_id: serverDraft.parent_contribution_id ?? null,
              addressing: serverDraft.addressing,
              starter_id: serverDraft.starter_id ?? null,
              updated_at: serverDraft.updated_at,
              dirty: false,
            },
          };
        });
      }

      if (presenceResult.status === "fulfilled") {
        const presence = presenceResult.value;
        setPresenceByRoomId((prev) => ({ ...prev, [roomId]: presence }));
      }
    },
    [resolvedClient],
  );

  const pendingRoomList = useRef<AbortController | null>(null);
  const refreshRooms = useCallback(async (): Promise<void> => {
    const capturedPrincipal = principalIdRef.current;
    if (!capturedPrincipal) {
      return;
    }
    pendingRoomList.current?.abort();
    const controller = new AbortController();
    pendingRoomList.current = controller;
    setLoading(true);
    setError(null);
    try {
      const list = await resolvedClient.listRooms(controller.signal);
      if (controller.signal.aborted || principalIdRef.current !== capturedPrincipal) {
        return;
      }
      setRooms(list.rooms);
      setUnreadByRoomId(unreadMapFromRooms(list.rooms));
      setActiveRoomId((current) => {
        if (current && list.rooms.some((r) => r.room_id === current)) {
          return current;
        }
        return pickInitialRoomId(list.rooms, undefined);
      });
    } catch (err) {
      if (controller.signal.aborted || principalIdRef.current !== capturedPrincipal) {
        return;
      }
      const authLossReason = authLossReasonFromError(err);
      if (authLossReason !== null) {
        setRooms([]);
        setActiveRoomId(null);
        setRoomDetailsById({});
        setUnreadByRoomId({});
        setPresenceByRoomId({});
        setInvitationsByRoomId({});
        setError("Authorization required.");
        onAuthorizationLostRef.current?.(authLossReason);
        return;
      }
      setError(err instanceof Error ? err.message : "Failed to load rooms");
    } finally {
      if (!controller.signal.aborted && principalIdRef.current === capturedPrincipal) {
        setLoading(false);
      }
    }
  }, [resolvedClient]);

  useEffect(() => {
    if (!autoLoad || !principalId) return;
    void refreshRooms();
    // Register before re-reading so a creation concurrent with first paint or
    // reconnect cannot fall between the initial list and the first event.
    let subscription: ReturnType<typeof subscribeRoomList> | undefined;
    let retry: number | undefined;
    function connect() {
      subscription = subscribeRoomList(refreshRooms, (error) => {
        if (error instanceof ApiResponseError && [401, 403].includes(error.status)) return;
        retry = window.setTimeout(() => {
          void refreshRooms();
          connect();
        }, 4000);
      }, { baseUrl, fetchImplementation: nativeApi?.request });
    }
    connect();
    return () => {
      pendingRoomList.current?.abort();
      subscription?.close();
      window.clearTimeout(retry);
    };
  }, [autoLoad, principalId, baseUrl, nativeApi, refreshRooms]);

  useEffect(() => {
    if (!autoLoad || !principalId || !isCurrentPrincipal || !scopedActiveRoomId) {
      return;
    }
    const controller = new AbortController();
    void loadRoomResources(scopedActiveRoomId, controller.signal);
    return () => {
      controller.abort();
    };
  }, [autoLoad, isCurrentPrincipal, loadRoomResources, principalId, scopedActiveRoomId]);

  useEffect(() => {
    if (
      !principalId ||
      !isCurrentPrincipal ||
      !scopedActiveRoomId ||
      presencePollIntervalMs === null ||
      !Number.isFinite(presencePollIntervalMs) ||
      presencePollIntervalMs <= 0
    ) {
      return;
    }
    const capturedPrincipal = principalId;
    const capturedRoomId = scopedActiveRoomId;
    let active = true;
    let pollController: AbortController | null = null;

    const timer = setInterval(() => {
      pollController?.abort();
      pollController = new AbortController();
      const signal = pollController.signal;
      void resolvedClient
        .getPresence(capturedRoomId, signal)
        .then((snapshot) => {
          if (
            !active ||
            signal.aborted ||
            principalIdRef.current !== capturedPrincipal
          ) {
            return;
          }
          setPresenceByRoomId((prev) => ({ ...prev, [capturedRoomId]: snapshot }));
        })
        .catch(() => {
          // Presence polling is ephemeral and non-fatal.
        });
    }, presencePollIntervalMs);

    return () => {
      active = false;
      pollController?.abort();
      clearInterval(timer);
    };
  }, [isCurrentPrincipal, presencePollIntervalMs, principalId, resolvedClient, scopedActiveRoomId]);

  const saveReadingPosition = useCallback(
    (
      roomId: Identifier,
      position: { readonly contributionId?: string | null; readonly scrollTop?: number },
    ) => {
      const key = scopeKey(principalIdRef.current, roomId);
      setReadingPositionsByScopeKey((prev) => {
        const current = prev[key] ?? EMPTY_READING_POSITION;
        return {
          ...prev,
          [key]: {
            ...current,
            contributionId:
              position.contributionId !== undefined
                ? position.contributionId
                : current.contributionId,
            scrollTop:
              position.scrollTop !== undefined ? Math.max(0, position.scrollTop) : current.scrollTop,
          },
        };
      });
    },
    [],
  );

  const selectRoom = useCallback(
    (
      nextRoomId: Identifier,
      currentReadingSnapshot?: {
        readonly contributionId?: string | null;
        readonly scrollTop?: number;
      },
    ) => {
      const capturedPrincipal = principalIdRef.current;
      const prevRoomId = activeRoomIdRef.current;
      if (prevRoomId && prevRoomId !== nextRoomId && currentReadingSnapshot) {
        saveReadingPosition(prevRoomId, currentReadingSnapshot);
      }
      if (prevRoomId && prevRoomId !== nextRoomId && capturedPrincipal) {
        const prevKey = scopeKey(capturedPrincipal, prevRoomId);
        const prevDraft = draftsRef.current[prevKey];
        if (prevDraft?.dirty) {
          const capturedVersion = draftEditVersionRef.current[prevKey] ?? 0;
          void resolvedClient
            .upsertDraft(prevRoomId, {
              body: prevDraft.body,
              parent_contribution_id: prevDraft.parent_contribution_id,
              addressing: prevDraft.addressing,
              starter_id: prevDraft.starter_id,
            })
            .then((saved) => {
              if (
                principalIdRef.current !== capturedPrincipal ||
                (draftEditVersionRef.current[prevKey] ?? 0) !== capturedVersion
              ) {
                return;
              }
              setDraftsByScopeKey((prev) => {
                const latest = prev[prevKey];
                if (!latest) {
                  return prev;
                }
                return {
                  ...prev,
                  [prevKey]: {
                    ...latest,
                    updated_at: saved.updated_at,
                    dirty: false,
                  },
                };
              });
            })
            .catch(() => {
              // Keep unsent local draft intact even if background persistence fails.
            });
        }
      }
      setActiveRoomId(nextRoomId);
    },
    [resolvedClient, saveReadingPosition],
  );

  const refreshActiveRoom = useCallback(async (): Promise<void> => {
    const currentRoomId = activeRoomIdRef.current;
    if (!currentRoomId) {
      return;
    }
    await loadRoomResources(currentRoomId);
  }, [loadRoomResources]);

  const updateDraft = useCallback(
    (roomId: Identifier, patch: Partial<RoomDraftUpsertRequest>) => {
      const key = scopeKey(principalIdRef.current, roomId);
      draftEditVersionRef.current[key] = (draftEditVersionRef.current[key] ?? 0) + 1;
      setDraftsByScopeKey((prev) => {
        const current = prev[key] ?? EMPTY_DRAFT;
        return {
          ...prev,
          [key]: {
            body: patch.body !== undefined ? patch.body : current.body,
            parent_contribution_id:
              patch.parent_contribution_id !== undefined
                ? patch.parent_contribution_id
                : current.parent_contribution_id,
            addressing: patch.addressing !== undefined ? patch.addressing : current.addressing,
            starter_id: patch.starter_id !== undefined ? patch.starter_id : current.starter_id,
            updated_at: current.updated_at,
            dirty: true,
          },
        };
      });
    },
    [],
  );

  const saveDraft = useCallback(
    async (roomId: Identifier): Promise<RoomDraft | null> => {
      const capturedPrincipal = principalIdRef.current;
      if (!capturedPrincipal) {
        return null;
      }
      const key = scopeKey(capturedPrincipal, roomId);
      const current = draftsRef.current[key] ?? EMPTY_DRAFT;
      const capturedVersion = draftEditVersionRef.current[key] ?? 0;
      const saved = await resolvedClient.upsertDraft(roomId, {
        body: current.body,
        parent_contribution_id: current.parent_contribution_id,
        addressing: current.addressing,
        starter_id: current.starter_id,
      });
      if (
        principalIdRef.current === capturedPrincipal &&
        (draftEditVersionRef.current[key] ?? 0) === capturedVersion
      ) {
        setDraftsByScopeKey((prev) => ({
          ...prev,
          [key]: {
            body: saved.body,
            parent_contribution_id: saved.parent_contribution_id ?? null,
            addressing: saved.addressing,
            starter_id: saved.starter_id ?? null,
            updated_at: saved.updated_at,
            dirty: false,
          },
        }));
      }
      return saved;
    },
    [resolvedClient],
  );

  const clearDraft = useCallback(
    async (roomId: Identifier): Promise<void> => {
      const capturedPrincipal = principalIdRef.current;
      const key = scopeKey(capturedPrincipal, roomId);
      const capturedVersion = draftEditVersionRef.current[key] ?? 0;
      if (capturedPrincipal) {
        await resolvedClient.deleteDraft(roomId);
      }
      if (
        principalIdRef.current === capturedPrincipal &&
        (draftEditVersionRef.current[key] ?? 0) === capturedVersion
      ) {
        draftEditVersionRef.current[key] = capturedVersion + 1;
        setDraftsByScopeKey((prev) => ({
          ...prev,
          [key]: EMPTY_DRAFT,
        }));
      }
    },
    [resolvedClient],
  );

  const getDraftForRoom = useCallback(
    (roomId: Identifier): RoomDraftState => {
      const key = scopeKey(principalId, roomId);
      return draftsByScopeKey[key] ?? EMPTY_DRAFT;
    },
    [draftsByScopeKey, principalId],
  );

  const getReadingPositionForRoom = useCallback(
    (roomId: Identifier): RoomReadingPosition => {
      const key = scopeKey(principalId, roomId);
      return readingPositionsByScopeKey[key] ?? EMPTY_READING_POSITION;
    },
    [principalId, readingPositionsByScopeKey],
  );

  const advanceReadState = useCallback(
    async (
      roomId: Identifier,
      lastReadSeq: number,
      options?: { readonly contributionId?: string | null; readonly markAllRead?: boolean },
    ): Promise<RoomReadState | null> => {
      if (!Number.isSafeInteger(lastReadSeq) || lastReadSeq < 0) {
        throw new RangeError("lastReadSeq must be a non-negative safe integer");
      }
      const capturedPrincipal = principalIdRef.current;
      if (!capturedPrincipal) {
        return null;
      }
      const key = scopeKey(capturedPrincipal, roomId);
      const existing = readingPositionsRef.current[key] ?? EMPTY_READING_POSITION;
      const isAdvancing = lastReadSeq >= existing.lastReadSeq;
      const monotonicSeq = isAdvancing ? lastReadSeq : existing.lastReadSeq;
      const nextContributionId =
        isAdvancing && options?.contributionId !== undefined
          ? options.contributionId
          : existing.contributionId;

      const updated = await resolvedClient.updateReadState(roomId, {
        last_read_seq: monotonicSeq,
        reading_position_contribution_id: nextContributionId,
        ...(options?.markAllRead !== undefined ? { mark_all_read: options.markAllRead } : {}),
        expected_revision: existing.revision,
      });

      if (principalIdRef.current !== capturedPrincipal) {
        return updated;
      }

      setUnreadByRoomId((prev) => ({ ...prev, [roomId]: updated.unread_counts }));
      setReadingPositionsByScopeKey((prev) => {
        const current = prev[key] ?? EMPTY_READING_POSITION;
        const serverAdvanced = updated.last_read_seq >= current.lastReadSeq;
        return {
          ...prev,
          [key]: {
            ...current,
            lastReadSeq: Math.max(current.lastReadSeq, updated.last_read_seq),
            contributionId:
              serverAdvanced && updated.reading_position_contribution_id !== undefined
                ? (updated.reading_position_contribution_id ?? current.contributionId)
                : current.contributionId,
            revision: Math.max(current.revision, updated.revision),
          },
        };
      });
      return updated;
    },
    [resolvedClient],
  );

  const updateHumanPresence = useCallback(
    async (
      roomId: Identifier,
      request: RoomPresenceUpdateRequest,
    ): Promise<RoomPresenceSnapshot | null> => {
      const capturedPrincipal = principalIdRef.current;
      if (!capturedPrincipal) {
        return null;
      }
      const snapshot = await resolvedClient.updatePresence(roomId, request);
      if (principalIdRef.current === capturedPrincipal) {
        setPresenceByRoomId((prev) => ({ ...prev, [roomId]: snapshot }));
      }
      return snapshot;
    },
    [resolvedClient],
  );

  const refreshPresence = useCallback(
    async (roomId: Identifier): Promise<RoomPresenceSnapshot | null> => {
      const capturedPrincipal = principalIdRef.current;
      if (!capturedPrincipal) {
        return null;
      }
      const snapshot = await resolvedClient.getPresence(roomId);
      if (principalIdRef.current === capturedPrincipal) {
        setPresenceByRoomId((prev) => ({ ...prev, [roomId]: snapshot }));
      }
      return snapshot;
    },
    [resolvedClient],
  );

  const applyBackgroundActivity = useCallback((activity: BackgroundRoomActivity) => {
    // Background activity NEVER switches activeRoomId, steals focus, or resets reading position.
    if (activity.unreadCounts) {
      setUnreadByRoomId((prev) => ({
        ...prev,
        [activity.roomId]: activity.unreadCounts as UnreadCounts,
      }));
    }
    if (activity.presence) {
      setPresenceByRoomId((prev) => ({
        ...prev,
        [activity.roomId]: activity.presence as RoomPresenceSnapshot,
      }));
    }
    if (activity.summaryPatch || activity.unreadCounts) {
      setRooms((prev) =>
        prev.map((room) =>
          room.room_id === activity.roomId
            ? {
                ...room,
                ...(activity.summaryPatch ?? {}),
                ...(activity.unreadCounts ? { unread_counts: activity.unreadCounts } : {}),
              }
            : room,
        ),
      );
    }
    if (activity.announcement) {
      setAnnouncement(activity.announcement);
    }
  }, []);

  const createRoom = useCallback(
    async (request: RoomCreateRequest): Promise<RoomDetail> => {
      const capturedPrincipal = principalIdRef.current;
      const created = await resolvedClient.createRoom(request);
      if (principalIdRef.current !== capturedPrincipal) {
        return created;
      }
      setRoomDetailsById((prev) => ({ ...prev, [created.room.room_id]: created }));
      setUnreadByRoomId((prev) => ({
        ...prev,
        [created.room.room_id]: created.unread.unread_counts,
      }));
      setRooms((prev) => {
        const filtered = prev.filter((r) => r.room_id !== created.room.room_id);
        return [summaryFromDetail(created, false), ...filtered];
      });
      return created;
    },
    [resolvedClient],
  );

  const updateRoomReplyPolicy = useCallback(
    async (
      roomId: string,
      replyPolicy: {
        readonly mode: "explicit_only" | "coordinator_opt_in";
        readonly coordinator_principal_id: string | null;
        readonly allow_broadcast: boolean;
        readonly allow_handoffs: boolean;
      },
      expectedRevision: number,
      expectedPolicyRevision?: number,
    ): Promise<RoomDetail> => {
      const capturedPrincipal = principalIdRef.current;
      const updated = await resolvedClient.updateRoom(roomId, {
        reply_policy: replyPolicy,
        expected_revision: expectedRevision,
        ...(expectedPolicyRevision !== undefined
          ? { expected_policy_revision: expectedPolicyRevision }
          : {}),
      });
      if (principalIdRef.current !== capturedPrincipal) {
        return updated;
      }
      setRoomDetailsById((prev) => ({ ...prev, [updated.room.room_id]: updated }));
      setRooms((prev) =>
        prev.map((room) =>
          room.room_id === updated.room.room_id
            ? {
                ...room,
                revision: updated.room.revision,
                reply_policy: updated.policy.reply_policy,
                updated_at: updated.updated_at,
              }
            : room,
        ),
      );
      return updated;
    },
    [resolvedClient],
  );

  const applyLifecycleUpdate = useCallback((result: RoomLifecycleResult) => {
    setRoomDetailsById((prev) => {
      const existing = prev[result.room.room_id];
      if (!existing) {
        return prev;
      }
      return {
        ...prev,
        [result.room.room_id]: {
          ...existing,
          room: result.room,
          policy: result.policy,
          updated_at: result.occurred_at,
        },
      };
    });
    setRooms((prev) =>
      prev.map((room) =>
        room.room_id === result.room.room_id
          ? {
              ...room,
              title: result.room.title,
              revision: result.room.revision,
              room_kind: result.policy.room_kind,
              room_status: result.policy.room_status,
              expires_at: result.policy.expires_at ?? null,
              archived_at: result.policy.archived_at ?? null,
              updated_at: result.occurred_at,
            }
          : room,
      ),
    );
  }, []);

  const applyRoomDetailUpdate = useCallback((detail: RoomDetail) => {
    setRoomDetailsById((prev) => ({
      ...prev,
      [detail.room.room_id]: detail,
    }));
    setUnreadByRoomId((prev) => ({
      ...prev,
      [detail.room.room_id]: detail.unread.unread_counts,
    }));
    setRooms((prev) =>
      prev.map((room) =>
        room.room_id === detail.room.room_id
          ? {
              ...room,
              title: detail.room.title,
              revision: detail.room.revision,
              room_kind: detail.policy.room_kind,
              room_status: detail.policy.room_status,
              expires_at: detail.policy.expires_at ?? null,
              archived_at: detail.policy.archived_at ?? null,
              unread_counts: detail.unread.unread_counts,
              updated_at: detail.updated_at,
            }
          : room,
      ),
    );
  }, []);

  const promoteRoom = useCallback(
    async (roomId: Identifier, request: RoomPromoteRequest): Promise<RoomDetail> => {
      const capturedPrincipal = principalIdRef.current;
      const detail = await resolvedClient.promoteRoom(roomId, request);
      if (principalIdRef.current === capturedPrincipal) {
        applyRoomDetailUpdate(detail);
      }
      return detail;
    },
    [applyRoomDetailUpdate, resolvedClient],
  );

  const renewRoom = useCallback(
    async (roomId: Identifier, request: RoomRenewRequest): Promise<RoomDetail> => {
      const capturedPrincipal = principalIdRef.current;
      const detail = await resolvedClient.renewRoom(roomId, request);
      if (principalIdRef.current === capturedPrincipal) {
        applyRoomDetailUpdate(detail);
      }
      return detail;
    },
    [applyRoomDetailUpdate, resolvedClient],
  );

  const archiveRoom = useCallback(
    async (roomId: Identifier, request: RoomArchiveRequest): Promise<RoomLifecycleResult> => {
      const capturedPrincipal = principalIdRef.current;
      const result = await resolvedClient.archiveRoom(roomId, request);
      if (principalIdRef.current === capturedPrincipal) {
        applyLifecycleUpdate(result);
      }
      return result;
    },
    [applyLifecycleUpdate, resolvedClient],
  );

  const createInvitation = useCallback(
    async (
      roomId: Identifier,
      request: RoomInvitationCreateRequest,
    ): Promise<RoomInvitation> => {
      const capturedPrincipal = principalIdRef.current;
      const invitation = await inviteWithCurrentRoster(resolvedClient, roomId, request);
      if (principalIdRef.current === capturedPrincipal) {
        setInvitationsByRoomId((prev) => ({
          ...prev,
          [roomId]: [
            invitation,
            ...(prev[roomId] ?? []).filter(
              (existing) => existing.invitation_id !== invitation.invitation_id,
            ),
          ],
        }));
      }
      return invitation;
    },
    [resolvedClient],
  );

  const revokeInvitation = useCallback(
    async (
      roomId: Identifier,
      invitationId: Identifier,
      request: RoomInvitationRevokeRequest,
    ): Promise<RoomInvitation> => {
      const capturedPrincipal = principalIdRef.current;
      const updated = await resolvedClient.revokeInvitation(roomId, invitationId, request);
      if (principalIdRef.current === capturedPrincipal) {
        setInvitationsByRoomId((prev) => ({
          ...prev,
          [roomId]: (prev[roomId] ?? []).map((inv) =>
            inv.invitation_id === invitationId ? updated : inv,
          ),
        }));
      }
      return updated;
    },
    [resolvedClient],
  );

  const loadInvitationPreview = useCallback(
    async (invitationId: Identifier): Promise<RoomInvitationPreview> => {
      return resolvedClient.getInvitationPreview(invitationId);
    },
    [resolvedClient],
  );

  const acceptInvitation = useCallback(
    async (
      invitationId: Identifier,
      request: RoomInvitationAcceptRequest,
    ): Promise<RoomInvitationAcceptResult> => {
      const capturedPrincipal = principalIdRef.current;
      const accepted = await resolvedClient.acceptInvitation(invitationId, request);
      if (principalIdRef.current !== capturedPrincipal) {
        return accepted;
      }
      setRoomDetailsById((prev) => {
        const existing = prev[accepted.room_id];
        if (!existing) {
          return prev;
        }
        const filtered = existing.members.filter(
          (m) => m.principal_id !== accepted.member.principal_id,
        );
        return {
          ...prev,
          [accepted.room_id]: {
            ...existing,
            room: {
              ...existing.room,
              revision: accepted.room_revision,
            },
            policy: {
              ...existing.policy,
              roster_revision: accepted.roster_revision,
            },
            members: [...filtered, accepted.member],
          },
        };
      });
      setRooms((prev) =>
        prev.map((room) =>
          room.room_id === accepted.room_id
            ? { ...room, revision: accepted.room_revision }
            : room,
        ),
      );
      setInvitationsByRoomId((prev) => {
        const list = prev[accepted.room_id];
        if (!list) {
          return prev;
        }
        return {
          ...prev,
          [accepted.room_id]: list.map((inv) =>
            inv.invitation_id === accepted.invitation.invitation_id ? accepted.invitation : inv,
          ),
        };
      });
      return accepted;
    },
    [resolvedClient],
  );

  const scopedRoomDetailsById = isCurrentPrincipal ? roomDetailsById : {};
  const scopedPresenceByRoomId = isCurrentPrincipal ? presenceByRoomId : {};
  const scopedInvitationsByRoomId = isCurrentPrincipal ? invitationsByRoomId : {};
  const scopedError = isCurrentPrincipal ? error : null;
  const scopedAnnouncement = isCurrentPrincipal ? announcement : null;
  const scopedLoading = isCurrentPrincipal ? loading : Boolean(principalId) && autoLoad;

  const activeRoomDetail = scopedActiveRoomId
    ? (scopedRoomDetailsById[scopedActiveRoomId] ?? null)
    : null;
  // Human members may accept an invitation while the owner is composing.
  // Refresh the roster without replacing the local draft or reading position.
  const rosterRevision = activeRoomDetail?.policy.roster_revision;
  const profile = activeRoomDetail?.room.profile;
  useEffect(() => {
    if (!nativeApi || !scopedActiveRoomId || profile !== "general") return;
    const controller = new AbortController();
    const { signal } = controller;
    const interval = window.setInterval(async () => {
      try {
        const detail = await resolvedClient.getRoom(scopedActiveRoomId, signal);
        if (!signal.aborted && detail.room.room_id === scopedActiveRoomId &&
            detail.policy.roster_revision > (rosterRevision ?? 0)) applyRoomDetailUpdate(detail);
      } catch {
        // A later refresh retries. Writes always require the current roster revision.
      }
    }, 2500);
    return () => { controller.abort(); window.clearInterval(interval); };
  }, [nativeApi, scopedActiveRoomId, profile, rosterRevision, resolvedClient, applyRoomDetailUpdate]);

  const activeMembers = activeRoomDetail?.members ?? [];
  const activeDraft = scopedActiveRoomId
    ? (draftsByScopeKey[scopeKey(principalId, scopedActiveRoomId)] ?? EMPTY_DRAFT)
    : EMPTY_DRAFT;
  const activeReadingPosition = scopedActiveRoomId
    ? (readingPositionsByScopeKey[scopeKey(principalId, scopedActiveRoomId)] ??
      EMPTY_READING_POSITION)
    : EMPTY_READING_POSITION;
  const activePresence = scopedActiveRoomId
    ? (scopedPresenceByRoomId[scopedActiveRoomId] ?? null)
    : null;

  const hasUnsentDraftByRoomId = useMemo(() => {
    const map: Record<string, boolean> = {};
    for (const room of scopedRooms) {
      const draft = draftsByScopeKey[scopeKey(principalId, room.room_id)];
      map[room.room_id] = Boolean(draft && draft.body.trim().length > 0);
    }
    return map;
  }, [draftsByScopeKey, principalId, scopedRooms]);

  const normalizedUnreadByRoomId = useMemo(() => {
    const map: Record<string, UnreadCounts> = {};
    for (const room of scopedRooms) {
      map[room.room_id] = room.unread_counts ?? ZERO_UNREAD;
    }
    if (isCurrentPrincipal) {
      for (const [roomId, counts] of Object.entries(unreadByRoomId)) {
        map[roomId] = counts;
      }
    }
    return map;
  }, [isCurrentPrincipal, scopedRooms, unreadByRoomId]);

  const setBotPaused = useCallback<RoomsWorkspaceState["setBotPaused"]>(async (roomId, principalId, paused, revision) => {
    try {
      const member = await resolvedClient.updateMember(roomId, principalId, {
        bot_paused: paused,
        expected_roster_revision: revision,
        idempotency_key: crypto.randomUUID(),
      });
      if (member.availability_status !== (paused ? "paused" : "available")) {
        throw new Error("Unexpected bot availability.");
      }
    } finally {
      if (activeRoomIdRef.current === roomId) await refreshActiveRoom();
    }
  }, [refreshActiveRoom, resolvedClient]);

  const attachBotToRoom = useCallback(
    async (
      roomId: Identifier,
      botPrincipalId: Identifier,
      expectedRosterRevision?: number,
    ): Promise<void> => {
      const nonce = `${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
      const invitation = await createInvitation(roomId, {
        invitee_principal_id: botPrincipalId,
        invitee_kind: "bot",
        room_role: "member",
        history_mode: "future_only",
        confirm_bot_disclosure: true,
        expected_roster_revision: expectedRosterRevision,
        idempotency_key: `add_bot_inv_${nonce}`,
      });
      await acceptInvitation(invitation.invitation_id, {
        confirm_role_and_boundary: true,
        invitation_code: invitation.invitation_code,
        idempotency_key: `add_bot_acc_${nonce}`,
      });
      await refreshActiveRoom();
    },
    [createInvitation, acceptInvitation, refreshActiveRoom],
  );

  return {
    rooms: scopedRooms,
    activeRoomId: scopedActiveRoomId,
    activeRoomDetail,
    activeMembers,
    activeDraft,
    activeReadingPosition,
    activePresence,
    roomDetailsById: scopedRoomDetailsById,
    unreadByRoomId: normalizedUnreadByRoomId,
    presenceByRoomId: scopedPresenceByRoomId,
    invitationsByRoomId: scopedInvitationsByRoomId,
    hasUnsentDraftByRoomId,
    loading: scopedLoading,
    error: scopedError,
    announcement: scopedAnnouncement,
    selectRoom,
    refreshRooms,
    refreshActiveRoom,
    updateDraft,
    saveDraft,
    clearDraft,
    getDraftForRoom,
    getReadingPositionForRoom,
    saveReadingPosition,
    advanceReadState,
    updateHumanPresence,
    refreshPresence,
    applyBackgroundActivity,
    createRoom,
    updateRoomReplyPolicy,
    promoteRoom,
    renewRoom,
    archiveRoom,
    createInvitation,
    revokeInvitation,
    loadInvitationPreview,
    acceptInvitation,
    setBotPaused,
    attachBotToRoom,
  };
}
