import { useEffect, useRef, useState } from "react";

import {
  ApiResponseError,
  createApiClient,
  isAuthorizationFailureError,
  type ApiClient,
  type Identifier,
  type RoomEvent,
  type RoomList,
  type RoomSnapshot,
  type RoomStreamResetReason,
  type RoomStreamSubscription,
  type RoomStreamTransport,
  type Timestamp,
} from "../api/client";
import {
  DEFAULT_POLLING_INTERVAL_MS,
  DEFAULT_RECONNECT_DELAYS_MS,
  convergeRoomSnapshot,
  createFetchRoomStreamTransport,
  deduplicateRoomSnapshot,
  mergeRoomEvent,
} from "../api/sse";

export type RoomStreamStatus =
  | "idle"
  | "connecting"
  | "open"
  | "polling"
  | "unauthorized"
  | "error";

export type RoomStreamTransportMode = "idle" | "sse" | "polling" | "stopped";

export type AuthorizationLossReason =
  | "authorization_changed"
  | "unauthorized"
  | "forbidden"
  | "not_found"
  | "identity_changed";

export interface RoomStreamState {
  readonly status: RoomStreamStatus;
  readonly transportMode: RoomStreamTransportMode;
  readonly snapshot: RoomSnapshot | null;
  readonly watermark: number | null;
  readonly events: readonly RoomEvent[];
  readonly lastHeartbeatAt: Timestamp | null;
  readonly lastResetReason: RoomStreamResetReason | null;
  readonly authorizationLost: boolean;
  readonly availableRooms: RoomList | null;
  readonly error: string | null;
}

export interface UseRoomStreamOptions {
  readonly roomId: string | null;
  readonly principalId?: Identifier | null;
  readonly apiClient?: ApiClient;
  readonly transport?: RoomStreamTransport;
  readonly initialSnapshot?: RoomSnapshot | null;
  readonly initialEvents?: readonly RoomEvent[];
  readonly pollingIntervalMs?: number;
  readonly reconnectDelaysMs?: readonly number[];
  readonly onRoomsRefreshed?: (rooms: RoomList) => void;
  readonly onAuthorizationLost?: (reason: AuthorizationLossReason) => void;
}

const NO_EVENTS: readonly RoomEvent[] = [];

interface ScopedRoomStreamState extends RoomStreamState {
  readonly roomId: string | null;
  readonly principalId: Identifier | null | undefined;
}

interface InitialEventSnapshot {
  readonly roomId: string | null;
  readonly principalId: Identifier | null | undefined;
  readonly fingerprint: string;
  readonly events: readonly RoomEvent[];
}

function roomEvents(
  roomId: string | null,
  principalId: Identifier | null | undefined,
  events: readonly RoomEvent[],
): readonly RoomEvent[] {
  if (roomId === null || principalId === null) {
    return NO_EVENTS;
  }
  const filtered: RoomEvent[] = [];
  for (const event of events) {
    if (event.room_id === roomId) {
      const merged = mergeRoomEvent(filtered, event, 0);
      if (merged !== filtered) {
        filtered.length = 0;
        filtered.push(...merged);
      }
    }
  }
  return filtered;
}

function scopedSnapshot(
  roomId: string | null,
  principalId: Identifier | null | undefined,
  snapshot: RoomSnapshot | null | undefined,
): RoomSnapshot | null {
  if (roomId === null || principalId === null || !snapshot) {
    return null;
  }
  if (snapshot.room.room_id !== roomId) {
    return null;
  }
  return deduplicateRoomSnapshot(snapshot);
}

function canonicalJsonValue(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value.map(canonicalJsonValue);
  }
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value)
        .sort(([left], [right]) => left.localeCompare(right))
        .map(([key, entryValue]) => [key, canonicalJsonValue(entryValue)]),
    );
  }
  return value;
}

