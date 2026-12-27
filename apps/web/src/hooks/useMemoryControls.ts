import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { ApiPayloadError, ApiProblemError, ApiResponseError } from "../api/client";
import {
  createMemoryPrivacyClient,
  isPrivacyConflictProblemError,
  isRoomConflictProblemError,
  type DeletionStatusRecord,
  type FetchImplementation,
  type Identifier,
  type MemoryConfirmationStatus,
  type MemoryCorrectRequest,
  type MemoryCorrectionResult,
  type MemoryCreateRequest,
  type MemoryForgetOptions,
  type MemoryForgetResult,
  type MemoryItem,
  type MemoryPrivacyApiClient,
  type MemoryScope,
  type MemorySuggestion,
  type MemorySuggestionDecisionRequest,
  type MemorySuggestionDecisionResult,
  type MemoryUpdateRequest,
  type PrivacyConflictCode,
  type PrivacyExport,
  type PrivacyExportRequest,
  type RoomConflictCode,
  type RoomDetail,
  type RoomPrivacyPolicy,
  type RoomPrivacyPolicyUpdateRequest,
  type RoomPromoteRequest,
  type RoomRenewRequest,
} from "../api/memoryPrivacy";

export interface MemorySurfaceError {
  readonly status: number | null;
  readonly code: string;
  readonly detail: string;
}

export interface MemoryConflictNotice {
  readonly code: PrivacyConflictCode | RoomConflictCode;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export type MemoryAuthorizationLossReason = "unauthorized" | "forbidden";

export interface UseMemoryControlsOptions {
  readonly client?: MemoryPrivacyApiClient;
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly roomId?: Identifier | null;
  readonly autoLoad?: boolean;
  readonly initialIncludeSuperseded?: boolean;
  readonly initialIncludeExcluded?: boolean;
  readonly onAuthorizationLost?: (reason: MemoryAuthorizationLossReason) => void;
}

export interface UseMemoryControlsResult {
  readonly memories: readonly MemoryItem[];
  readonly selectedMemoryId: Identifier | null;
  readonly selectedMemory: MemoryItem | null;
  readonly suggestions: readonly MemorySuggestion[];
  readonly pendingSuggestionCount: number;
  readonly deletions: readonly DeletionStatusRecord[];
  readonly outstandingDeletionCount: number;
  readonly completedDeletionCount: number;
  readonly backupRetentionDays: number;
  readonly backupRetentionNotice: string;
  readonly roomPrivacyPolicy: RoomPrivacyPolicy | null;
  readonly promotedRoomDetail: RoomDetail | null;
  readonly lastForgetResult: MemoryForgetResult | null;
  readonly lastExport: PrivacyExport | null;
  readonly scopeFilter: MemoryScope | "all";
  readonly confirmationFilter: MemoryConfirmationStatus | "all";
  readonly includeSuperseded: boolean;
  readonly includeExcluded: boolean;
  readonly searchQuery: string;
  readonly loading: boolean;
  readonly refreshing: boolean;
  readonly creating: boolean;
  readonly exporting: boolean;
  readonly updatingPolicy: boolean;
  readonly promotingRoom: boolean;
  readonly renewingRoom: boolean;
  readonly busyMemoryIds: ReadonlySet<string>;
  readonly busySuggestionIds: ReadonlySet<string>;
  readonly error: MemorySurfaceError | null;
  readonly conflictByMemoryId: Readonly<Record<string, MemoryConflictNotice>>;
  readonly conflictBySuggestionId: Readonly<Record<string, MemoryConflictNotice>>;
  readonly policyConflict: MemoryConflictNotice | null;
  readonly roomLifecycleConflict: MemoryConflictNotice | null;
  readonly announcement: string | null;
  readonly selectMemory: (memoryId: Identifier | null) => void;
  readonly setScopeFilter: (scope: MemoryScope | "all") => void;
  readonly setConfirmationFilter: (status: MemoryConfirmationStatus | "all") => void;
  readonly setIncludeSuperseded: (value: boolean) => void;
  readonly setIncludeExcluded: (value: boolean) => void;
  readonly setSearchQuery: (query: string) => void;
  readonly refresh: () => Promise<void>;
  readonly inspectMemory: (memoryId: Identifier) => Promise<MemoryItem | null>;
  readonly saveMemory: (request: MemoryCreateRequest) => Promise<MemoryItem | null>;
  readonly updateMemory: (
    memoryId: Identifier,
    request: MemoryUpdateRequest,
  ) => Promise<MemoryItem | null>;
  readonly correctMemory: (
    memoryId: Identifier,
    request: MemoryCorrectRequest,
  ) => Promise<MemoryCorrectionResult | null>;
  readonly forgetMemory: (
    memoryId: Identifier,
    options?: MemoryForgetOptions,
  ) => Promise<MemoryForgetResult | null>;
  readonly decideSuggestion: (
    suggestionId: Identifier,
    request: MemorySuggestionDecisionRequest,
  ) => Promise<MemorySuggestionDecisionResult | null>;
  readonly exportMemories: (request: PrivacyExportRequest) => Promise<PrivacyExport | null>;
  readonly updateRoomPrivacyPolicy: (
    request: RoomPrivacyPolicyUpdateRequest,
  ) => Promise<RoomPrivacyPolicy | null>;
  readonly promoteTemporaryRoom: (request: RoomPromoteRequest) => Promise<RoomDetail | null>;
  readonly renewTemporaryRoom: (request: RoomRenewRequest) => Promise<RoomDetail | null>;
  readonly refreshMemory: (memoryId: Identifier) => Promise<void>;
  readonly refreshSuggestion: (suggestionId: Identifier) => Promise<void>;
  readonly refreshPolicy: () => Promise<void>;
  readonly refreshDeletions: () => Promise<void>;
  readonly clearError: () => void;
  readonly clearExport: () => void;
}

const DEFAULT_BACKUP_RETENTION_DAYS = 14;
const DEFAULT_BACKUP_RETENTION_NOTICE =
  "Encrypted local backups follow a 14-day rolling retention window and reconcile the content-free deletion journal before restore.";

function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === "AbortError";
}

