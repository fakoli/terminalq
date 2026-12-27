import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { ApiPayloadError, ApiProblemError, ApiResponseError } from "../api/client";
import {
  createServicesPrivacyClient,
  isPrivacyConflictProblemError,
  type DisclosureDecisionRequest,
  type DisclosureDecisionResult,
  type DisclosureProposal,
  type FetchImplementation,
  type Identifier,
  type PrivacyConflictCode,
  type ServiceBinding,
  type ServiceConnectRequest,
  type ServiceRevokeRequest,
  type ServiceRevokeResult,
  type ServiceUpdateRequest,
  type ServicesPrivacyApiClient,
} from "../api/servicesPrivacy";

export interface PrivacySurfaceError {
  readonly status: number | null;
  readonly code: string;
  readonly detail: string;
}

export interface PrivacyConflictNotice {
  readonly code: PrivacyConflictCode;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export type PrivacyAuthorizationLossReason = "unauthorized" | "forbidden";

export interface UsePrivacyServicesOptions {
  readonly client?: ServicesPrivacyApiClient;
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly roomId?: Identifier | null;
  readonly autoLoad?: boolean;
  readonly onAuthorizationLost?: (reason: PrivacyAuthorizationLossReason) => void;
}

export interface UsePrivacyServicesResult {
  readonly services: readonly ServiceBinding[];
  readonly servicesTotal: number;
  readonly selectedBindingId: Identifier | null;
  readonly selectedService: ServiceBinding | null;
  readonly disclosures: readonly DisclosureProposal[];
  readonly pendingDisclosureCount: number;
  readonly loading: boolean;
  readonly refreshing: boolean;
  readonly connecting: boolean;
  readonly busyBindingIds: ReadonlySet<string>;
  readonly busyDisclosureIds: ReadonlySet<string>;
  readonly error: PrivacySurfaceError | null;
  readonly conflictByBindingId: Readonly<Record<string, PrivacyConflictNotice>>;
  readonly conflictByDisclosureId: Readonly<Record<string, PrivacyConflictNotice>>;
  readonly lastRevokeResult: ServiceRevokeResult | null;
  readonly announcement: string | null;
  readonly selectService: (bindingId: Identifier | null) => void;
  readonly refresh: () => Promise<void>;
  readonly inspectService: (bindingId: Identifier) => Promise<ServiceBinding | null>;
  readonly connectService: (request: ServiceConnectRequest) => Promise<ServiceBinding | null>;
  readonly updateService: (
    bindingId: Identifier,
    request: ServiceUpdateRequest,
  ) => Promise<ServiceBinding | null>;
  readonly revokeService: (
    bindingId: Identifier,
    request: ServiceRevokeRequest,
  ) => Promise<ServiceRevokeResult | null>;
  readonly decideDisclosure: (
    disclosureId: Identifier,
    request: DisclosureDecisionRequest,
  ) => Promise<DisclosureDecisionResult | null>;
  readonly refreshDisclosure: (disclosureId: Identifier) => Promise<void>;
  readonly refreshService: (bindingId: Identifier) => Promise<void>;
  readonly clearError: () => void;
}

function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === "AbortError";
}