function stableInitialEventSnapshot(
  current: InitialEventSnapshot | null,
  roomId: string | null,
  principalId: Identifier | null | undefined,
  initialEvents: readonly RoomEvent[],
): InitialEventSnapshot {
  const scopedEvents = roomEvents(roomId, principalId, initialEvents);
  const fingerprint = JSON.stringify(canonicalJsonValue(scopedEvents));
  if (
    current?.roomId === roomId &&
    current.principalId === principalId &&
    current.fingerprint === fingerprint
  ) {
    return current;
  }
  return { roomId, principalId, fingerprint, events: scopedEvents };
}

function initialState(
  roomId: string | null,
  principalId: Identifier | null | undefined,
  initialEvents: readonly RoomEvent[],
  initialSnapshot: RoomSnapshot | null,
): ScopedRoomStreamState {
  if (principalId === null) {
    return {
      roomId,
      principalId,
      status: "unauthorized",
      transportMode: "stopped",
      snapshot: null,
      watermark: null,
      events: NO_EVENTS,
      lastHeartbeatAt: null,
      lastResetReason: null,
      authorizationLost: true,
      availableRooms: null,
      error: null,
    };
  }
  if (roomId === null) {
    return {
      roomId,
      principalId,
      status: "idle",
      transportMode: "idle",
      snapshot: null,
      watermark: null,
      events: NO_EVENTS,
      lastHeartbeatAt: null,
      lastResetReason: null,
      authorizationLost: false,
      availableRooms: null,
      error: null,
    };
  }
  return {
    roomId,
    principalId,
    status: "connecting",
    transportMode: "sse",
    snapshot: initialSnapshot,
    watermark: initialSnapshot ? initialSnapshot.watermark.event_seq : null,
    events: initialEvents,
    lastHeartbeatAt: null,
    lastResetReason: null,
    authorizationLost: false,
    availableRooms: null,
    error: null,
  };
}

function authLossReasonFromError(error: unknown): AuthorizationLossReason | null {
  if (!isAuthorizationFailureError(error)) {
    return null;
  }
  if (error instanceof ApiResponseError) {
    if (error.status === 401) {
      return "unauthorized";
    }
    if (error.status === 403) {
      return "forbidden";
    }
    if (error.status === 404) {
      return "not_found";
    }
  }
  return null;
}