function authLossReasonFromError(error: unknown): MemoryAuthorizationLossReason | null {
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

function toSurfaceError(error: unknown): MemorySurfaceError {
  if (isPrivacyConflictProblemError(error) || isRoomConflictProblemError(error)) {
    return {
      status: error.status,
      code: error.code,
      detail: error.detail,
    };
  }
  if (error instanceof ApiProblemError) {
    return {
      status: error.status,
      code: error.code,
      detail: error.detail,
    };
  }
  if (error instanceof ApiPayloadError) {
    return {
      status: null,
      code: "invalid_payload",
      detail: error.message,
    };
  }
  if (error instanceof ApiResponseError) {
    return {
      status: error.status,
      code: `http_${error.status}`,
      detail: error.message,
    };
  }
  return {
    status: null,
    code: "request_failed",
    detail: "Unable to complete the memory privacy request.",
  };
}

function describeMemoryConflict(code: PrivacyConflictCode): string {
  switch (code) {
    case "policy_changed":
      return "Room or workspace privacy policy changed concurrently. Refresh memory state before retrying.";
    case "conflicting_idempotency_key":
      return "This request key was already recorded with different values. Refresh memory state to inspect the latest item.";
    case "approval_invalidated":
      return "This pending memory action expired or was invalidated. Refresh memory state before deciding.";
    case "stale_revision":
    default:
      return "Memory state changed elsewhere. Refresh state without overwriting newer edits.";
  }
}

function describeSuggestionConflict(code: PrivacyConflictCode): string {
  switch (code) {
    case "approval_invalidated":
      return "This bot suggestion expired or was already resolved. Refresh suggestions before deciding.";
    case "policy_changed":
      return "Room capture policy changed while this suggestion was open. Refresh state before deciding.";
    case "conflicting_idempotency_key":
      return "A different decision was already recorded for this request key. Refresh suggestions to inspect the outcome.";
    case "stale_revision":
    default:
      return "This memory suggestion is stale or already decided elsewhere. Refresh suggestions before deciding.";
  }
}

function describePolicyConflict(code: PrivacyConflictCode): string {
  switch (code) {
    case "conflicting_idempotency_key":
      return "A different policy update already used this request key. Refresh room privacy policy.";
    case "stale_revision":
    case "policy_changed":
    case "approval_invalidated":
    default:
      return "Room privacy policy changed concurrently. Refresh room privacy policy before saving changes.";
  }
}

function describeRoomLifecycleConflict(code: PrivacyConflictCode | RoomConflictCode): string {
  switch (code) {
    case "room_expired":
    case "approval_invalidated":
      return "This temporary room expired or was archived before the lifecycle update completed. Refresh room state.";
    case "room_read_only":
      return "This room is read-only and can no longer be renewed or promoted. Refresh room state.";
    case "conflicting_idempotency_key":
      return "This lifecycle request key was already used with different options. Refresh room state.";
    case "stale_policy_revision":
    case "policy_changed":
    case "stale_revision":
    default:
      return "Room state changed concurrently. Refresh room state before renewing or promoting.";
  }
}

function mergeMemoryItem(
  current: readonly MemoryItem[],
  incoming: MemoryItem,
): readonly MemoryItem[] {
  const index = current.findIndex((item) => item.memory_id === incoming.memory_id);
  if (index < 0) {
    return [incoming, ...current];
  }
  const existing = current[index];
  if (existing && incoming.revision < existing.revision) {
    return current;
  }
  const next = [...current];
  next[index] = incoming;
  return next;
}

function mergeMemoryList(
  current: readonly MemoryItem[],
  incoming: readonly MemoryItem[],
): readonly MemoryItem[] {
  const existingById = new Map(current.map((item) => [item.memory_id, item]));
  return incoming.map((item) => {
    const existing = existingById.get(item.memory_id);
    if (existing && item.revision < existing.revision) {
      return existing;
    }
    return item;
  });
}

function mergeSuggestion(
  current: readonly MemorySuggestion[],
  incoming: MemorySuggestion,
): readonly MemorySuggestion[] {
  const index = current.findIndex((item) => item.suggestion_id === incoming.suggestion_id);
  if (index < 0) {
    return [incoming, ...current];
  }
  const existing = current[index];
  if (existing && incoming.revision < existing.revision) {
    return current;
  }
  const next = [...current];
  next[index] = incoming;
  return next;
}

function mergeSuggestionList(
  current: readonly MemorySuggestion[],
  incoming: readonly MemorySuggestion[],
): readonly MemorySuggestion[] {
  const existingById = new Map(current.map((item) => [item.suggestion_id, item]));
  return incoming.map((item) => {
    const existing = existingById.get(item.suggestion_id);
    if (existing && item.revision < existing.revision) {
      return existing;
    }
    return item;
  });
}

function mergeDeletionList(
  current: readonly DeletionStatusRecord[],
  incoming: readonly DeletionStatusRecord[],
): readonly DeletionStatusRecord[] {
  const existingById = new Map(current.map((item) => [item.deletion_id, item]));
  return incoming.map((item) => {
    const existing = existingById.get(item.deletion_id);
    if (existing && item.revision < existing.revision) {
      return existing;
    }
    return item;
  });
}

export function useMemoryControls(
  options: UseMemoryControlsOptions = {},
): UseMemoryControlsResult {
  const {
    client: injectedClient,
    baseUrl,
    fetchImplementation,
    roomId = null,
    autoLoad = true,
    initialIncludeSuperseded = true,
    initialIncludeExcluded = true,
    onAuthorizationLost,
  } = options;

  const client = useMemo(
    () => injectedClient ?? createMemoryPrivacyClient({ baseUrl, fetchImplementation }),
    [injectedClient, baseUrl, fetchImplementation],
  );

  const [memories, setMemories] = useState<readonly MemoryItem[]>([]);
  const [selectedMemoryId, setSelectedMemoryId] = useState<Identifier | null>(null);
  const [suggestions, setSuggestions] = useState<readonly MemorySuggestion[]>([]);
  const [pendingSuggestionCount, setPendingSuggestionCount] = useState(0);
  const [deletions, setDeletions] = useState<readonly DeletionStatusRecord[]>([]);
  const [outstandingDeletionCount, setOutstandingDeletionCount] = useState(0);
  const [completedDeletionCount, setCompletedDeletionCount] = useState(0);
  const [backupRetentionDays, setBackupRetentionDays] = useState(DEFAULT_BACKUP_RETENTION_DAYS);
  const [backupRetentionNotice, setBackupRetentionNotice] = useState(
    DEFAULT_BACKUP_RETENTION_NOTICE,
  );
  const [roomPrivacyPolicy, setRoomPrivacyPolicy] = useState<RoomPrivacyPolicy | null>(null);
  const [promotedRoomDetail, setPromotedRoomDetail] = useState<RoomDetail | null>(null);
  const [lastForgetResult, setLastForgetResult] = useState<MemoryForgetResult | null>(null);
  const [lastExport, setLastExport] = useState<PrivacyExport | null>(null);

  const [scopeFilter, setScopeFilter] = useState<MemoryScope | "all">("all");
  const [confirmationFilter, setConfirmationFilter] = useState<MemoryConfirmationStatus | "all">(
    "all",
  );
  const [includeSuperseded, setIncludeSuperseded] = useState(initialIncludeSuperseded);
  const [includeExcluded, setIncludeExcluded] = useState(initialIncludeExcluded);
  const [searchQuery, setSearchQuery] = useState("");

  const [loading, setLoading] = useState(autoLoad);
  const [refreshing, setRefreshing] = useState(false);
  const [creating, setCreating] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [updatingPolicy, setUpdatingPolicy] = useState(false);
  const [promotingRoom, setPromotingRoom] = useState(false);
  const [renewingRoom, setRenewingRoom] = useState(false);
  const [busyMemoryIds, setBusyMemoryIds] = useState<ReadonlySet<string>>(() => new Set());
  const [busySuggestionIds, setBusySuggestionIds] = useState<ReadonlySet<string>>(() => new Set());

  const [error, setError] = useState<MemorySurfaceError | null>(null);
  const [conflictByMemoryId, setConflictByMemoryId] = useState<
    Readonly<Record<string, MemoryConflictNotice>>
  >({});
  const [conflictBySuggestionId, setConflictBySuggestionId] = useState<
    Readonly<Record<string, MemoryConflictNotice>>
  >({});
  const [policyConflict, setPolicyConflict] = useState<MemoryConflictNotice | null>(null);
  const [roomLifecycleConflict, setRoomLifecycleConflict] = useState<MemoryConflictNotice | null>(
    null,
  );
  const [announcement, setAnnouncement] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const onAuthorizationLostRef = useRef(onAuthorizationLost);
  onAuthorizationLostRef.current = onAuthorizationLost;
  const clientVersionRef = useRef(0);
  const roomScopeVersionRef = useRef(0);
  const roomIdRef = useRef<Identifier | null>(roomId);
  const memoryListGenRef = useRef(0);
  const suggestionListGenRef = useRef(0);
  const deletionListGenRef = useRef(0);
  const policyGenRef = useRef(0);
  const activeRefreshAbortRef = useRef<AbortController | null>(null);
  const memoryBusyCountsRef = useRef<Map<string, number>>(new Map());
  const suggestionBusyCountsRef = useRef<Map<string, number>>(new Map());

  roomIdRef.current = roomId;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      activeRefreshAbortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    clientVersionRef.current += 1;
    memoryListGenRef.current += 1;
    suggestionListGenRef.current += 1;
    deletionListGenRef.current += 1;
    setMemories([]);
    setSelectedMemoryId(null);
    setSuggestions([]);
    setPendingSuggestionCount(0);
    setDeletions([]);
    setOutstandingDeletionCount(0);
    setCompletedDeletionCount(0);
    setLastForgetResult(null);
    setLastExport(null);
    setConflictByMemoryId({});
    setConflictBySuggestionId({});
  }, [client]);

  useEffect(() => {
    roomScopeVersionRef.current += 1;
    policyGenRef.current += 1;
    activeRefreshAbortRef.current?.abort();
    activeRefreshAbortRef.current = null;
    setRefreshing(false);
    setRoomPrivacyPolicy(null);
    setPromotedRoomDetail(null);
    setPolicyConflict(null);
    setRoomLifecycleConflict(null);
  }, [client, roomId]);

  const clearSensitiveState = useCallback(() => {
    clientVersionRef.current += 1;
    roomScopeVersionRef.current += 1;
    memoryListGenRef.current += 1;
    suggestionListGenRef.current += 1;
    deletionListGenRef.current += 1;
    policyGenRef.current += 1;
    activeRefreshAbortRef.current?.abort();
    activeRefreshAbortRef.current = null;
    setMemories([]);
    setSelectedMemoryId(null);
    setSuggestions([]);
    setPendingSuggestionCount(0);
    setDeletions([]);
    setOutstandingDeletionCount(0);
    setCompletedDeletionCount(0);
    setRoomPrivacyPolicy(null);
    setPromotedRoomDetail(null);
    setLastForgetResult(null);
    setLastExport(null);
    setConflictByMemoryId({});
    setConflictBySuggestionId({});
    setPolicyConflict(null);
    setRoomLifecycleConflict(null);
    setAnnouncement(null);
  }, []);

  const handleSurfaceError = useCallback(
    (err: unknown) => {
      const authLossReason = authLossReasonFromError(err);
      if (authLossReason !== null) {
        clearSensitiveState();
        setError(toSurfaceError(err));
        onAuthorizationLostRef.current?.(authLossReason);
        return;
      }
      setError(toSurfaceError(err));
    },
    [clearSensitiveState],
  );

  const setMemoryBusy = useCallback((memoryId: string, busy: boolean) => {
    const counts = memoryBusyCountsRef.current;
    const prev = counts.get(memoryId) ?? 0;
    const nextCount = busy ? prev + 1 : Math.max(0, prev - 1);
    if (nextCount === 0) {
      counts.delete(memoryId);
    } else {
      counts.set(memoryId, nextCount);
    }
    setBusyMemoryIds(new Set(counts.keys()));
  }, []);

  const setSuggestionBusy = useCallback((suggestionId: string, busy: boolean) => {
    const counts = suggestionBusyCountsRef.current;
    const prev = counts.get(suggestionId) ?? 0;
    const nextCount = busy ? prev + 1 : Math.max(0, prev - 1);
    if (nextCount === 0) {
      counts.delete(suggestionId);
    } else {
      counts.set(suggestionId, nextCount);
    }
    setBusySuggestionIds(new Set(counts.keys()));
  }, []);

  const buildMemoriesQuery = useCallback(
    () => ({
      scope: scopeFilter === "all" ? undefined : scopeFilter,
      confirmation_status: confirmationFilter === "all" ? undefined : confirmationFilter,
      include_superseded: includeSuperseded,
      include_excluded: includeExcluded,
      q: searchQuery.trim() || undefined,
    }),
    [scopeFilter, confirmationFilter, includeSuperseded, includeExcluded, searchQuery],
  );

  const syncMemoriesList = useCallback(
    async (clientVersion: number, signal?: AbortSignal): Promise<void> => {
      const generation = ++memoryListGenRef.current;
      const list = await client.listMemories(buildMemoriesQuery(), signal);
      if (
        !mountedRef.current ||
        clientVersion !== clientVersionRef.current ||
        generation !== memoryListGenRef.current
      ) {
        return;
      }
      setMemories((prev) => mergeMemoryList(prev, list.items));
      setSelectedMemoryId((prev) => {
        if (prev && list.items.some((item) => item.memory_id === prev)) {
          return prev;
        }
        return list.items[0]?.memory_id ?? null;
      });
    },
    [client, buildMemoriesQuery],
  );

  const syncSuggestionsList = useCallback(
    async (clientVersion: number, signal?: AbortSignal): Promise<boolean> => {
      const generation = ++suggestionListGenRef.current;
      const currentRoomId = roomIdRef.current;
      const list = await client.listSuggestions(
        currentRoomId ? { room_id: currentRoomId } : undefined,
        signal,
      );
      if (
        !mountedRef.current ||
        clientVersion !== clientVersionRef.current ||
        generation !== suggestionListGenRef.current
      ) {
        return false;
      }
      setSuggestions((prev) => mergeSuggestionList(prev, list.items));
      setPendingSuggestionCount(list.pending_count);
      return true;
    },
    [client],
  );

  const syncDeletionsList = useCallback(
    async (clientVersion: number, signal?: AbortSignal): Promise<void> => {
      const generation = ++deletionListGenRef.current;
      const list = await client.listDeletions(undefined, signal);
      if (
        !mountedRef.current ||
        clientVersion !== clientVersionRef.current ||
        generation !== deletionListGenRef.current
      ) {
        return;
      }
      setDeletions((prev) => mergeDeletionList(prev, list.items));
      setOutstandingDeletionCount(list.outstanding_count);
      setCompletedDeletionCount(list.completed_count);
      setBackupRetentionDays(list.backup_retention_days);
      setBackupRetentionNotice(list.backup_retention_notice);
    },
    [client],
  );

  const syncRoomPrivacyPolicy = useCallback(
    async (roomScopeVersion: number, signal?: AbortSignal): Promise<void> => {
      const targetRoomId = roomIdRef.current;
      if (!targetRoomId) {
        setRoomPrivacyPolicy(null);
        return;
      }
      const generation = ++policyGenRef.current;
      const policy = await client.getRoomPrivacyPolicy(targetRoomId, signal);
      if (
        !mountedRef.current ||
        roomScopeVersion !== roomScopeVersionRef.current ||
        generation !== policyGenRef.current
      ) {
        return;
      }
      setRoomPrivacyPolicy(policy);
    },
    [client],
  );

  const refresh = useCallback(async () => {
    activeRefreshAbortRef.current?.abort();
    const controller = new AbortController();
    activeRefreshAbortRef.current = controller;
    const clientVersion = clientVersionRef.current;
    const roomScopeVersion = roomScopeVersionRef.current;
    const memoryGen = ++memoryListGenRef.current;
    const suggestionGen = ++suggestionListGenRef.current;
    const deletionGen = ++deletionListGenRef.current;
    const policyGen = ++policyGenRef.current;

    setRefreshing(true);
    setError(null);
    try {
      const [memoryList, suggestionList, deletionList, policy] = await Promise.all([
        client.listMemories(buildMemoriesQuery(), controller.signal),
        client.listSuggestions(roomId ? { room_id: roomId } : undefined, controller.signal),
        client.listDeletions(undefined, controller.signal),
        roomId ? client.getRoomPrivacyPolicy(roomId, controller.signal) : Promise.resolve(null),
      ]);
      if (!mountedRef.current || activeRefreshAbortRef.current !== controller) {
        return;
      }

      let appliedAny = false;
      if (clientVersion === clientVersionRef.current && memoryGen === memoryListGenRef.current) {
        appliedAny = true;
        setMemories((prev) => mergeMemoryList(prev, memoryList.items));
        setSelectedMemoryId((prev) => {
          if (prev && memoryList.items.some((item) => item.memory_id === prev)) {
            return prev;
          }
          return memoryList.items[0]?.memory_id ?? null;
        });
        setConflictByMemoryId({});
      }
      if (
        clientVersion === clientVersionRef.current &&
        suggestionGen === suggestionListGenRef.current
      ) {
        appliedAny = true;
        setSuggestions((prev) => mergeSuggestionList(prev, suggestionList.items));
        setPendingSuggestionCount(suggestionList.pending_count);
        setConflictBySuggestionId({});
      }
      if (clientVersion === clientVersionRef.current && deletionGen === deletionListGenRef.current) {
        appliedAny = true;
        setDeletions((prev) => mergeDeletionList(prev, deletionList.items));
        setOutstandingDeletionCount(deletionList.outstanding_count);
        setCompletedDeletionCount(deletionList.completed_count);
        setBackupRetentionDays(deletionList.backup_retention_days);
        setBackupRetentionNotice(deletionList.backup_retention_notice);
      }
      if (roomScopeVersion === roomScopeVersionRef.current && policyGen === policyGenRef.current) {
        appliedAny = true;
        setRoomPrivacyPolicy(policy);
        setPolicyConflict(null);
        setRoomLifecycleConflict(null);
      }
      if (appliedAny) {
        setAnnouncement("Memory, suggestions, and deletion state refreshed.");
      }
    } catch (err) {
      if (
        isAbortError(err) ||
        !mountedRef.current ||
        activeRefreshAbortRef.current !== controller
      ) {
        return;
      }
      handleSurfaceError(err);
    } finally {
      if (mountedRef.current && (activeRefreshAbortRef.current === controller || activeRefreshAbortRef.current === null)) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [client, roomId, buildMemoriesQuery, handleSurfaceError]);

  useEffect(() => {
    if (!autoLoad) {
      setLoading(false);
      return;
    }
    void refresh();
  }, [autoLoad, refresh]);

  const inspectMemory = useCallback(
    async (memoryId: Identifier): Promise<MemoryItem | null> => {
      const clientVersion = clientVersionRef.current;
      setSelectedMemoryId(memoryId);
      setMemoryBusy(memoryId, true);
      setError(null);
      try {
        const detail = await client.getMemory(memoryId);
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return null;
        }
        setMemories((prev) => mergeMemoryItem(prev, detail));
        setConflictByMemoryId((prev) => {
          if (!(memoryId in prev)) {
            return prev;
          }
          const { [memoryId]: _removed, ...rest } = prev;
          return rest;
        });
        return detail;
      } catch (err) {
        if (!isAbortError(err) && mountedRef.current && clientVersion === clientVersionRef.current) {
          handleSurfaceError(err);
        }
        return null;
      } finally {
        if (mountedRef.current) {
          setMemoryBusy(memoryId, false);
        }
      }
    },
    [client, setMemoryBusy, handleSurfaceError],
  );

  const saveMemory = useCallback(
    async (request: MemoryCreateRequest): Promise<MemoryItem | null> => {
      const clientVersion = clientVersionRef.current;
      setCreating(true);
      setError(null);
      try {
        let created: MemoryItem;
        try {
          created = await client.createMemory(request);
        } catch (err) {
          if (
            !isAbortError(err) &&
            mountedRef.current &&
            clientVersion === clientVersionRef.current
          ) {
            handleSurfaceError(err);
          }
          return null;
        }
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return created;
        }
        setMemories((prev) => mergeMemoryItem(prev, created));
        setSelectedMemoryId(created.memory_id);
        setAnnouncement(`Saved memory "${created.subject}".`);
        try {
          await syncMemoriesList(clientVersion);
        } catch (refreshErr) {
          if (
            !isAbortError(refreshErr) &&
            mountedRef.current &&
            clientVersion === clientVersionRef.current
          ) {
            handleSurfaceError(refreshErr);
          }
        }
        return created;
      } finally {
        if (mountedRef.current) {
          setCreating(false);
        }
      }
    },
    [client, syncMemoriesList, handleSurfaceError],
  );

  const updateMemory = useCallback(
    async (
      memoryId: Identifier,
      request: MemoryUpdateRequest,
    ): Promise<MemoryItem | null> => {
      const clientVersion = clientVersionRef.current;
      setMemoryBusy(memoryId, true);
      setError(null);
      try {
        const updated = await client.updateMemory(memoryId, request);
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return updated;
        }
        setMemories((prev) => mergeMemoryItem(prev, updated));
        setConflictByMemoryId((prev) => {
          if (!(memoryId in prev)) {
            return prev;
          }
          const { [memoryId]: _removed, ...rest } = prev;
          return rest;
        });
        if (request.excluded_from_recall !== undefined) {
          setAnnouncement(
            request.excluded_from_recall
              ? `Excluded "${updated.subject}" from recall.`
              : `Re-included "${updated.subject}" in recall.`,
          );
        } else if (request.confirmation_status === "confirmed") {
          setAnnouncement(`Confirmed memory "${updated.subject}".`);
        } else {
          setAnnouncement(`Updated memory "${updated.subject}".`);
        }
        return updated;
      } catch (err) {
        if (!isAbortError(err) && mountedRef.current && clientVersion === clientVersionRef.current) {
          if (isPrivacyConflictProblemError(err)) {
            setConflictByMemoryId((prev) => ({
              ...prev,
              [memoryId]: {
                code: err.code,
                detail: describeMemoryConflict(err.code),
                requiresRefresh: true,
              },
            }));
            setAnnouncement("Memory state conflict detected. Refresh required.");
          } else {
            handleSurfaceError(err);
          }
        }
        return null;
      } finally {
        if (mountedRef.current) {
          setMemoryBusy(memoryId, false);
        }
      }
    },
    [client, setMemoryBusy, handleSurfaceError],
  );

  const correctMemory = useCallback(
    async (
      memoryId: Identifier,
      request: MemoryCorrectRequest,
    ): Promise<MemoryCorrectionResult | null> => {
      const clientVersion = clientVersionRef.current;
      setMemoryBusy(memoryId, true);
      setError(null);
      try {
        const result = await client.correctMemory(memoryId, request);
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return result;
        }
        setMemories((prev) => {
          const withSuperseded = mergeMemoryItem(prev, result.superseded_memory);
          return mergeMemoryItem(withSuperseded, result.current_memory);
        });
        setSelectedMemoryId(result.current_memory.memory_id);
        setConflictByMemoryId((prev) => {
          if (!(memoryId in prev)) {
            return prev;
          }
          const { [memoryId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement(
          `Saved corrected memory version v${result.current_memory.version} for "${result.current_memory.subject}".`,
        );
        return result;
      } catch (err) {
        if (!isAbortError(err) && mountedRef.current && clientVersion === clientVersionRef.current) {
          if (isPrivacyConflictProblemError(err)) {
            setConflictByMemoryId((prev) => ({
              ...prev,
              [memoryId]: {
                code: err.code,
                detail: describeMemoryConflict(err.code),
                requiresRefresh: true,
              },
            }));
            setAnnouncement("Memory correction conflict detected. Refresh required.");
          } else {
            handleSurfaceError(err);
          }
        }
        return null;
      } finally {
        if (mountedRef.current) {
          setMemoryBusy(memoryId, false);
        }
      }
    },
    [client, setMemoryBusy, handleSurfaceError],
  );

  const forgetMemory = useCallback(
    async (
      memoryId: Identifier,
      options?: MemoryForgetOptions,
    ): Promise<MemoryForgetResult | null> => {
      const clientVersion = clientVersionRef.current;
      setMemoryBusy(memoryId, true);
      setError(null);
      try {
        let result: MemoryForgetResult;
        try {
          result = await client.forgetMemory(memoryId, options);
        } catch (err) {
          if (
            !isAbortError(err) &&
            mountedRef.current &&
            clientVersion === clientVersionRef.current
          ) {
            if (isPrivacyConflictProblemError(err)) {
              setConflictByMemoryId((prev) => ({
                ...prev,
                [memoryId]: {
                  code: err.code,
                  detail: describeMemoryConflict(err.code),
                  requiresRefresh: true,
                },
              }));
              setAnnouncement("Memory conflict detected while forgetting. Refresh required.");
            } else {
              handleSurfaceError(err);
            }
          }
          return null;
        }
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return result;
        }
        setMemories((prev) => prev.filter((item) => item.memory_id !== memoryId));
        setLastForgetResult(result);
        setConflictByMemoryId((prev) => {
          if (!(memoryId in prev)) {
            return prev;
          }
          const { [memoryId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement(
          `Memory forgotten and immediately removed from recall. Deletion ${result.deletion_id} tracked; conversation history is unaffected.`,
        );
        try {
          await syncDeletionsList(clientVersion);
        } catch (refreshErr) {
          if (
            !isAbortError(refreshErr) &&
            mountedRef.current &&
            clientVersion === clientVersionRef.current
          ) {
            handleSurfaceError(refreshErr);
          }
        }
        return result;
      } finally {
        if (mountedRef.current) {
          setMemoryBusy(memoryId, false);
        }
      }
    },
    [client, setMemoryBusy, syncDeletionsList, handleSurfaceError],
  );

  const decideSuggestion = useCallback(
    async (
      suggestionId: Identifier,
      request: MemorySuggestionDecisionRequest,
    ): Promise<MemorySuggestionDecisionResult | null> => {
      const clientVersion = clientVersionRef.current;
      setSuggestionBusy(suggestionId, true);
      setError(null);
      try {
        let result: MemorySuggestionDecisionResult;
        try {
          result = await client.decideSuggestion(suggestionId, request);
        } catch (err) {
          if (
            !isAbortError(err) &&
            mountedRef.current &&
            clientVersion === clientVersionRef.current
          ) {
            if (isPrivacyConflictProblemError(err)) {
              setConflictBySuggestionId((prev) => ({
                ...prev,
                [suggestionId]: {
                  code: err.code,
                  detail: describeSuggestionConflict(err.code),
                  requiresRefresh: true,
                },
              }));
              setAnnouncement("Memory suggestion conflict detected. Refresh required.");
            } else {
              handleSurfaceError(err);
            }
          }
          return null;
        }
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return result;
        }
        setSuggestions((prev) => mergeSuggestion(prev, result.suggestion));
        if (result.created_memory) {
          const created = result.created_memory;
          setMemories((prev) => mergeMemoryItem(prev, created));
          setSelectedMemoryId(created.memory_id);
        }
        setConflictBySuggestionId((prev) => {
          if (!(suggestionId in prev)) {
            return prev;
          }
          const { [suggestionId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement(
          request.decision === "accept"
            ? `Accepted suggestion "${result.suggestion.proposed_subject}" into saved memory.`
            : `Dismissed suggestion "${result.suggestion.proposed_subject}".`,
        );
        try {
          await syncSuggestionsList(clientVersion);
        } catch (refreshErr) {
          if (
            !isAbortError(refreshErr) &&
            mountedRef.current &&
            clientVersion === clientVersionRef.current
          ) {
            handleSurfaceError(refreshErr);
          }
        }
        return result;
      } finally {
        if (mountedRef.current) {
          setSuggestionBusy(suggestionId, false);
        }
      }
    },
    [client, setSuggestionBusy, syncSuggestionsList, handleSurfaceError],
  );

  const exportMemories = useCallback(
    async (request: PrivacyExportRequest): Promise<PrivacyExport | null> => {
      const clientVersion = clientVersionRef.current;
      setExporting(true);
      setError(null);
      try {
        const exported = await client.exportMemories(request);
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return exported;
        }
        setLastExport(exported);
        setAnnouncement(
          `Exported ${exported.memory_count} memories (${exported.format === "json_with_markdown" ? "JSON + Markdown" : "JSON"}).`,
        );
        return exported;
      } catch (err) {
        if (!isAbortError(err) && mountedRef.current && clientVersion === clientVersionRef.current) {
          handleSurfaceError(err);
        }
        return null;
      } finally {
        if (mountedRef.current) {
          setExporting(false);
        }
      }
    },
    [client, handleSurfaceError],
  );

  const updateRoomPrivacyPolicy = useCallback(
    async (request: RoomPrivacyPolicyUpdateRequest): Promise<RoomPrivacyPolicy | null> => {
      const targetRoomId = roomIdRef.current;
      if (!targetRoomId) {
        return null;
      }
      const roomScopeVersion = roomScopeVersionRef.current;
      setUpdatingPolicy(true);
      setError(null);
      try {
        const updated = await client.updateRoomPrivacyPolicy(targetRoomId, request);
        if (!mountedRef.current || roomScopeVersion !== roomScopeVersionRef.current) {
          return updated;
        }
        setRoomPrivacyPolicy(updated);
        setPolicyConflict(null);
        setAnnouncement("Room privacy capture and recall policy updated.");
        return updated;
      } catch (err) {
        if (
          !isAbortError(err) &&
          mountedRef.current &&
          roomScopeVersion === roomScopeVersionRef.current
        ) {
          if (isPrivacyConflictProblemError(err)) {
            setPolicyConflict({
              code: err.code,
              detail: describePolicyConflict(err.code),
              requiresRefresh: true,
            });
            setAnnouncement("Room privacy policy conflict detected. Refresh required.");
          } else {
            handleSurfaceError(err);
          }
        }
        return null;
      } finally {
        if (mountedRef.current) {
          setUpdatingPolicy(false);
        }
      }
    },
    [client, handleSurfaceError],
  );

  const promoteTemporaryRoom = useCallback(
    async (request: RoomPromoteRequest): Promise<RoomDetail | null> => {
      const targetRoomId = roomIdRef.current;
      if (!targetRoomId) {
        return null;
      }
      const roomScopeVersion = roomScopeVersionRef.current;
      setPromotingRoom(true);
      setError(null);
      try {
        let detail: RoomDetail;
        try {
          detail = await client.promoteRoom(targetRoomId, request);
        } catch (err) {
          if (
            !isAbortError(err) &&
            mountedRef.current &&
            roomScopeVersion === roomScopeVersionRef.current
          ) {
            if (isRoomConflictProblemError(err) || isPrivacyConflictProblemError(err)) {
              setRoomLifecycleConflict({
                code: err.code,
                detail: describeRoomLifecycleConflict(err.code),
                requiresRefresh: true,
              });
              setAnnouncement("Room promotion conflict detected. Refresh required.");
            } else {
              handleSurfaceError(err);
            }
          }
          return null;
        }
        if (!mountedRef.current || roomScopeVersion !== roomScopeVersionRef.current) {
          return detail;
        }
        setPromotedRoomDetail(detail);
        setRoomLifecycleConflict(null);
        setAnnouncement(`Promoted room "${detail.room.title}" to persistent storage.`);
        try {
          await syncRoomPrivacyPolicy(roomScopeVersion);
        } catch (refreshErr) {
          if (
            !isAbortError(refreshErr) &&
            mountedRef.current &&
            roomScopeVersion === roomScopeVersionRef.current
          ) {
            handleSurfaceError(refreshErr);
          }
        }
        return detail;
      } finally {
        if (mountedRef.current) {
          setPromotingRoom(false);
        }
      }
    },
    [client, syncRoomPrivacyPolicy, handleSurfaceError],
  );

  const renewTemporaryRoom = useCallback(
    async (request: RoomRenewRequest): Promise<RoomDetail | null> => {
      const targetRoomId = roomIdRef.current;
      if (!targetRoomId) {
        return null;
      }
      const roomScopeVersion = roomScopeVersionRef.current;
      setRenewingRoom(true);
      setError(null);
      try {
        let detail: RoomDetail;
        try {
          detail = await client.renewRoom(targetRoomId, request);
        } catch (err) {
          if (
            !isAbortError(err) &&
            mountedRef.current &&
            roomScopeVersion === roomScopeVersionRef.current
          ) {
            if (isRoomConflictProblemError(err) || isPrivacyConflictProblemError(err)) {
              setRoomLifecycleConflict({
                code: err.code,
                detail: describeRoomLifecycleConflict(err.code),
                requiresRefresh: true,
              });
              setAnnouncement("Temporary room renewal conflict detected. Refresh required.");
            } else {
              handleSurfaceError(err);
            }
          }
          return null;
        }
        if (!mountedRef.current || roomScopeVersion !== roomScopeVersionRef.current) {
          return detail;
        }
        setPromotedRoomDetail(detail);
        setRoomLifecycleConflict(null);
        setAnnouncement(
          `Extended temporary room "${detail.room.title}" expiry by ${request.extend_hours} hours.`,
        );
        try {
          await syncRoomPrivacyPolicy(roomScopeVersion);
        } catch (refreshErr) {
          if (
            !isAbortError(refreshErr) &&
            mountedRef.current &&
            roomScopeVersion === roomScopeVersionRef.current
          ) {
            handleSurfaceError(refreshErr);
          }
        }
        return detail;
      } finally {
        if (mountedRef.current) {
          setRenewingRoom(false);
        }
      }
    },
    [client, syncRoomPrivacyPolicy, handleSurfaceError],
  );

  const refreshMemory = useCallback(
    async (memoryId: Identifier): Promise<void> => {
      await inspectMemory(memoryId);
    },
    [inspectMemory],
  );

  const refreshSuggestion = useCallback(
    async (suggestionId: Identifier): Promise<void> => {
      const clientVersion = clientVersionRef.current;
      setSuggestionBusy(suggestionId, true);
      setError(null);
      try {
        const applied = await syncSuggestionsList(clientVersion);
        if (!applied || !mountedRef.current || clientVersion !== clientVersionRef.current) {
          return;
        }
        setConflictBySuggestionId((prev) => {
          if (!(suggestionId in prev)) {
            return prev;
          }
          const { [suggestionId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement("Memory suggestions refreshed.");
      } catch (err) {
        if (!isAbortError(err) && mountedRef.current && clientVersion === clientVersionRef.current) {
          handleSurfaceError(err);
        }
      } finally {
        if (mountedRef.current) {
          setSuggestionBusy(suggestionId, false);
        }
      }
    },
    [setSuggestionBusy, syncSuggestionsList, handleSurfaceError],
  );

  const refreshPolicy = useCallback(async (): Promise<void> => {
    const roomScopeVersion = roomScopeVersionRef.current;
    setError(null);
    try {
      await syncRoomPrivacyPolicy(roomScopeVersion);
      if (mountedRef.current && roomScopeVersion === roomScopeVersionRef.current) {
        setPolicyConflict(null);
        setRoomLifecycleConflict(null);
        setAnnouncement("Room privacy policy refreshed.");
      }
    } catch (err) {
      if (
        !isAbortError(err) &&
        mountedRef.current &&
        roomScopeVersion === roomScopeVersionRef.current
      ) {
        handleSurfaceError(err);
      }
    }
  }, [syncRoomPrivacyPolicy, handleSurfaceError]);

  const refreshDeletions = useCallback(async (): Promise<void> => {
    const clientVersion = clientVersionRef.current;
    setError(null);
    try {
      await syncDeletionsList(clientVersion);
      if (mountedRef.current && clientVersion === clientVersionRef.current) {
        setAnnouncement("Deletion status refreshed.");
      }
    } catch (err) {
      if (!isAbortError(err) && mountedRef.current && clientVersion === clientVersionRef.current) {
        handleSurfaceError(err);
      }
    }
  }, [syncDeletionsList, handleSurfaceError]);

  const clearError = useCallback(() => {
    setError(null);
  }, []);

  const clearExport = useCallback(() => {
    setLastExport(null);
  }, []);

  const selectedMemory = useMemo(
    () => memories.find((item) => item.memory_id === selectedMemoryId) ?? memories[0] ?? null,
    [memories, selectedMemoryId],
  );

  return {
    memories,
    selectedMemoryId: selectedMemory?.memory_id ?? null,
    selectedMemory,
    suggestions,
    pendingSuggestionCount,
    deletions,
    outstandingDeletionCount,
    completedDeletionCount,
    backupRetentionDays,
    backupRetentionNotice,
    roomPrivacyPolicy,
    promotedRoomDetail,
    lastForgetResult,
    lastExport,
    scopeFilter,
    confirmationFilter,
    includeSuperseded,
    includeExcluded,
    searchQuery,
    loading,
    refreshing,
    creating,
    exporting,
    updatingPolicy,
    promotingRoom,
    renewingRoom,
    busyMemoryIds,
    busySuggestionIds,
    error,
    conflictByMemoryId,
    conflictBySuggestionId,
    policyConflict,
    roomLifecycleConflict,
    announcement,
    selectMemory: setSelectedMemoryId,
    setScopeFilter,
    setConfirmationFilter,
    setIncludeSuperseded,
    setIncludeExcluded,
    setSearchQuery,
    refresh,
    inspectMemory,
    saveMemory,
    updateMemory,
    correctMemory,
    forgetMemory,
    decideSuggestion,
    exportMemories,
    updateRoomPrivacyPolicy,
    promoteTemporaryRoom,
    renewTemporaryRoom,
    refreshMemory,
    refreshSuggestion,
    refreshPolicy,
    refreshDeletions,
    clearError,
    clearExport,
  };
}