function authLossReasonFromError(error: unknown): PrivacyAuthorizationLossReason | null {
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

function toSurfaceError(error: unknown): PrivacySurfaceError {
  if (isPrivacyConflictProblemError(error)) {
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
    detail: "Unable to complete the privacy services request.",
  };
}

function describeDisclosureConflict(code: PrivacyConflictCode): string {
  switch (code) {
    case "approval_invalidated":
      return "This proposal changed, expired, or was invalidated by a revocation. Refresh state before deciding.";
    case "policy_changed":
      return "Room or service policy changed while this proposal was open. Refresh state to review the updated terms.";
    case "conflicting_idempotency_key":
      return "A different decision was already recorded for this request key. Refresh state to view the current decision.";
    case "stale_revision":
    default:
      return "This disclosure proposal is stale or already decided elsewhere. Refresh state without overwriting newer decisions.";
  }
}

function describeServiceConflict(code: PrivacyConflictCode): string {
  switch (code) {
    case "policy_changed":
      return "Service policy changed concurrently. Refresh service state before applying edits.";
    case "conflicting_idempotency_key":
      return "This request key was already used with different settings. Refresh service state to inspect the latest binding.";
    case "approval_invalidated":
    case "stale_revision":
    default:
      return "Service binding state is out of date. Refresh service state before saving changes.";
  }
}

function mergeServiceBinding(
  current: readonly ServiceBinding[],
  incoming: ServiceBinding,
): readonly ServiceBinding[] {
  const index = current.findIndex((item) => item.binding_id === incoming.binding_id);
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

function mergeDisclosureProposal(
  current: readonly DisclosureProposal[],
  incoming: DisclosureProposal,
): readonly DisclosureProposal[] {
  const index = current.findIndex((item) => item.disclosure_id === incoming.disclosure_id);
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

function mergeServiceBindingList(
  current: readonly ServiceBinding[],
  incoming: readonly ServiceBinding[],
): readonly ServiceBinding[] {
  const existingById = new Map(current.map((item) => [item.binding_id, item]));
  return incoming.map((item) => {
    const existing = existingById.get(item.binding_id);
    if (existing && item.revision < existing.revision) {
      return existing;
    }
    return item;
  });
}

function mergeDisclosureList(
  current: readonly DisclosureProposal[],
  incoming: readonly DisclosureProposal[],
): readonly DisclosureProposal[] {
  const existingById = new Map(current.map((item) => [item.disclosure_id, item]));
  return incoming.map((item) => {
    const existing = existingById.get(item.disclosure_id);
    if (existing && item.revision < existing.revision) {
      return existing;
    }
    return item;
  });
}

export function usePrivacyServices(
  options: UsePrivacyServicesOptions = {},
): UsePrivacyServicesResult {
  const {
    client: injectedClient,
    baseUrl,
    fetchImplementation,
    roomId = null,
    autoLoad = true,
    onAuthorizationLost,
  } = options;

  const client = useMemo(
    () => injectedClient ?? createServicesPrivacyClient({ baseUrl, fetchImplementation }),
    [injectedClient, baseUrl, fetchImplementation],
  );

  const [services, setServices] = useState<readonly ServiceBinding[]>([]);
  const [servicesTotal, setServicesTotal] = useState(0);
  const [selectedBindingId, setSelectedBindingId] = useState<Identifier | null>(null);
  const [disclosures, setDisclosures] = useState<readonly DisclosureProposal[]>([]);
  const [pendingDisclosureCount, setPendingDisclosureCount] = useState(0);
  const [loading, setLoading] = useState(autoLoad);
  const [refreshing, setRefreshing] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [busyBindingIds, setBusyBindingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [busyDisclosureIds, setBusyDisclosureIds] = useState<ReadonlySet<string>>(() => new Set());
  const [error, setError] = useState<PrivacySurfaceError | null>(null);
  const [conflictByBindingId, setConflictByBindingId] = useState<
    Readonly<Record<string, PrivacyConflictNotice>>
  >({});
  const [conflictByDisclosureId, setConflictByDisclosureId] = useState<
    Readonly<Record<string, PrivacyConflictNotice>>
  >({});
  const [lastRevokeResult, setLastRevokeResult] = useState<ServiceRevokeResult | null>(null);
  const [announcement, setAnnouncement] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const onAuthorizationLostRef = useRef(onAuthorizationLost);
  onAuthorizationLostRef.current = onAuthorizationLost;
  const clientVersionRef = useRef(0);
  const roomScopeVersionRef = useRef(0);
  const roomIdRef = useRef<Identifier | null>(roomId);
  const serviceListGenRef = useRef(0);
  const disclosureListGenRef = useRef(0);
  const activeRefreshAbortRef = useRef<AbortController | null>(null);
  const bindingBusyCountsRef = useRef<Map<string, number>>(new Map());
  const disclosureBusyCountsRef = useRef<Map<string, number>>(new Map());

  roomIdRef.current = roomId;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      activeRefreshAbortRef.current?.abort();
    };
  }, []);

  // Separate client identity changes from room selection changes (F13, F14, F30)
  useEffect(() => {
    clientVersionRef.current += 1;
    serviceListGenRef.current += 1;
    setServices([]);
    setServicesTotal(0);
    setSelectedBindingId(null);
    setConflictByBindingId({});
    setLastRevokeResult(null);
  }, [client]);

  // Invalidate outstanding disclosure reads and active refresh whenever client or room scope changes (F8, F25, F27, F29)
  useEffect(() => {
    roomScopeVersionRef.current += 1;
    disclosureListGenRef.current += 1;
    activeRefreshAbortRef.current?.abort();
    activeRefreshAbortRef.current = null;
    setRefreshing(false);
    setDisclosures([]);
    setPendingDisclosureCount(0);
    setConflictByDisclosureId({});
  }, [client, roomId]);

  const clearSensitiveState = useCallback(() => {
    clientVersionRef.current += 1;
    roomScopeVersionRef.current += 1;
    serviceListGenRef.current += 1;
    disclosureListGenRef.current += 1;
    activeRefreshAbortRef.current?.abort();
    activeRefreshAbortRef.current = null;
    setServices([]);
    setServicesTotal(0);
    setSelectedBindingId(null);
    setDisclosures([]);
    setPendingDisclosureCount(0);
    setConflictByBindingId({});
    setConflictByDisclosureId({});
    setLastRevokeResult(null);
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

  const setBindingBusy = useCallback((bindingId: string, busy: boolean) => {
    const counts = bindingBusyCountsRef.current;
    const prev = counts.get(bindingId) ?? 0;
    const nextCount = busy ? prev + 1 : Math.max(0, prev - 1);
    if (nextCount === 0) {
      counts.delete(bindingId);
    } else {
      counts.set(bindingId, nextCount);
    }
    setBusyBindingIds(new Set(counts.keys()));
  }, []);

  const setDisclosureBusy = useCallback((disclosureId: string, busy: boolean) => {
    const counts = disclosureBusyCountsRef.current;
    const prev = counts.get(disclosureId) ?? 0;
    const nextCount = busy ? prev + 1 : Math.max(0, prev - 1);
    if (nextCount === 0) {
      counts.delete(disclosureId);
    } else {
      counts.set(disclosureId, nextCount);
    }
    setBusyDisclosureIds(new Set(counts.keys()));
  }, []);

  const syncServicesList = useCallback(
    async (clientVersion: number, signal?: AbortSignal): Promise<void> => {
      const generation = ++serviceListGenRef.current;
      const serviceList = await client.listServices(undefined, signal);
      if (
        !mountedRef.current ||
        clientVersion !== clientVersionRef.current ||
        generation !== serviceListGenRef.current
      ) {
        return;
      }
      setServices((prev) => mergeServiceBindingList(prev, serviceList.items));
      setServicesTotal(serviceList.total);
      setSelectedBindingId((prev) => {
        if (prev && serviceList.items.some((item) => item.binding_id === prev)) {
          return prev;
        }
        return serviceList.items[0]?.binding_id ?? null;
      });
    },
    [client],
  );

  const syncDisclosuresList = useCallback(
    async (roomScopeVersion: number, signal?: AbortSignal): Promise<boolean> => {
      const generation = ++disclosureListGenRef.current;
      const currentRoomId = roomIdRef.current;
      const disclosureList = await client.listDisclosures(
        currentRoomId ? { room_id: currentRoomId } : undefined,
        signal,
      );
      if (
        !mountedRef.current ||
        roomScopeVersion !== roomScopeVersionRef.current ||
        generation !== disclosureListGenRef.current
      ) {
        return false;
      }
      setDisclosures((prev) => mergeDisclosureList(prev, disclosureList.items));
      setPendingDisclosureCount(disclosureList.pending_count);
      return true;
    },
    [client],
  );

  const refresh = useCallback(async () => {
    activeRefreshAbortRef.current?.abort();
    const controller = new AbortController();
    activeRefreshAbortRef.current = controller;
    const clientVersion = clientVersionRef.current;
    const roomScopeVersion = roomScopeVersionRef.current;
    const serviceGen = ++serviceListGenRef.current;
    const disclosureGen = ++disclosureListGenRef.current;

    setRefreshing(true);
    setError(null);
    try {
      const [serviceList, disclosureList] = await Promise.all([
        client.listServices(undefined, controller.signal),
        client.listDisclosures(roomId ? { room_id: roomId } : undefined, controller.signal),
      ]);
      if (!mountedRef.current || activeRefreshAbortRef.current !== controller) {
        return;
      }
      let appliedAny = false;
      if (clientVersion === clientVersionRef.current && serviceGen === serviceListGenRef.current) {
        appliedAny = true;
        setServices((prev) => mergeServiceBindingList(prev, serviceList.items));
        setServicesTotal(serviceList.total);
        setSelectedBindingId((prev) => {
          if (prev && serviceList.items.some((item) => item.binding_id === prev)) {
            return prev;
          }
          return serviceList.items[0]?.binding_id ?? null;
        });
        setConflictByBindingId({});
      }
      if (
        roomScopeVersion === roomScopeVersionRef.current &&
        disclosureGen === disclosureListGenRef.current
      ) {
        appliedAny = true;
        setDisclosures((prev) => mergeDisclosureList(prev, disclosureList.items));
        setPendingDisclosureCount(disclosureList.pending_count);
        setConflictByDisclosureId({});
      }
      if (appliedAny) {
        setAnnouncement("Services and disclosure state refreshed.");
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
  }, [client, roomId, handleSurfaceError]);

  useEffect(() => {
    if (!autoLoad) {
      setLoading(false);
      return;
    }
    void refresh();
  }, [autoLoad, refresh]);

  const inspectService = useCallback(
    async (bindingId: Identifier): Promise<ServiceBinding | null> => {
      const clientVersion = clientVersionRef.current;
      setSelectedBindingId(bindingId);
      setBindingBusy(bindingId, true);
      setError(null);
      try {
        const detail = await client.getService(bindingId);
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return null;
        }
        setServices((prev) => mergeServiceBinding(prev, detail));
        setConflictByBindingId((prev) => {
          if (!(bindingId in prev)) {
            return prev;
          }
          const { [bindingId]: _removed, ...rest } = prev;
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
          setBindingBusy(bindingId, false);
        }
      }
    },
    [client, setBindingBusy, handleSurfaceError],
  );

  const connectService = useCallback(
    async (request: ServiceConnectRequest): Promise<ServiceBinding | null> => {
      const clientVersion = clientVersionRef.current;
      setConnecting(true);
      setError(null);
      try {
        let created: ServiceBinding;
        try {
          created = await client.connectService(request);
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
        setServices((prev) => mergeServiceBinding(prev, created));
        setSelectedBindingId(created.binding_id);
        setAnnouncement(`Connected read-only service ${created.account_label}.`);

        try {
          await syncServicesList(clientVersion);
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
          setConnecting(false);
        }
      }
    },
    [client, syncServicesList, handleSurfaceError],
  );

  const updateService = useCallback(
    async (
      bindingId: Identifier,
      request: ServiceUpdateRequest,
    ): Promise<ServiceBinding | null> => {
      const clientVersion = clientVersionRef.current;
      setBindingBusy(bindingId, true);
      setError(null);
      try {
        const updated = await client.updateService(bindingId, request);
        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return null;
        }
        setServices((prev) => mergeServiceBinding(prev, updated));
        setConflictByBindingId((prev) => {
          if (!(bindingId in prev)) {
            return prev;
          }
          const { [bindingId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement(
          request.renew_binding
            ? `Reauthorized service ${updated.account_label}.`
            : `Updated permissions for ${updated.account_label}.`,
        );
        return updated;
      } catch (err) {
        if (!isAbortError(err) && mountedRef.current && clientVersion === clientVersionRef.current) {
          if (isPrivacyConflictProblemError(err)) {
            setConflictByBindingId((prev) => ({
              ...prev,
              [bindingId]: {
                code: err.code,
                detail: describeServiceConflict(err.code),
                requiresRefresh: true,
              },
            }));
            setAnnouncement("Service state conflict detected. Refresh required.");
          } else {
            handleSurfaceError(err);
          }
        }
        return null;
      } finally {
        if (mountedRef.current) {
          setBindingBusy(bindingId, false);
        }
      }
    },
    [client, setBindingBusy, handleSurfaceError],
  );

  const revokeService = useCallback(
    async (
      bindingId: Identifier,
      request: ServiceRevokeRequest,
    ): Promise<ServiceRevokeResult | null> => {
      const clientVersion = clientVersionRef.current;
      setBindingBusy(bindingId, true);
      setError(null);
      try {
        let result: ServiceRevokeResult;
        try {
          result = await client.revokeService(bindingId, request);
        } catch (err) {
          if (
            !isAbortError(err) &&
            mountedRef.current &&
            clientVersion === clientVersionRef.current
          ) {
            if (isPrivacyConflictProblemError(err)) {
              setConflictByBindingId((prev) => ({
                ...prev,
                [bindingId]: {
                  code: err.code,
                  detail: describeServiceConflict(err.code),
                  requiresRefresh: true,
                },
              }));
              setAnnouncement("Service conflict detected while disconnecting. Refresh required.");
            } else {
              handleSurfaceError(err);
            }
          }
          return null;
        }

        if (!mountedRef.current || clientVersion !== clientVersionRef.current) {
          return result;
        }

        setServices((prev) => mergeServiceBinding(prev, result.binding));
        setLastRevokeResult(result);
        setConflictByBindingId((prev) => {
          if (!(bindingId in prev)) {
            return prev;
          }
          const { [bindingId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement(
          `Disconnected ${result.binding.account_label}. Revocation epoch ${result.revocation_epoch}.`,
        );

        if (result.invalidated_disclosure_count > 0) {
          const currentRoomScope = roomScopeVersionRef.current;
          try {
            await syncDisclosuresList(currentRoomScope);
          } catch (refreshErr) {
            if (
              !isAbortError(refreshErr) &&
              mountedRef.current &&
              currentRoomScope === roomScopeVersionRef.current
            ) {
              handleSurfaceError(refreshErr);
            }
          }
        }
        return result;
      } finally {
        if (mountedRef.current) {
          setBindingBusy(bindingId, false);
        }
      }
    },
    [client, setBindingBusy, syncDisclosuresList, handleSurfaceError],
  );

  const decideDisclosure = useCallback(
    async (
      disclosureId: Identifier,
      request: DisclosureDecisionRequest,
    ): Promise<DisclosureDecisionResult | null> => {
      const roomScopeVersion = roomScopeVersionRef.current;
      setDisclosureBusy(disclosureId, true);
      setError(null);
      try {
        let result: DisclosureDecisionResult;
        try {
          result = await client.decideDisclosure(disclosureId, request);
        } catch (err) {
          if (
            !isAbortError(err) &&
            mountedRef.current &&
            roomScopeVersion === roomScopeVersionRef.current
          ) {
            if (isPrivacyConflictProblemError(err)) {
              setConflictByDisclosureId((prev) => ({
                ...prev,
                [disclosureId]: {
                  code: err.code,
                  detail: describeDisclosureConflict(err.code),
                  requiresRefresh: true,
                },
              }));
              setAnnouncement(
                "Disclosure conflict detected. Refresh state to review the latest proposal.",
              );
            } else {
              handleSurfaceError(err);
            }
          }
          return null;
        }

        if (!mountedRef.current || roomScopeVersion !== roomScopeVersionRef.current) {
          return result;
        }

        setDisclosures((prev) => mergeDisclosureProposal(prev, result.disclosure));
        setConflictByDisclosureId((prev) => {
          if (!(disclosureId in prev)) {
            return prev;
          }
          const { [disclosureId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement(
          request.decision === "approve_once"
            ? "Disclosure approved once."
            : "Disclosure denied.",
        );

        try {
          await syncDisclosuresList(roomScopeVersion);
        } catch (refreshErr) {
          if (
            !isAbortError(refreshErr) &&
            mountedRef.current &&
            roomScopeVersion === roomScopeVersionRef.current
          ) {
            handleSurfaceError(refreshErr);
          }
        }
        return result;
      } finally {
        if (mountedRef.current) {
          setDisclosureBusy(disclosureId, false);
        }
      }
    },
    [client, setDisclosureBusy, syncDisclosuresList, handleSurfaceError],
  );

  const refreshDisclosure = useCallback(
    async (disclosureId: Identifier): Promise<void> => {
      const roomScopeVersion = roomScopeVersionRef.current;
      setDisclosureBusy(disclosureId, true);
      setError(null);
      try {
        const applied = await syncDisclosuresList(roomScopeVersion);
        if (!applied || !mountedRef.current || roomScopeVersion !== roomScopeVersionRef.current) {
          return;
        }
        setConflictByDisclosureId((prev) => {
          if (!(disclosureId in prev)) {
            return prev;
          }
          const { [disclosureId]: _removed, ...rest } = prev;
          return rest;
        });
        setAnnouncement("Disclosure proposal refreshed.");
      } catch (err) {
        if (
          !isAbortError(err) &&
          mountedRef.current &&
          roomScopeVersion === roomScopeVersionRef.current
        ) {
          handleSurfaceError(err);
        }
      } finally {
        if (mountedRef.current) {
          setDisclosureBusy(disclosureId, false);
        }
      }
    },
    [setDisclosureBusy, syncDisclosuresList, handleSurfaceError],
  );

  const refreshService = useCallback(
    async (bindingId: Identifier): Promise<void> => {
      await inspectService(bindingId);
    },
    [inspectService],
  );

  const clearError = useCallback(() => {
    setError(null);
  }, []);

  const selectedService = useMemo(
    () => services.find((item) => item.binding_id === selectedBindingId) ?? services[0] ?? null,
    [services, selectedBindingId],
  );

  return {
    services,
    servicesTotal,
    selectedBindingId: selectedService?.binding_id ?? null,
    selectedService,
    disclosures,
    pendingDisclosureCount,
    loading,
    refreshing,
    connecting,
    busyBindingIds,
    busyDisclosureIds,
    error,
    conflictByBindingId,
    conflictByDisclosureId,
    lastRevokeResult,
    announcement,
    selectService: setSelectedBindingId,
    refresh,
    inspectService,
    connectService,
    updateService,
    revokeService,
    decideDisclosure,
    refreshDisclosure,
    refreshService,
    clearError,
  };
}
