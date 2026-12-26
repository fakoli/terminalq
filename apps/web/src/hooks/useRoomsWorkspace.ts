import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  createRoomsApiClient,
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

export interface UseRoomsWorkspaceOptions {
  readonly principalId: Identifier | null;
  readonly initialRooms?: readonly RoomSummary[];
  readonly initialActiveRoomId?: Identifier | null;
  readonly roomsClient?: RoomsApiClient;
  readonly autoLoad?: boolean;
  readonly presencePollIntervalMs?: number | null;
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
  readonly promoteRoom: (
    roomId: Identifier,
    request: RoomPromoteRequest,
  ) => Promise<RoomLifecycleResult>;
  readonly renewRoom: (
    roomId: Identifier,
    request: RoomRenewRequest,
  ) => Promise<RoomLifecycleResult>;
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

function initialUnreadMap(rooms: readonly RoomSummary[]): Record<string, UnreadCounts> {
  const map: Record<string, UnreadCounts> = {};
  for (const room of rooms) {
    if (room.unread_counts) {
      map[room.room_id] = room.unread_counts;
    }
  }
  return map;
}

function pickInitialRoomId(
  rooms: readonly RoomSummary[],
  explicitId: Identifier | null | undefined,
): Identifier | null {
  if (explicitId !== undefined) {
    return explicitId;
  }
  const lastSelected = rooms.find((room) => room.last_selected);
  return lastSelected?.room_id ?? rooms[0]?.room_id ?? null;
}

function summaryFromDetail(detail: RoomDetail, lastSelected: boolean): RoomSummary {
  const role: RoomSummary["role"] =
    detail.room.room_role === "owner" ? "owner" : "member";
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

export function useRoomsWorkspace({
  principalId,
  initialRooms = [],
  initialActiveRoomId,
  roomsClient,
  autoLoad = true,
  presencePollIntervalMs = null,
}: UseRoomsWorkspaceOptions): RoomsWorkspaceState {
  const defaultClientRef = useRef<RoomsApiClient | null>(null);
  const resolvedClient = roomsClient ?? (defaultClientRef.current ??= createRoomsApiClient());

  const [rooms, setRooms] = useState<readonly RoomSummary[]>(initialRooms);
  const [activeRoomId, setActiveRoomId] = useState<Identifier | null>(() =>
    pickInitialRoomId(initialRooms, initialActiveRoomId),
  );
  const [roomDetailsById, setRoomDetailsById] = useState<Readonly<Record<string, RoomDetail>>>({});
  const [unreadByRoomId, setUnreadByRoomId] = useState<Readonly<Record<string, UnreadCounts>>>(() =>
    initialUnreadMap(initialRooms),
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
  const [loading, setLoading] = useState<boolean>(autoLoad && initialRooms.length === 0);
  const [error, setError] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<string | null>(null);

  const draftsRef = useRef(draftsByScopeKey);
  draftsRef.current = draftsByScopeKey;
  const readingPositionsRef = useRef(readingPositionsByScopeKey);
  readingPositionsRef.current = readingPositionsByScopeKey;
  const activeRoomIdRef = useRef(activeRoomId);
  activeRoomIdRef.current = activeRoomId;
  const principalIdRef = useRef(principalId);
  principalIdRef.current = principalId;

  const loadRoomResources = useCallback(
    async (roomId: Identifier, signal?: AbortSignal): Promise<void> => {
      const currentPrincipal = principalIdRef.current;
      if (!currentPrincipal) {
        return;
      }

      const [detailResult, draftResult, presenceResult] = await Promise.allSettled([
        resolvedClient.getRoom(roomId, signal),
        resolvedClient.getDraft(roomId, signal),
        resolvedClient.getPresence(roomId, signal),
      ]);

      if (signal?.aborted || principalIdRef.current !== currentPrincipal) {
        return;
      }

      if (detailResult.status === "fulfilled") {
        const detail = detailResult.value;
        setRoomDetailsById((prev) => ({ ...prev, [roomId]: detail }));
        setUnreadByRoomId((prev) => ({ ...prev, [roomId]: detail.unread.unread_counts }));
        const key = scopeKey(currentPrincipal, roomId);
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

      if (draftResult.status === "fulfilled" && draftResult.value.draft) {
        const serverDraft = draftResult.value.draft;
        const key = scopeKey(currentPrincipal, roomId);
        setDraftsByScopeKey((prev) => {
          // Never overwrite unsent local edits for this user and room.
          if (prev[key]?.dirty) {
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

  const refreshRooms = useCallback(async (): Promise<void> => {
    if (!principalIdRef.current) {
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const list = await resolvedClient.listRooms();
      setRooms(list.rooms);
      setUnreadByRoomId((prev) => {
        const next: Record<string, UnreadCounts> = { ...prev };
        for (const room of list.rooms) {
          if (room.unread_counts) {
            next[room.room_id] = room.unread_counts;
          }
        }
        return next;
      });
      setActiveRoomId((current) => {
        if (current && list.rooms.some((r) => r.room_id === current)) {
          return current;
        }
        return pickInitialRoomId(list.rooms, undefined);
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load rooms");
    } finally {
      setLoading(false);
    }
  }, [resolvedClient]);

  useEffect(() => {
    if (!autoLoad || !principalId) {
      return;
    }
    const controller = new AbortController();
    let active = true;
    setLoading(true);
    setError(null);

    void resolvedClient
      .listRooms(controller.signal)
      .then((list) => {
        if (!active) {
          return;
        }
        setRooms(list.rooms);
        setUnreadByRoomId((prev) => {
          const next: Record<string, UnreadCounts> = { ...prev };
          for (const room of list.rooms) {
            if (room.unread_counts) {
              next[room.room_id] = room.unread_counts;
            }
          }
          return next;
        });
        setActiveRoomId((current) => {
          if (current && list.rooms.some((r) => r.room_id === current)) {
            return current;
          }
          return pickInitialRoomId(list.rooms, undefined);
        });
      })
      .catch((err) => {
        if (!active || controller.signal.aborted) {
          return;
        }
        setError(err instanceof Error ? err.message : "Failed to load rooms");
      })
      .finally(() => {
        if (active) {
          setLoading(false);
        }
      });

    return () => {
      active = false;
      controller.abort();
    };
  }, [autoLoad, principalId, resolvedClient]);

  useEffect(() => {
    if (!autoLoad || !principalId || !activeRoomId) {
      return;
    }
    const controller = new AbortController();
    void loadRoomResources(activeRoomId, controller.signal);
    return () => {
      controller.abort();
    };
  }, [activeRoomId, autoLoad, loadRoomResources, principalId]);

  useEffect(() => {
    if (
      !principalId ||
      !activeRoomId ||
      presencePollIntervalMs === null ||
      !Number.isFinite(presencePollIntervalMs) ||
      presencePollIntervalMs <= 0
    ) {
      return;
    }
    const timer = setInterval(() => {
      void resolvedClient
        .getPresence(activeRoomId)
        .then((snapshot) => {
          setPresenceByRoomId((prev) => ({ ...prev, [activeRoomId]: snapshot }));
        })
        .catch(() => {
          // Presence polling is ephemeral and non-fatal.
        });
    }, presencePollIntervalMs);
    return () => {
      clearInterval(timer);
    };
  }, [activeRoomId, presencePollIntervalMs, principalId, resolvedClient]);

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
      const prevRoomId = activeRoomIdRef.current;
      if (prevRoomId && prevRoomId !== nextRoomId && currentReadingSnapshot) {
        saveReadingPosition(prevRoomId, currentReadingSnapshot);
      }
      if (prevRoomId && prevRoomId !== nextRoomId && principalIdRef.current) {
        const prevKey = scopeKey(principalIdRef.current, prevRoomId);
        const prevDraft = draftsRef.current[prevKey];
        if (prevDraft?.dirty) {
          void resolvedClient
            .upsertDraft(prevRoomId, {
              body: prevDraft.body,
              parent_contribution_id: prevDraft.parent_contribution_id,
              addressing: prevDraft.addressing,
              starter_id: prevDraft.starter_id,
            })
            .then((saved) => {
              setDraftsByScopeKey((prev) => {
                const latest = prev[prevKey];
                if (!latest || latest.body !== prevDraft.body) {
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
      if (!principalIdRef.current) {
        return null;
      }
      const key = scopeKey(principalIdRef.current, roomId);
      const current = draftsRef.current[key] ?? EMPTY_DRAFT;
      const saved = await resolvedClient.upsertDraft(roomId, {
        body: current.body,
        parent_contribution_id: current.parent_contribution_id,
        addressing: current.addressing,
        starter_id: current.starter_id,
      });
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
      return saved;
    },
    [resolvedClient],
  );

  const clearDraft = useCallback(
    async (roomId: Identifier): Promise<void> => {
      const key = scopeKey(principalIdRef.current, roomId);
      setDraftsByScopeKey((prev) => ({
        ...prev,
        [key]: EMPTY_DRAFT,
      }));
      if (principalIdRef.current) {
        await resolvedClient.deleteDraft(roomId);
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
      if (!principalIdRef.current) {
        return null;
      }
      const key = scopeKey(principalIdRef.current, roomId);
      const existing = readingPositionsRef.current[key] ?? EMPTY_READING_POSITION;
      const monotonicSeq = Math.max(existing.lastReadSeq, lastReadSeq);
      const updated = await resolvedClient.updateReadState(roomId, {
        last_read_seq: monotonicSeq,
        reading_position_contribution_id:
          options?.contributionId !== undefined
            ? options.contributionId
            : existing.contributionId,
        ...(options?.markAllRead !== undefined ? { mark_all_read: options.markAllRead } : {}),
        expected_revision: existing.revision,
      });

      setUnreadByRoomId((prev) => ({ ...prev, [roomId]: updated.unread_counts }));
      setReadingPositionsByScopeKey((prev) => {
        const current = prev[key] ?? EMPTY_READING_POSITION;
        return {
          ...prev,
          [key]: {
            ...current,
            lastReadSeq: Math.max(current.lastReadSeq, updated.last_read_seq),
            contributionId:
              updated.reading_position_contribution_id ?? current.contributionId,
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
      if (!principalIdRef.current) {
        return null;
      }
      const snapshot = await resolvedClient.updatePresence(roomId, request);
      setPresenceByRoomId((prev) => ({ ...prev, [roomId]: snapshot }));
      return snapshot;
    },
    [resolvedClient],
  );

  const refreshPresence = useCallback(
    async (roomId: Identifier): Promise<RoomPresenceSnapshot | null> => {
      if (!principalIdRef.current) {
        return null;
      }
      const snapshot = await resolvedClient.getPresence(roomId);
      setPresenceByRoomId((prev) => ({ ...prev, [roomId]: snapshot }));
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
    if (activity.summaryPatch) {
      setRooms((prev) =>
        prev.map((room) =>
          room.room_id === activity.roomId
            ? {
                ...room,
                ...activity.summaryPatch,
                ...(activity.unreadCounts ? { unread_counts: activity.unreadCounts } : {}),
              }
            : room,
        ),
      );
    } else if (activity.unreadCounts) {
      setRooms((prev) =>
        prev.map((room) =>
          room.room_id === activity.roomId
            ? { ...room, unread_counts: activity.unreadCounts }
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
      const created = await resolvedClient.createRoom(request);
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

  const promoteRoom = useCallback(
    async (roomId: Identifier, request: RoomPromoteRequest): Promise<RoomLifecycleResult> => {
      const result = await resolvedClient.promoteRoom(roomId, request);
      applyLifecycleUpdate(result);
      return result;
    },
    [applyLifecycleUpdate, resolvedClient],
  );

  const renewRoom = useCallback(
    async (roomId: Identifier, request: RoomRenewRequest): Promise<RoomLifecycleResult> => {
      const result = await resolvedClient.renewRoom(roomId, request);
      applyLifecycleUpdate(result);
      return result;
    },
    [applyLifecycleUpdate, resolvedClient],
  );

  const archiveRoom = useCallback(
    async (roomId: Identifier, request: RoomArchiveRequest): Promise<RoomLifecycleResult> => {
      const result = await resolvedClient.archiveRoom(roomId, request);
      applyLifecycleUpdate(result);
      return result;
    },
    [applyLifecycleUpdate, resolvedClient],
  );

  const createInvitation = useCallback(
    async (
      roomId: Identifier,
      request: RoomInvitationCreateRequest,
    ): Promise<RoomInvitation> => {
      const invitation = await resolvedClient.createInvitation(roomId, request);
      setInvitationsByRoomId((prev) => ({
        ...prev,
        [roomId]: [invitation, ...(prev[roomId] ?? [])],
      }));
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
      const updated = await resolvedClient.revokeInvitation(roomId, invitationId, request);
      setInvitationsByRoomId((prev) => ({
        ...prev,
        [roomId]: (prev[roomId] ?? []).map((inv) =>
          inv.invitation_id === invitationId ? updated : inv,
        ),
      }));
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
      const accepted = await resolvedClient.acceptInvitation(invitationId, request);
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
            members: [...filtered, accepted.member],
          },
        };
      });
      return accepted;
    },
    [resolvedClient],
  );

  const activeRoomDetail = activeRoomId ? (roomDetailsById[activeRoomId] ?? null) : null;
  const activeMembers = activeRoomDetail?.members ?? [];
  const activeDraft = activeRoomId
    ? (draftsByScopeKey[scopeKey(principalId, activeRoomId)] ?? EMPTY_DRAFT)
    : EMPTY_DRAFT;
  const activeReadingPosition = activeRoomId
    ? (readingPositionsByScopeKey[scopeKey(principalId, activeRoomId)] ?? EMPTY_READING_POSITION)
    : EMPTY_READING_POSITION;
  const activePresence = activeRoomId ? (presenceByRoomId[activeRoomId] ?? null) : null;

  const hasUnsentDraftByRoomId = useMemo(() => {
    const map: Record<string, boolean> = {};
    for (const room of rooms) {
      const draft = draftsByScopeKey[scopeKey(principalId, room.room_id)];
      map[room.room_id] = Boolean(draft && draft.body.trim().length > 0);
    }
    return map;
  }, [draftsByScopeKey, principalId, rooms]);

  const normalizedUnreadByRoomId = useMemo(() => {
    const map: Record<string, UnreadCounts> = {};
    for (const room of rooms) {
      map[room.room_id] = unreadByRoomId[room.room_id] ?? room.unread_counts ?? ZERO_UNREAD;
    }
    for (const [roomId, counts] of Object.entries(unreadByRoomId)) {
      map[roomId] = counts;
    }
    return map;
  }, [rooms, unreadByRoomId]);

  return {
    rooms,
    activeRoomId,
    activeRoomDetail,
    activeMembers,
    activeDraft,
    activeReadingPosition,
    activePresence,
    roomDetailsById,
    unreadByRoomId: normalizedUnreadByRoomId,
    presenceByRoomId,
    invitationsByRoomId,
    hasUnsentDraftByRoomId,
    loading,
    error,
    announcement,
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
    promoteRoom,
    renewRoom,
    archiveRoom,
    createInvitation,
    revokeInvitation,
    loadInvitationPreview,
    acceptInvitation,
  };
}