export function useRoomStream({
  roomId,
  principalId,
  apiClient,
  transport,
  initialSnapshot = null,
  initialEvents = NO_EVENTS,
  pollingIntervalMs = DEFAULT_POLLING_INTERVAL_MS,
  reconnectDelaysMs = DEFAULT_RECONNECT_DELAYS_MS,
  onRoomsRefreshed,
  onAuthorizationLost,
}: UseRoomStreamOptions): RoomStreamState {
  const initialSnapshotRef = useRef<InitialEventSnapshot | null>(null);
  initialSnapshotRef.current = stableInitialEventSnapshot(
    initialSnapshotRef.current,
    roomId,
    principalId,
    initialEvents,
  );
  const scopedInitialEvents = initialSnapshotRef.current.events;
  const scopedInitialRoomSnapshot = scopedSnapshot(roomId, principalId, initialSnapshot);
  const scopedInitialRoomSnapshotRef = useRef<RoomSnapshot | null>(scopedInitialRoomSnapshot);
  scopedInitialRoomSnapshotRef.current = scopedInitialRoomSnapshot;

  const onRoomsRefreshedRef = useRef(onRoomsRefreshed);
  onRoomsRefreshedRef.current = onRoomsRefreshed;
  const onAuthorizationLostRef = useRef(onAuthorizationLost);
  onAuthorizationLostRef.current = onAuthorizationLost;

  const previousPrincipalRef = useRef<Identifier | null | undefined>(principalId);

  const defaultApiClientRef = useRef<ApiClient | null>(null);
  const defaultTransportRef = useRef<RoomStreamTransport | null>(null);

  const reconnectDelaysKey = reconnectDelaysMs.join(",");
  const effectivePollingIntervalMs =
    Number.isFinite(pollingIntervalMs) && pollingIntervalMs > 0
      ? pollingIntervalMs
      : DEFAULT_POLLING_INTERVAL_MS;

  const [state, setState] = useState<ScopedRoomStreamState>(() =>
    initialState(roomId, principalId, scopedInitialEvents, scopedInitialRoomSnapshot),
  );

  useEffect(() => {
    const previousPrincipal = previousPrincipalRef.current;
    previousPrincipalRef.current = principalId;

    if (principalId === null) {
      setState(initialState(roomId, principalId, NO_EVENTS, null));
      if (previousPrincipal !== undefined && previousPrincipal !== null) {
        onAuthorizationLostRef.current?.("identity_changed");
      }
      return;
    }

    if (roomId === null) {
      setState(initialState(null, principalId, NO_EVENTS, null));
      return;
    }

    const activeRoomId = roomId;

    const identityChanged =
      previousPrincipal !== undefined && previousPrincipal !== principalId;
    const seedSnapshot = identityChanged ? null : scopedInitialRoomSnapshotRef.current;
    const seedEvents = identityChanged ? NO_EVENTS : scopedInitialEvents;

    // Stream-only compatibility mode when caller passes a custom transport without an apiClient.
    const streamOnlyMode = transport !== undefined && apiClient === undefined;

    const resolvedApiClient: ApiClient | null = streamOnlyMode
      ? null
      : (apiClient ??
        (defaultApiClientRef.current ??= createApiClient()));
    const resolvedTransport: RoomStreamTransport =
      transport ?? (defaultTransportRef.current ??= createFetchRoomStreamTransport());

    const normalizedReconnectDelays =
      reconnectDelaysKey.length === 0
        ? []
        : reconnectDelaysKey
            .split(",")
            .map((entry) => Number(entry))
            .filter((entry) => Number.isFinite(entry) && entry >= 0);

    let active = true;
    let stoppedByAuth = false;
    let activeSubscription: RoomStreamSubscription | null = null;
    let activeSnapshotController: AbortController | null = null;
    let activeRoomsController: AbortController | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let pollTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectAttempt = 0;
    let currentSnapshot: RoomSnapshot | null = seedSnapshot;
    let appliedWatermark = seedSnapshot ? seedSnapshot.watermark.event_seq : 0;
    let lastObservedSeq = appliedWatermark;
    let snapshotFetchInFlight = false;
    let snapshotRefreshQueued = false;
    let snapshotFetchEpoch = 0;

    setState(initialState(roomId, principalId, seedEvents, seedSnapshot));

    function clearTimers(): void {
      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      if (pollTimer !== null) {
        clearTimeout(pollTimer);
        pollTimer = null;
      }
    }

    function closeSubscription(): void {
      const subscription = activeSubscription;
      activeSubscription = null;
      if (subscription) {
        subscription.close();
      }
    }

    function abortSnapshotFetch(): void {
      snapshotFetchEpoch += 1;
      snapshotFetchInFlight = false;
      snapshotRefreshQueued = false;
      const controller = activeSnapshotController;
      activeSnapshotController = null;
      if (controller) {
        controller.abort();
      }
    }

    function handleAuthorizationLoss(
      reason: AuthorizationLossReason,
      resetReason: RoomStreamResetReason | null,
      errorMessage: string,
    ): void {
      if (!active || stoppedByAuth) {
        return;
      }
      stoppedByAuth = true;
      clearTimers();
      closeSubscription();
      abortSnapshotFetch();
      currentSnapshot = null;
      appliedWatermark = 0;
      lastObservedSeq = 0;

      setState({
        roomId: activeRoomId,
        principalId,
        status: "unauthorized",
        transportMode: "stopped",
        snapshot: null,
        watermark: null,
        events: NO_EVENTS,
        lastHeartbeatAt: null,
        lastResetReason: resetReason,
        authorizationLost: true,
        availableRooms: null,
        error: errorMessage,
      });

      onAuthorizationLostRef.current?.(reason);

      if (resolvedApiClient) {
        const roomsController = new AbortController();
        activeRoomsController = roomsController;
        void resolvedApiClient
          .listRooms(roomsController.signal)
          .then((rooms) => {
            if (!active || activeRoomsController !== roomsController) {
              return;
            }
            setState((current) => ({
              ...current,
              availableRooms: rooms,
            }));
            onRoomsRefreshedRef.current?.(rooms);
          })
          .catch(() => {
            // Room discovery refresh is best-effort when session credentials have expired.
          });
      }
    }

    function applyAuthoritativeSnapshot(incoming: RoomSnapshot, clearEvents: boolean): boolean {
      const result = convergeRoomSnapshot(currentSnapshot, incoming);
      if (!result.applied) {
        return false;
      }
      currentSnapshot = result.snapshot;
      appliedWatermark = result.snapshot.watermark.event_seq;
      if (lastObservedSeq < appliedWatermark) {
        lastObservedSeq = appliedWatermark;
      }
      setState((current) => {
        const sameScope = current.roomId === activeRoomId && current.principalId === principalId;
        const nextEvents = clearEvents
          ? NO_EVENTS
          : sameScope
            ? current.events
            : seedEvents;
        return {
          ...current,
          roomId: activeRoomId,
          principalId,
          snapshot: result.snapshot,
          watermark: appliedWatermark,
          events: nextEvents,
        };
      });
      return true;
    }

    function refreshSnapshotFromEvent(): void {
      if (!active || stoppedByAuth || !resolvedApiClient) {
        return;
      }
      if (snapshotFetchInFlight) {
        snapshotRefreshQueued = true;
        return;
      }
      snapshotFetchInFlight = true;
      const myEpoch = snapshotFetchEpoch;
      const controller = new AbortController();
      activeSnapshotController = controller;

      void (async () => {
        try {
          const fetched = await resolvedApiClient.getRoomSnapshot(activeRoomId, controller.signal);
          if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
            return;
          }
          applyAuthoritativeSnapshot(fetched, false);
        } catch (error) {
          if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
            return;
          }
          const authReason = authLossReasonFromError(error);
          if (authReason !== null) {
            handleAuthorizationLoss(
              authReason,
              null,
              error instanceof Error ? error.message : "Room authorization lost",
            );
            return;
          }
        } finally {
          if (activeSnapshotController === controller) {
            activeSnapshotController = null;
          }
          if (myEpoch === snapshotFetchEpoch) {
            snapshotFetchInFlight = false;
            if (active && !stoppedByAuth && snapshotRefreshQueued) {
              snapshotRefreshQueued = false;
              refreshSnapshotFromEvent();
            }
          }
        }
      })();
    }

    function schedulePollingFallback(errorMessage: string | null): void {
      if (!active || stoppedByAuth || !resolvedApiClient) {
        return;
      }
      clearTimers();
      closeSubscription();
      setState((current) => ({
        ...current,
        roomId,
        principalId,
        status: "polling",
        transportMode: "polling",
        error: errorMessage,
      }));
      pollTimer = setTimeout(() => {
        pollTimer = null;
        void executePollTick();
      }, effectivePollingIntervalMs);
    }

    async function executePollTick(): Promise<void> {
      if (!active || stoppedByAuth || !resolvedApiClient) {
        return;
      }
      abortSnapshotFetch();
      const myEpoch = snapshotFetchEpoch;
      const controller = new AbortController();
      activeSnapshotController = controller;

      try {
        const polled = await resolvedApiClient.getRoomSnapshot(activeRoomId, controller.signal);
        if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
          return;
        }
        applyAuthoritativeSnapshot(polled, true);
        openStream(appliedWatermark, true);
      } catch (error) {
        if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
          return;
        }
        const authReason = authLossReasonFromError(error);
        if (authReason !== null) {
          handleAuthorizationLoss(
            authReason,
            null,
            error instanceof Error ? error.message : "Room authorization lost",
          );
          return;
        }
        schedulePollingFallback(
          error instanceof Error ? error.message : "Room snapshot polling failed",
        );
      } finally {
        if (activeSnapshotController === controller) {
          activeSnapshotController = null;
        }
      }
    }

    async function handleResetRecovery(
      reason: Exclude<RoomStreamResetReason, "authorization_changed">,
    ): Promise<void> {
      if (!active || stoppedByAuth) {
        return;
      }
      clearTimers();
      closeSubscription();
      abortSnapshotFetch();

      if (!resolvedApiClient) {
        setState((current) => ({
          ...current,
          roomId,
          principalId,
          status: "error",
          transportMode: "stopped",
          events: NO_EVENTS,
          lastResetReason: reason,
          error: `Room stream reset (${reason}) requires snapshot recovery`,
        }));
        return;
      }

      const myEpoch = snapshotFetchEpoch;
      const controller = new AbortController();
      activeSnapshotController = controller;

      setState((current) => ({
        ...current,
        roomId,
        principalId,
        status: "connecting",
        transportMode: "sse",
        events: NO_EVENTS,
        lastResetReason: reason,
        error: null,
      }));

      try {
        const freshSnapshot = await resolvedApiClient.getRoomSnapshot(
          activeRoomId,
          controller.signal,
        );
        if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
          return;
        }
        applyAuthoritativeSnapshot(freshSnapshot, true);
        reconnectAttempt = 0;
        openStream(appliedWatermark, false);
      } catch (error) {
        if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
          return;
        }
        const authReason = authLossReasonFromError(error);
        if (authReason !== null) {
          handleAuthorizationLoss(
            authReason,
            reason,
            error instanceof Error ? error.message : "Room authorization lost",
          );
          return;
        }
        schedulePollingFallback(
          error instanceof Error
            ? error.message
            : "Room stream reset snapshot fetch failed; polling fallback active",
        );
      } finally {
        if (activeSnapshotController === controller) {
          activeSnapshotController = null;
        }
      }
    }

    function handleStreamDisconnect(error: Error | null, fromPollingResume: boolean): void {
      if (!active || stoppedByAuth) {
        return;
      }
      closeSubscription();

      if (error !== null) {
        const authReason = authLossReasonFromError(error);
        if (authReason !== null) {
          handleAuthorizationLoss(authReason, null, error.message);
          return;
        }
      }

      if (!resolvedApiClient) {
        setState((current) => ({
          ...current,
          roomId,
          principalId,
          status: "error",
          transportMode: "stopped",
          events:
            current.roomId === roomId && current.principalId === principalId
              ? current.events
              : seedEvents,
          error: error?.message ?? "Room event stream disconnected",
        }));
        return;
      }

      if (fromPollingResume || reconnectAttempt >= normalizedReconnectDelays.length) {
        schedulePollingFallback(error?.message ?? "Room event stream unavailable");
        return;
      }

      const delayMs = normalizedReconnectDelays[reconnectAttempt] ?? 0;
      reconnectAttempt += 1;
      setState((current) => ({
        ...current,
        roomId,
        principalId,
        status: "connecting",
        transportMode: "sse",
        error: error?.message ?? null,
      }));
      clearTimers();
      reconnectTimer = setTimeout(() => {
        reconnectTimer = null;
        if (active && !stoppedByAuth) {
          lastObservedSeq = appliedWatermark;
          openStream(appliedWatermark, false);
        }
      }, delayMs);
    }

    function openStream(cursor: number | null, fromPollingResume: boolean): void {
      if (!active || stoppedByAuth) {
        return;
      }
      closeSubscription();
      let opened = false;
      const subscriptionOptions = cursor !== null ? { lastEventId: cursor } : undefined;

      try {
        activeSubscription = resolvedTransport.subscribe(
          activeRoomId,
          {
            onOpen() {
              if (!active || stoppedByAuth) {
                return;
              }
              opened = true;
              reconnectAttempt = 0;
              setState((current) => ({
                ...current,
                roomId: activeRoomId,
                principalId,
                status: "open",
                transportMode: "sse",
                events:
                  current.roomId === activeRoomId && current.principalId === principalId
                    ? current.events
                    : seedEvents,
                error: null,
              }));
            },
            onHeartbeat(heartbeat) {
              if (!active || stoppedByAuth || heartbeat.room_id !== activeRoomId) {
                return;
              }
              setState((current) => ({
                ...current,
                roomId: activeRoomId,
                principalId,
                lastHeartbeatAt: heartbeat.at,
              }));
            },
            onEvent(event) {
              if (!active || stoppedByAuth || event.room_id !== activeRoomId) {
                return;
              }

              if (resolvedApiClient) {
                if (event.room_seq <= appliedWatermark || event.room_seq <= lastObservedSeq) {
                  return;
                }
                if (event.room_seq > lastObservedSeq + 1) {
                  void handleResetRecovery("sequence_gap");
                  return;
                }
                lastObservedSeq = event.room_seq;
              }

              setState((current) => {
                const currentEvents =
                  current.roomId === activeRoomId && current.principalId === principalId
                    ? current.events
                    : seedEvents;
                const nextEvents = mergeRoomEvent(
                  currentEvents,
                  event,
                  resolvedApiClient ? appliedWatermark : 0,
                );
                return {
                  ...current,
                  roomId: activeRoomId,
                  principalId,
                  status: "open",
                  transportMode: "sse",
                  events: nextEvents,
                  error: null,
                };
              });

              if (resolvedApiClient) {
                refreshSnapshotFromEvent();
              }
            },
            onReset(reset) {
              if (!active || stoppedByAuth) {
                return;
              }
              if (reset.reason === "authorization_changed") {
                handleAuthorizationLoss(
                  "authorization_changed",
                  "authorization_changed",
                  "Room authorization changed.",
                );
                return;
              }
              void handleResetRecovery(reset.reason);
            },
            onClose() {
              if (!active || stoppedByAuth) {
                return;
              }
              if (!resolvedApiClient) {
                return;
              }
              handleStreamDisconnect(null, fromPollingResume && !opened);
            },
            onError(error) {
              if (!active || stoppedByAuth) {
                return;
              }
              handleStreamDisconnect(error, fromPollingResume && !opened);
            },
          },
          subscriptionOptions,
        );
      } catch (error) {
        const failure =
          error instanceof Error ? error : new Error("Room stream subscription failed");
        handleStreamDisconnect(failure, fromPollingResume);
      }
    }

    if (streamOnlyMode) {
      openStream(null, false);
    } else if (seedSnapshot !== null) {
      openStream(appliedWatermark, false);
    } else {
      const controller = new AbortController();
      const myEpoch = snapshotFetchEpoch;
      activeSnapshotController = controller;

      void (async () => {
        try {
          const initial = await resolvedApiClient!.getRoomSnapshot(
            activeRoomId,
            controller.signal,
          );
          if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
            return;
          }
          applyAuthoritativeSnapshot(initial, true);
          openStream(appliedWatermark, false);
        } catch (error) {
          if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
            return;
          }
          const authReason = authLossReasonFromError(error);
          if (authReason !== null) {
            handleAuthorizationLoss(
              authReason,
              null,
              error instanceof Error ? error.message : "Room authorization lost",
            );
            return;
          }
          schedulePollingFallback(
            error instanceof Error ? error.message : "Initial room snapshot fetch failed",
          );
        } finally {
          if (activeSnapshotController === controller) {
            activeSnapshotController = null;
          }
        }
      })();
    }

    return () => {
      active = false;
      clearTimers();
      closeSubscription();
      abortSnapshotFetch();
      if (activeRoomsController) {
        activeRoomsController.abort();
        activeRoomsController = null;
      }
    };
  }, [
    apiClient,
    effectivePollingIntervalMs,
    principalId,
    reconnectDelaysKey,
    roomId,
    scopedInitialEvents,
    transport,
  ]);

  if (state.roomId !== roomId || state.principalId !== principalId) {
    const principalChanged = state.principalId !== principalId;
    return initialState(
      roomId,
      principalId,
      principalChanged ? NO_EVENTS : scopedInitialEvents,
      principalChanged ? null : scopedInitialRoomSnapshot,
    );
  }
  return state;
}
