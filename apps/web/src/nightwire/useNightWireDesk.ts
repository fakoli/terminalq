import { useCallback, useEffect, useRef, useState } from "react";

import { ApiResponseError, createApiClient } from "../api/client";
import { createFetchRoomStreamTransport } from "../api/sse";
import {
  DEFAULT_NIGHT_WIRE_API_BASE_URL,
  DEFAULT_POLLING_INTERVAL_MS,
  DEFAULT_RECONNECT_DELAYS_MS,
  buildNightWireGetInit,
  buildNightWireMandatePatchInit,
  buildNightWireMandateUrl,
  buildNightWireSessionUrl,
  buildNightWireSnapshotUrl,
  buildNightWireSubmissionInit,
  buildNightWireSubmissionUrl,
  convergeNightWireSnapshot,
  deduplicateRoomSnapshot,
  isMandateConflictProblemError,
  isValidNightWireSnapshot,
  mergeRoomEvent,
  parseNightWireMandateUpdateResultText,
  parseNightWireProblemResponse,
  parseNightWireSessionText,
  parseNightWireSnapshotText,
  parseNightWireSubmissionResultText,
  readBoundedResponseText,
  selectBriefingVersions,
  selectCurrentArtifact,
  selectNightWireDeskAgents,
  type BookArtifact,
  type BriefingArtifact,
  type FetchImplementation,
  type Identifier,
  type LedgerArtifact,
  type MandateArtifact,
  type MandateUpdateRequest,
  type MandateUpdateResult,
  type NightWireProblemError,
  type Participant,
  type RoomEvent,
  type RoomList,
  type RoomSnapshot,
  type RoomStreamResetReason,
  type RoomStreamSubscription,
  type RoomStreamTransport,
  type Session,
  type SubmissionRequest,
  type SubmissionResult,
  type Timestamp,
  type VerdictArtifact,
} from "./api";

export type NightWireDeskStatus =
  | "idle"
  | "loading"
  | "ready"
  | "unauthorized"
  | "unavailable"
  | "error";

export type NightWireStreamStatus =
  | "idle"
  | "connecting"
  | "open"
  | "polling"
  | "unauthorized"
  | "error";

export type NightWireTransportMode = "idle" | "sse" | "polling" | "stopped";

export type NightWireAuthorizationLossReason =
  | "authorization_changed"
  | "unauthorized"
  | "forbidden"
  | "not_found"
  | "identity_changed";

export interface UseNightWireDeskOptions {
  readonly roomId: string | null;
  readonly principalId?: Identifier | null;
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly streamTransport?: RoomStreamTransport;
  readonly initialSnapshot?: RoomSnapshot | null;
  readonly initialSession?: Session | null;
  readonly loadSession?: boolean;
  readonly pollingIntervalMs?: number;
  readonly reconnectDelaysMs?: readonly number[];
  readonly onRoomsRefreshed?: (rooms: RoomList) => void;
  readonly onAuthorizationLost?: (reason: NightWireAuthorizationLossReason) => void;
}

export interface NightWireDeskState {
  readonly status: NightWireDeskStatus;
  readonly streamStatus: NightWireStreamStatus;
  readonly transportMode: NightWireTransportMode;
  readonly session: Session | null;
  readonly snapshot: RoomSnapshot | null;
  readonly watermark: number | null;
  readonly revision: number | null;
  readonly events: readonly RoomEvent[];
  readonly deskAgents: readonly Participant[];
  readonly currentBriefing: BriefingArtifact | null;
  readonly briefingVersions: readonly BriefingArtifact[];
  readonly currentMandate: MandateArtifact | null;
  readonly currentBook: BookArtifact | null;
  readonly currentLedger: LedgerArtifact | null;
  readonly currentVerdict: VerdictArtifact | null;
  readonly lastHeartbeatAt: Timestamp | null;
  readonly lastResetReason: RoomStreamResetReason | null;
  readonly authorizationLost: boolean;
  readonly availableRooms: RoomList | null;
  readonly isSubmitting: boolean;
  readonly isUpdatingMandate: boolean;
  readonly isRebriefing: boolean;
  readonly lastSubmissionResult: SubmissionResult | null;
  readonly lastMandateResult: MandateUpdateResult | null;
  readonly error: string | null;
  readonly sessionError: NightWireProblemError | ApiResponseError | Error | null;
  readonly submissionProblem: NightWireProblemError | ApiResponseError | Error | null;
  readonly mandateProblem: NightWireProblemError | ApiResponseError | Error | null;
  readonly refresh: () => Promise<RoomSnapshot | null>;
  readonly submitPrompt: (request: SubmissionRequest) => Promise<SubmissionResult>;
  readonly updateMandate: (update: MandateUpdateRequest) => Promise<MandateUpdateResult>;
  readonly clearSubmissionProblem: () => void;
  readonly clearMandateProblem: () => void;
}

const NO_EVENTS: readonly RoomEvent[] = [];
const NO_AGENTS: readonly Participant[] = [];
const NO_BRIEFINGS: readonly BriefingArtifact[] = [];

interface InternalNightWireState {
  readonly roomId: string | null;
  readonly principalId: Identifier | null | undefined;
  readonly status: NightWireDeskStatus;
  readonly streamStatus: NightWireStreamStatus;
  readonly transportMode: NightWireTransportMode;
  readonly session: Session | null;
  readonly snapshot: RoomSnapshot | null;
  readonly watermark: number | null;
  readonly revision: number | null;
  readonly events: readonly RoomEvent[];
  readonly lastHeartbeatAt: Timestamp | null;
  readonly lastResetReason: RoomStreamResetReason | null;
  readonly authorizationLost: boolean;
  readonly availableRooms: RoomList | null;
  readonly isSubmitting: boolean;
  readonly isUpdatingMandate: boolean;
  readonly isRebriefing: boolean;
  readonly lastSubmissionResult: SubmissionResult | null;
  readonly lastMandateResult: MandateUpdateResult | null;
  readonly error: string | null;
  readonly sessionError: NightWireProblemError | ApiResponseError | Error | null;
  readonly submissionProblem: NightWireProblemError | ApiResponseError | Error | null;
  readonly mandateProblem: NightWireProblemError | ApiResponseError | Error | null;
}

interface PendingRebriefState {
  readonly mandateId: Identifier | null;
  readonly mandateRevision: number;
  readonly briefingId: Identifier | null;
  readonly priorBriefingId: Identifier | null;
  readonly priorBriefingVersion: number;
  readonly excludedBriefingIds: readonly Identifier[];
  readonly eventSeq: number;
  readonly requiresBriefingPublication: boolean;
}

interface PrincipalTracker {
  readonly principalId: Identifier | null | undefined;
  readonly transitionCount: number;
  readonly suppressSeedForRoomId: string | null;
}

function scopedSeedSnapshot(
  roomId: string | null,
  principalId: Identifier | null | undefined,
  snapshot: RoomSnapshot | null | undefined,
): RoomSnapshot | null {
  if (roomId === null || principalId === null || !snapshot) {
    return null;
  }
  if (!isValidNightWireSnapshot(snapshot, roomId)) {
    return null;
  }
  return deduplicateRoomSnapshot(snapshot);
}

function createInitialState(
  roomId: string | null,
  principalId: Identifier | null | undefined,
  session: Session | null,
  seedSnapshot: RoomSnapshot | null,
): InternalNightWireState {
  if (principalId === null) {
    return {
      roomId,
      principalId,
      status: "unauthorized",
      streamStatus: "unauthorized",
      transportMode: "stopped",
      session: null,
      snapshot: null,
      watermark: null,
      revision: null,
      events: NO_EVENTS,
      lastHeartbeatAt: null,
      lastResetReason: null,
      authorizationLost: true,
      availableRooms: null,
      isSubmitting: false,
      isUpdatingMandate: false,
      isRebriefing: false,
      lastSubmissionResult: null,
      lastMandateResult: null,
      error: null,
      sessionError: null,
      submissionProblem: null,
      mandateProblem: null,
    };
  }
  if (roomId === null) {
    return {
      roomId: null,
      principalId,
      status: "idle",
      streamStatus: "idle",
      transportMode: "idle",
      session,
      snapshot: null,
      watermark: null,
      revision: null,
      events: NO_EVENTS,
      lastHeartbeatAt: null,
      lastResetReason: null,
      authorizationLost: false,
      availableRooms: null,
      isSubmitting: false,
      isUpdatingMandate: false,
      isRebriefing: false,
      lastSubmissionResult: null,
      lastMandateResult: null,
      error: null,
      sessionError: null,
      submissionProblem: null,
      mandateProblem: null,
    };
  }
  return {
    roomId,
    principalId,
    status: seedSnapshot ? "ready" : "loading",
    streamStatus: "connecting",
    transportMode: "sse",
    session,
    snapshot: seedSnapshot,
    watermark: seedSnapshot ? seedSnapshot.watermark.event_seq : null,
    revision: seedSnapshot ? seedSnapshot.revision : null,
    events: NO_EVENTS,
    lastHeartbeatAt: null,
    lastResetReason: null,
    authorizationLost: false,
    availableRooms: null,
    isSubmitting: false,
    isUpdatingMandate: false,
    isRebriefing: false,
    lastSubmissionResult: null,
    lastMandateResult: null,
    error: null,
    sessionError: null,
    submissionProblem: null,
    mandateProblem: null,
  };
}

function authLossReasonFromError(error: unknown): NightWireAuthorizationLossReason | null {
  if (!(error instanceof ApiResponseError)) {
    return null;
  }
  switch (error.status) {
    case 401:
      return "unauthorized";
    case 403:
      return "forbidden";
    case 404:
      return "not_found";
    default:
      return null;
  }
}

function errorToFailure(error: unknown, fallbackMessage: string): Error {
  return error instanceof Error ? error : new Error(fallbackMessage);
}

function isAbortError(error: unknown, signal?: AbortSignal): boolean {
  if (signal?.aborted) {
    return true;
  }
  return error instanceof DOMException && error.name === "AbortError";
}

function hasMandateEventConverged(
  snapshot: RoomSnapshot,
  pending: PendingRebriefState,
): boolean {
  if (snapshot.watermark.event_seq < pending.eventSeq) {
    return false;
  }
  if (pending.mandateId !== null) {
    const mandatePresent = snapshot.artifacts.some(
      (artifact) =>
        artifact.kind === "mandate" &&
        artifact.artifact_id === pending.mandateId &&
        artifact.revision >= pending.mandateRevision,
    );
    if (!mandatePresent) {
      return false;
    }
  }
  if (pending.briefingId !== null) {
    const target = snapshot.artifacts.find(
      (artifact): artifact is BriefingArtifact =>
        artifact.kind === "briefing" && artifact.artifact_id === pending.briefingId,
    );
    if (!target) {
      return false;
    }
    if (target.status === "current") {
      return true;
    }
    return snapshot.artifacts.some(
      (artifact) =>
        artifact.kind === "briefing" &&
        artifact.status === "current" &&
        (artifact.version > target.version || artifact.supersedes === target.artifact_id),
    );
  }
  if (pending.requiresBriefingPublication) {
    return snapshot.artifacts.some((artifact) => {
      if (
        artifact.kind !== "briefing" ||
        artifact.status !== "current" ||
        pending.excludedBriefingIds.includes(artifact.artifact_id)
      ) {
        return false;
      }
      if (pending.priorBriefingId === null) {
        return true;
      }
      return (
        artifact.artifact_id !== pending.priorBriefingId &&
        (artifact.version > pending.priorBriefingVersion ||
          artifact.supersedes === pending.priorBriefingId)
      );
    });
  }
  return true;
}

/**
 * Owns authenticated Night Wire REST (`snapshot`, `submissions`, `PATCH /mandate`,
 * optional `session`) and fetch-based SSE transport with monotonic watermark/revision
 * convergence and automatic polling fallback.
 */
export function useNightWireDesk({
  roomId,
  principalId,
  baseUrl = DEFAULT_NIGHT_WIRE_API_BASE_URL,
  fetchImplementation,
  streamTransport,
  initialSnapshot = null,
  initialSession = null,
  loadSession = false,
  pollingIntervalMs = DEFAULT_POLLING_INTERVAL_MS,
  reconnectDelaysMs = DEFAULT_RECONNECT_DELAYS_MS,
  onRoomsRefreshed,
  onAuthorizationLost,
}: UseNightWireDeskOptions): NightWireDeskState {
  const [principalTracker, setPrincipalTracker] = useState<PrincipalTracker>(() => ({
    principalId,
    transitionCount: 0,
    suppressSeedForRoomId: null,
  }));

  let currentPrincipalTracker = principalTracker;
  if (principalTracker.principalId !== principalId) {
    const departedAuthenticated = typeof principalTracker.principalId === "string";
    currentPrincipalTracker = {
      principalId,
      transitionCount: departedAuthenticated
        ? principalTracker.transitionCount + 1
        : principalTracker.transitionCount,
      suppressSeedForRoomId: departedAuthenticated
        ? roomId
        : principalTracker.suppressSeedForRoomId === roomId
          ? roomId
          : null,
    };
    setPrincipalTracker(currentPrincipalTracker);
  } else if (
    principalTracker.suppressSeedForRoomId !== null &&
    principalTracker.suppressSeedForRoomId !== roomId
  ) {
    currentPrincipalTracker = {
      ...principalTracker,
      suppressSeedForRoomId: null,
    };
    setPrincipalTracker(currentPrincipalTracker);
  }

  const principalTransitionCount = currentPrincipalTracker.transitionCount;
  const suppressInitialSeed =
    currentPrincipalTracker.suppressSeedForRoomId !== null &&
    currentPrincipalTracker.suppressSeedForRoomId === roomId;

  const seedSnapshot = suppressInitialSeed
    ? null
    : scopedSeedSnapshot(roomId, principalId, initialSnapshot);
  const seedSnapshotRef = useRef<RoomSnapshot | null>(seedSnapshot);
  seedSnapshotRef.current = seedSnapshot;

  const initialSessionRef = useRef<Session | null>(suppressInitialSeed ? null : initialSession);
  initialSessionRef.current = suppressInitialSeed ? null : initialSession;

  const onRoomsRefreshedRef = useRef(onRoomsRefreshed);
  onRoomsRefreshedRef.current = onRoomsRefreshed;
  const onAuthorizationLostRef = useRef(onAuthorizationLost);
  onAuthorizationLostRef.current = onAuthorizationLost;

  const notifiedTransitionCountRef = useRef(0);
  const reconnectDelaysKey = reconnectDelaysMs.join(",");
  const effectivePollingIntervalMs =
    Number.isFinite(pollingIntervalMs) && pollingIntervalMs > 0
      ? pollingIntervalMs
      : DEFAULT_POLLING_INTERVAL_MS;

  const [state, setState] = useState<InternalNightWireState>(() =>
    createInitialState(
      roomId,
      principalId,
      suppressInitialSeed ? null : initialSession,
      seedSnapshot,
    ),
  );

  // Live per-effect controller references for imperative actions (refresh, submitPrompt, updateMandate).
  const activeScopeRef = useRef<{
    readonly roomId: string | null;
    readonly principalId: Identifier | null | undefined;
    readonly epoch: number;
    readonly isActive: () => boolean;
    readonly fetchSnapshotNow: () => Promise<RoomSnapshot | null>;
    readonly beginRebrief: (params: {
      readonly mandateId: Identifier | null;
      readonly mandateRevision: number;
      readonly briefingId: Identifier | null;
      readonly eventSeq: number;
      readonly requiresBriefingPublication: boolean;
    }) => boolean;
    readonly hasPendingRebrief: () => boolean;
    readonly scheduleRebriefRetry: () => void;
    readonly applyAuthLoss: (
      reason: NightWireAuthorizationLossReason,
      resetReason: RoomStreamResetReason | null,
      message: string,
    ) => void;
    readonly getFetch: () => FetchImplementation;
    readonly baseUrl: string;
    readonly activeMutationControllers: Set<AbortController>;
    submissionInFlightCount: number;
    latestSubmissionAttemptSeq: number;
    mandateInFlightCount: number;
    latestMandateAttemptSeq: number;
  }>({
    roomId: null,
    principalId: undefined,
    epoch: 0,
    isActive: () => false,
    fetchSnapshotNow: async () => null,
    beginRebrief: () => false,
    hasPendingRebrief: () => false,
    scheduleRebriefRetry: () => undefined,
    applyAuthLoss: () => undefined,
    getFetch: () => globalThis.fetch.bind(globalThis),
    baseUrl,
    activeMutationControllers: new Set(),
    submissionInFlightCount: 0,
    latestSubmissionAttemptSeq: 0,
    mandateInFlightCount: 0,
    latestMandateAttemptSeq: 0,
  });

  useEffect(() => {
    if (
      principalTransitionCount > 0 &&
      notifiedTransitionCountRef.current < principalTransitionCount
    ) {
      notifiedTransitionCountRef.current = principalTransitionCount;
      onAuthorizationLostRef.current?.("identity_changed");
    }

    const nextEpoch = activeScopeRef.current.epoch + 1;
    const mutationControllers = new Set<AbortController>();
    const resolvedFetch: FetchImplementation =
      fetchImplementation ?? globalThis.fetch.bind(globalThis);

    if (principalId === null) {
      activeScopeRef.current = {
        roomId,
        principalId,
        epoch: nextEpoch,
        isActive: () => false,
        fetchSnapshotNow: async () => null,
        beginRebrief: () => false,
        hasPendingRebrief: () => false,
        scheduleRebriefRetry: () => undefined,
        applyAuthLoss: () => undefined,
        getFetch: () => resolvedFetch,
        baseUrl,
        activeMutationControllers: mutationControllers,
        submissionInFlightCount: 0,
        latestSubmissionAttemptSeq: 0,
        mandateInFlightCount: 0,
        latestMandateAttemptSeq: 0,
      };
      setState(createInitialState(roomId, principalId, null, null));
      return;
    }

    if (roomId === null) {
      activeScopeRef.current = {
        roomId: null,
        principalId,
        epoch: nextEpoch,
        isActive: () => false,
        fetchSnapshotNow: async () => null,
        beginRebrief: () => false,
        hasPendingRebrief: () => false,
        scheduleRebriefRetry: () => undefined,
        applyAuthLoss: () => undefined,
        getFetch: () => resolvedFetch,
        baseUrl,
        activeMutationControllers: mutationControllers,
        submissionInFlightCount: 0,
        latestSubmissionAttemptSeq: 0,
        mandateInFlightCount: 0,
        latestMandateAttemptSeq: 0,
      };
      setState(createInitialState(null, principalId, initialSessionRef.current, null));
      return;
    }

    const activeRoomId = roomId;
    const initialRoomSnapshot = suppressInitialSeed ? null : seedSnapshotRef.current;
    const discoveryClient = createApiClient({
      baseUrl,
      fetchImplementation: resolvedFetch,
    });
    const resolvedTransport: RoomStreamTransport =
      streamTransport ??
      createFetchRoomStreamTransport({
        baseUrl,
        fetchImplementation: resolvedFetch,
      });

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
    let activeSessionController: AbortController | null = null;
    let activeRoomsController: AbortController | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let pollTimer: ReturnType<typeof setTimeout> | null = null;
    let refreshRetryTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectAttempt = 0;
    let currentSnapshot: RoomSnapshot | null = initialRoomSnapshot;
    let appliedWatermark = initialRoomSnapshot ? initialRoomSnapshot.watermark.event_seq : 0;
    let lastObservedSeq = appliedWatermark;
    let snapshotFetchInFlight = false;
    let snapshotRefreshQueued = false;
    let snapshotFetchEpoch = 0;
    let pendingRebrief: PendingRebriefState | null = null;

    setState(
      createInitialState(
        activeRoomId,
        principalId,
        initialSessionRef.current,
        initialRoomSnapshot,
      ),
    );

    function clearRefreshRetryTimer(): void {
      if (refreshRetryTimer !== null) {
        clearTimeout(refreshRetryTimer);
        refreshRetryTimer = null;
      }
    }

    function clearTimers(): void {
      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      if (pollTimer !== null) {
        clearTimeout(pollTimer);
        pollTimer = null;
      }
      clearRefreshRetryTimer();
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
      clearRefreshRetryTimer();
      const controller = activeSnapshotController;
      activeSnapshotController = null;
      if (controller) {
        controller.abort();
      }
    }

    function abortScopedRequests(): void {
      if (activeSessionController) {
        activeSessionController.abort();
        activeSessionController = null;
      }
      for (const controller of mutationControllers) {
        controller.abort();
      }
      mutationControllers.clear();
    }

    function beginRebriefState(params: {
      readonly mandateId: Identifier | null;
      readonly mandateRevision: number;
      readonly briefingId: Identifier | null;
      readonly eventSeq: number;
      readonly requiresBriefingPublication: boolean;
    }): boolean {
      const currentBriefing = currentSnapshot
        ? selectCurrentArtifact(currentSnapshot.artifacts, "briefing")
        : null;
      const currentMandate = currentSnapshot
        ? selectCurrentArtifact(currentSnapshot.artifacts, "mandate")
        : null;

      if (pendingRebrief !== null) {
        if (params.mandateRevision < pendingRebrief.mandateRevision) {
          return false;
        }
        if (params.mandateRevision === pendingRebrief.mandateRevision) {
          if (
            params.mandateId !== null &&
            pendingRebrief.mandateId !== null &&
            params.mandateId !== pendingRebrief.mandateId
          ) {
            return false;
          }
          pendingRebrief = {
            mandateId: pendingRebrief.mandateId ?? params.mandateId,
            mandateRevision: pendingRebrief.mandateRevision,
            briefingId: params.briefingId ?? pendingRebrief.briefingId,
            priorBriefingId: pendingRebrief.priorBriefingId,
            priorBriefingVersion: pendingRebrief.priorBriefingVersion,
            excludedBriefingIds: pendingRebrief.excludedBriefingIds,
            eventSeq: Math.max(pendingRebrief.eventSeq, params.eventSeq),
            requiresBriefingPublication:
              params.requiresBriefingPublication || pendingRebrief.requiresBriefingPublication,
          };
          return true;
        }
        // Strictly newer mandate revision replaces revision-bound fields atomically,
        // advances the baseline briefing if a newer briefing is already present, and
        // excludes any previously targeted briefing ID from satisfying the newer revision.
        const nextPriorBriefingId =
          currentBriefing !== null && currentBriefing.version > pendingRebrief.priorBriefingVersion
            ? currentBriefing.artifact_id
            : pendingRebrief.priorBriefingId;
        const nextPriorBriefingVersion =
          currentBriefing !== null && currentBriefing.version > pendingRebrief.priorBriefingVersion
            ? currentBriefing.version
            : pendingRebrief.priorBriefingVersion;
        const nextExcludedBriefingIds =
          pendingRebrief.briefingId !== null &&
          pendingRebrief.briefingId !== params.briefingId &&
          !pendingRebrief.excludedBriefingIds.includes(pendingRebrief.briefingId)
            ? [...pendingRebrief.excludedBriefingIds, pendingRebrief.briefingId]
            : pendingRebrief.excludedBriefingIds;
        pendingRebrief = {
          mandateId: params.mandateId,
          mandateRevision: params.mandateRevision,
          briefingId: params.briefingId,
          priorBriefingId: nextPriorBriefingId,
          priorBriefingVersion: nextPriorBriefingVersion,
          excludedBriefingIds: nextExcludedBriefingIds,
          eventSeq: Math.max(pendingRebrief.eventSeq, params.eventSeq),
          requiresBriefingPublication: params.requiresBriefingPublication,
        };
        return true;
      }

      if (currentMandate !== null && params.mandateRevision < currentMandate.revision) {
        return false;
      }

      const candidate: PendingRebriefState = {
        mandateId: params.mandateId,
        mandateRevision: params.mandateRevision,
        briefingId: params.briefingId,
        priorBriefingId: currentBriefing?.artifact_id ?? null,
        priorBriefingVersion: currentBriefing?.version ?? 0,
        excludedBriefingIds: [],
        eventSeq: params.eventSeq,
        requiresBriefingPublication: params.requiresBriefingPublication,
      };

      if (
        currentSnapshot !== null &&
        currentMandate !== null &&
        params.mandateRevision === currentMandate.revision &&
        hasMandateEventConverged(currentSnapshot, candidate)
      ) {
        return false;
      }

      pendingRebrief = candidate;
      return true;
    }

    function schedulePendingRebriefRetry(): void {
      if (!active || stoppedByAuth || pendingRebrief === null || refreshRetryTimer !== null) {
        return;
      }
      refreshRetryTimer = setTimeout(() => {
        refreshRetryTimer = null;
        if (active && !stoppedByAuth && pendingRebrief !== null) {
          refreshSnapshotFromEvent();
        }
      }, effectivePollingIntervalMs);
    }

    function handleAuthorizationLoss(
      reason: NightWireAuthorizationLossReason,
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
      abortScopedRequests();
      currentSnapshot = null;
      appliedWatermark = 0;
      lastObservedSeq = 0;
      pendingRebrief = null;

      setState({
        roomId: activeRoomId,
        principalId,
        status: reason === "not_found" ? "unavailable" : "unauthorized",
        streamStatus: "unauthorized",
        transportMode: "stopped",
        session: null,
        snapshot: null,
        watermark: null,
        revision: null,
        events: NO_EVENTS,
        lastHeartbeatAt: null,
        lastResetReason: resetReason,
        authorizationLost: true,
        availableRooms: null,
        isSubmitting: false,
        isUpdatingMandate: false,
        isRebriefing: false,
        lastSubmissionResult: null,
        lastMandateResult: null,
        error: errorMessage,
        sessionError: null,
        submissionProblem: null,
        mandateProblem: null,
      });

      onAuthorizationLostRef.current?.(reason);

      const roomsController = new AbortController();
      activeRoomsController = roomsController;
      void discoveryClient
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

    function applyAuthoritativeSnapshot(
      incoming: RoomSnapshot,
      clearEvents: boolean,
    ): RoomSnapshot | null {
      const result = convergeNightWireSnapshot(currentSnapshot, incoming);
      if (!result.applied) {
        if (clearEvents) {
          lastObservedSeq = appliedWatermark;
          setState((current) => ({
            ...current,
            roomId: activeRoomId,
            principalId,
            events: NO_EVENTS,
          }));
        }
        return null;
      }

      currentSnapshot = result.snapshot;
      appliedWatermark = result.snapshot.watermark.event_seq;
      if (clearEvents || lastObservedSeq < appliedWatermark) {
        lastObservedSeq = appliedWatermark;
      }

      if (pendingRebrief !== null && hasMandateEventConverged(result.snapshot, pendingRebrief)) {
        pendingRebrief = null;
      }

      if (appliedWatermark >= lastObservedSeq && pendingRebrief === null) {
        clearRefreshRetryTimer();
      }

      const rebriefStillPending = pendingRebrief !== null;
      setState((current) => {
        const sameScope = current.roomId === activeRoomId && current.principalId === principalId;
        const baseEvents = sameScope ? current.events : NO_EVENTS;
        const nextEvents = clearEvents
          ? NO_EVENTS
          : baseEvents.filter((event) => event.room_seq > appliedWatermark);
        return {
          ...current,
          roomId: activeRoomId,
          principalId,
          status: "ready",
          snapshot: result.snapshot,
          watermark: appliedWatermark,
          revision: result.snapshot.revision,
          events: nextEvents,
          isRebriefing: rebriefStillPending,
          error: null,
        };
      });

      return result.snapshot;
    }

    async function fetchSnapshotRequest(signal: AbortSignal): Promise<RoomSnapshot> {
      const response = await resolvedFetch(
        buildNightWireSnapshotUrl(activeRoomId, baseUrl),
        buildNightWireGetInit(signal),
      );
      if (!response.ok) {
        throw await parseNightWireProblemResponse(response);
      }
      const raw = await readBoundedResponseText(response);
      return parseNightWireSnapshotText(raw, activeRoomId);
    }

    function schedulePollingFallback(errorMessage: string | null): void {
      if (!active || stoppedByAuth) {
        return;
      }
      clearTimers();
      closeSubscription();
      abortSnapshotFetch();
      setState((current) => ({
        ...current,
        roomId: activeRoomId,
        principalId,
        status: currentSnapshot ? "ready" : "error",
        streamStatus: "polling",
        transportMode: "polling",
        error: errorMessage,
      }));
      pollTimer = setTimeout(() => {
        pollTimer = null;
        void fetchAuthoritativeSnapshotAndOpenStream({
          resetReason: null,
          fromPollingResume: true,
          resetReconnectAttempt: false,
          fallbackMessage: "Night Wire snapshot polling failed",
        });
      }, effectivePollingIntervalMs);
    }

    async function fetchAuthoritativeSnapshotAndOpenStream(options: {
      readonly resetReason: Exclude<RoomStreamResetReason, "authorization_changed"> | null;
      readonly fromPollingResume: boolean;
      readonly resetReconnectAttempt: boolean;
      readonly fallbackMessage: string;
    }): Promise<void> {
      if (!active || stoppedByAuth) {
        return;
      }
      abortSnapshotFetch();
      const myEpoch = snapshotFetchEpoch;
      const controller = new AbortController();
      activeSnapshotController = controller;

      try {
        const freshSnapshot = await fetchSnapshotRequest(controller.signal);
        if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
          return;
        }
        applyAuthoritativeSnapshot(freshSnapshot, true);
        if (options.resetReconnectAttempt) {
          reconnectAttempt = 0;
        }
        openStream(appliedWatermark, options.fromPollingResume);
        if (pendingRebrief !== null) {
          schedulePendingRebriefRetry();
        }
      } catch (error) {
        if (!active || stoppedByAuth || myEpoch !== snapshotFetchEpoch) {
          return;
        }
        const authReason = authLossReasonFromError(error);
        if (authReason !== null) {
          handleAuthorizationLoss(
            authReason,
            options.resetReason,
            error instanceof Error ? error.message : "Room authorization lost",
          );
          return;
        }
        schedulePollingFallback(error instanceof Error ? error.message : options.fallbackMessage);
      } finally {
        if (activeSnapshotController === controller) {
          activeSnapshotController = null;
        }
      }
    }

    function refreshSnapshotFromEvent(): void {
      if (!active || stoppedByAuth) {
        return;
      }
      clearRefreshRetryTimer();
      if (snapshotFetchInFlight) {
        snapshotRefreshQueued = true;
        return;
      }
      snapshotFetchInFlight = true;
      const myEpoch = snapshotFetchEpoch;
      const controller = new AbortController();
      activeSnapshotController = controller;

      void (async () => {
        let shouldFallbackToPolling = false;
        let fallbackErrorMessage: string | null = null;
        try {
          const fetched = await fetchSnapshotRequest(controller.signal);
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
          shouldFallbackToPolling = true;
          fallbackErrorMessage =
            error instanceof Error ? error.message : "Night Wire snapshot refresh failed";
        } finally {
          if (activeSnapshotController === controller) {
            activeSnapshotController = null;
          }
          if (myEpoch === snapshotFetchEpoch) {
            snapshotFetchInFlight = false;
            if (active && !stoppedByAuth) {
              if (shouldFallbackToPolling) {
                snapshotRefreshQueued = false;
                schedulePollingFallback(fallbackErrorMessage);
              } else if (snapshotRefreshQueued) {
                snapshotRefreshQueued = false;
                refreshSnapshotFromEvent();
              } else if (appliedWatermark < lastObservedSeq || pendingRebrief !== null) {
                refreshRetryTimer = setTimeout(() => {
                  refreshRetryTimer = null;
                  if (
                    active &&
                    !stoppedByAuth &&
                    (appliedWatermark < lastObservedSeq || pendingRebrief !== null)
                  ) {
                    refreshSnapshotFromEvent();
                  }
                }, effectivePollingIntervalMs);
              }
            }
          }
        }
      })();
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

      setState((current) => ({
        ...current,
        roomId: activeRoomId,
        principalId,
        streamStatus: "connecting",
        transportMode: "sse",
        events: NO_EVENTS,
        lastResetReason: reason,
        error: null,
      }));

      await fetchAuthoritativeSnapshotAndOpenStream({
        resetReason: reason,
        fromPollingResume: false,
        resetReconnectAttempt: true,
        fallbackMessage: "Night Wire stream reset snapshot fetch failed; polling fallback active",
      });
    }

    function handleStreamDisconnect(error: Error | null, fromPollingResume: boolean): void {
      if (!active || stoppedByAuth) {
        return;
      }
      closeSubscription();
      abortSnapshotFetch();

      if (error !== null) {
        const authReason = authLossReasonFromError(error);
        if (authReason !== null) {
          handleAuthorizationLoss(authReason, null, error.message);
          return;
        }
      }

      if (fromPollingResume || reconnectAttempt >= normalizedReconnectDelays.length) {
        schedulePollingFallback(error?.message ?? "Night Wire event stream unavailable");
        return;
      }

      const delayMs = normalizedReconnectDelays[reconnectAttempt] ?? 0;
      reconnectAttempt += 1;
      setState((current) => ({
        ...current,
        roomId: activeRoomId,
        principalId,
        streamStatus: "connecting",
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
      let receivedHealthyFrame = false;
      const subscriptionOptions = cursor !== null ? { lastEventId: cursor } : undefined;

      try {
        activeSubscription = resolvedTransport.subscribe(
          activeRoomId,
          {
            onOpen() {
              if (!active || stoppedByAuth) {
                return;
              }
              setState((current) => ({
                ...current,
                roomId: activeRoomId,
                principalId,
                streamStatus: "open",
                transportMode: "sse",
                error: null,
              }));
            },
            onHeartbeat(heartbeat) {
              if (!active || stoppedByAuth || heartbeat.room_id !== activeRoomId) {
                return;
              }
              receivedHealthyFrame = true;
              reconnectAttempt = 0;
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
              receivedHealthyFrame = true;
              reconnectAttempt = 0;

              if (event.room_seq <= appliedWatermark || event.room_seq <= lastObservedSeq) {
                return;
              }
              if (event.room_seq > lastObservedSeq + 1) {
                void handleResetRecovery("sequence_gap");
                return;
              }
              lastObservedSeq = event.room_seq;

              if (event.event_type === "mandate.updated") {
                beginRebriefState({
                  mandateId: event.payload.artifact_id,
                  mandateRevision: event.payload.revision,
                  briefingId: event.payload.briefing_artifact_id ?? null,
                  eventSeq: event.room_seq,
                  requiresBriefingPublication: event.payload.rebrief_status === "queued",
                });
              } else if (
                event.event_type === "artifact.published" &&
                event.payload.artifact_kind === "briefing" &&
                pendingRebrief !== null &&
                pendingRebrief.briefingId === null &&
                event.payload.status === "current" &&
                event.payload.artifact_id !== pendingRebrief.priorBriefingId &&
                !pendingRebrief.excludedBriefingIds.includes(event.payload.artifact_id) &&
                (event.payload.version === undefined ||
                  event.payload.version === null ||
                  event.payload.version > pendingRebrief.priorBriefingVersion)
              ) {
                pendingRebrief = {
                  ...pendingRebrief,
                  briefingId: event.payload.artifact_id,
                  eventSeq: Math.max(pendingRebrief.eventSeq, event.room_seq),
                };
              }

              const rebriefActive = pendingRebrief !== null;
              setState((current) => {
                const currentEvents =
                  current.roomId === activeRoomId && current.principalId === principalId
                    ? current.events
                    : NO_EVENTS;
                const nextEvents = mergeRoomEvent(currentEvents, event, appliedWatermark);
                return {
                  ...current,
                  roomId: activeRoomId,
                  principalId,
                  streamStatus: "open",
                  transportMode: "sse",
                  events: nextEvents,
                  isRebriefing: rebriefActive,
                  error: null,
                };
              });

              refreshSnapshotFromEvent();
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
              handleStreamDisconnect(null, fromPollingResume && !receivedHealthyFrame);
            },
            onError(error) {
              if (!active || stoppedByAuth) {
                return;
              }
              handleStreamDisconnect(error, fromPollingResume && !receivedHealthyFrame);
            },
          },
          subscriptionOptions,
        );
      } catch (error) {
        const failure = errorToFailure(error, "Night Wire stream subscription failed");
        handleStreamDisconnect(failure, fromPollingResume);
      }
    }

    async function fetchSnapshotImperative(): Promise<RoomSnapshot | null> {
      if (!active || stoppedByAuth) {
        return null;
      }
      const controller = new AbortController();
      mutationControllers.add(controller);
      try {
        const fetched = await fetchSnapshotRequest(controller.signal);
        if (!active || stoppedByAuth) {
          return null;
        }
        applyAuthoritativeSnapshot(fetched, false);
        return currentSnapshot;
      } catch (error) {
        if (!active || stoppedByAuth || isAbortError(error, controller.signal)) {
          return null;
        }
        const authReason = authLossReasonFromError(error);
        if (authReason !== null) {
          handleAuthorizationLoss(
            authReason,
            null,
            error instanceof Error ? error.message : "Room authorization lost",
          );
          return null;
        }
        throw error;
      } finally {
        mutationControllers.delete(controller);
      }
    }

    activeScopeRef.current = {
      roomId: activeRoomId,
      principalId,
      epoch: nextEpoch,
      isActive: () => active && !stoppedByAuth,
      fetchSnapshotNow: fetchSnapshotImperative,
      beginRebrief(params) {
        if (!active || stoppedByAuth) {
          return false;
        }
        const started = beginRebriefState(params);
        if (started) {
          setState((current) => ({
            ...current,
            isRebriefing: true,
          }));
        }
        return started;
      },
      hasPendingRebrief: () => pendingRebrief !== null,
      scheduleRebriefRetry: schedulePendingRebriefRetry,
      applyAuthLoss: handleAuthorizationLoss,
      getFetch: () => resolvedFetch,
      baseUrl,
      activeMutationControllers: mutationControllers,
      submissionInFlightCount: 0,
      latestSubmissionAttemptSeq: 0,
      mandateInFlightCount: 0,
      latestMandateAttemptSeq: 0,
    };

    if (loadSession && initialSessionRef.current === null) {
      const sessionController = new AbortController();
      activeSessionController = sessionController;
      void (async () => {
        try {
          const response = await resolvedFetch(
            buildNightWireSessionUrl(baseUrl),
            buildNightWireGetInit(sessionController.signal),
          );
          if (!active || stoppedByAuth || activeSessionController !== sessionController) {
            return;
          }
          if (!response.ok) {
            const problem = await parseNightWireProblemResponse(response);
            if (!active || stoppedByAuth || activeSessionController !== sessionController) {
              return;
            }
            const authReason = authLossReasonFromError(problem);
            if (authReason !== null) {
              handleAuthorizationLoss(authReason, null, problem.message);
            } else {
              setState((current) => ({
                ...current,
                sessionError: problem,
              }));
            }
            return;
          }
          const raw = await readBoundedResponseText(response);
          const session = parseNightWireSessionText(raw);
          if (!active || stoppedByAuth || activeSessionController !== sessionController) {
            return;
          }
          if (
            typeof principalId === "string" &&
            session.principal.principal_id !== principalId
          ) {
            handleAuthorizationLoss(
              "identity_changed",
              null,
              "Authenticated session principal does not match the active desk scope.",
            );
            return;
          }
          setState((current) => ({
            ...current,
            session,
            sessionError: null,
          }));
        } catch (error) {
          if (!active || stoppedByAuth || isAbortError(error, sessionController.signal)) {
            return;
          }
          const failure = errorToFailure(error, "Night Wire session load failed");
          const authReason = authLossReasonFromError(failure);
          if (authReason !== null) {
            handleAuthorizationLoss(authReason, null, failure.message);
          } else {
            setState((current) => ({
              ...current,
              sessionError: failure,
            }));
          }
        } finally {
          if (activeSessionController === sessionController) {
            activeSessionController = null;
          }
        }
      })();
    }

    if (initialRoomSnapshot !== null) {
      openStream(appliedWatermark, false);
    } else {
      void fetchAuthoritativeSnapshotAndOpenStream({
        resetReason: null,
        fromPollingResume: false,
        resetReconnectAttempt: false,
        fallbackMessage: "Initial Night Wire snapshot fetch failed",
      });
    }

    return () => {
      active = false;
      clearTimers();
      closeSubscription();
      abortSnapshotFetch();
      abortScopedRequests();
      if (activeRoomsController) {
        activeRoomsController.abort();
        activeRoomsController = null;
      }
    };
  }, [
    baseUrl,
    effectivePollingIntervalMs,
    fetchImplementation,
    loadSession,
    principalId,
    principalTransitionCount,
    reconnectDelaysKey,
    roomId,
    streamTransport,
    suppressInitialSeed,
  ]);

  const refresh = useCallback(async (): Promise<RoomSnapshot | null> => {
    const scope = activeScopeRef.current;
    if (!scope.isActive()) {
      return null;
    }
    return scope.fetchSnapshotNow();
  }, []);

  const submitPrompt = useCallback(
    async (request: SubmissionRequest): Promise<SubmissionResult> => {
      const scope = activeScopeRef.current;
      if (!scope.isActive() || scope.roomId === null) {
        throw new Error("Night Wire room is not active");
      }
      const targetRoomId = scope.roomId;
      const myEpoch = scope.epoch;
      scope.submissionInFlightCount += 1;
      scope.latestSubmissionAttemptSeq += 1;
      const myAttempt = scope.latestSubmissionAttemptSeq;

      const controller = new AbortController();
      scope.activeMutationControllers.add(controller);

      setState((current) => ({
        ...current,
        isSubmitting: true,
        submissionProblem: null,
      }));

      try {
        const response = await scope.getFetch()(
          buildNightWireSubmissionUrl(targetRoomId, scope.baseUrl),
          buildNightWireSubmissionInit(request, controller.signal),
        );
        if (!response.ok) {
          throw await parseNightWireProblemResponse(response);
        }
        const raw = await readBoundedResponseText(response);
        const result = parseNightWireSubmissionResultText(raw, targetRoomId);

        if (activeScopeRef.current.epoch === myEpoch && scope.isActive()) {
          const isLatest = myAttempt === scope.latestSubmissionAttemptSeq;
          if (isLatest) {
            setState((current) => ({
              ...current,
              lastSubmissionResult: result,
              submissionProblem: null,
            }));
          }
          if (result.status === "filed") {
            try {
              await scope.fetchSnapshotNow();
            } catch {
              // Authoritative snapshot convergence will continue via SSE or polling.
            }
          }
        }
        return result;
      } catch (error) {
        const failure = errorToFailure(error, "Night Wire submission failed");
        if (activeScopeRef.current.epoch === myEpoch && scope.isActive()) {
          const authReason = authLossReasonFromError(failure);
          if (authReason !== null) {
            scope.applyAuthLoss(authReason, null, failure.message);
          } else if (myAttempt === scope.latestSubmissionAttemptSeq) {
            setState((current) => ({
              ...current,
              submissionProblem: failure,
            }));
          }
        }
        throw failure;
      } finally {
        scope.activeMutationControllers.delete(controller);
        if (activeScopeRef.current.epoch === myEpoch) {
          scope.submissionInFlightCount = Math.max(0, scope.submissionInFlightCount - 1);
          const stillSubmitting = scope.submissionInFlightCount > 0;
          if (scope.isActive()) {
            setState((current) =>
              current.isSubmitting === stillSubmitting
                ? current
                : { ...current, isSubmitting: stillSubmitting },
            );
          }
        }
      }
    },
    [],
  );

  const updateMandate = useCallback(
    async (update: MandateUpdateRequest): Promise<MandateUpdateResult> => {
      const scope = activeScopeRef.current;
      if (!scope.isActive() || scope.roomId === null) {
        throw new Error("Night Wire room is not active");
      }
      const targetRoomId = scope.roomId;
      const myEpoch = scope.epoch;
      scope.mandateInFlightCount += 1;
      scope.latestMandateAttemptSeq += 1;
      const myAttempt = scope.latestMandateAttemptSeq;

      const controller = new AbortController();
      scope.activeMutationControllers.add(controller);

      setState((current) => ({
        ...current,
        isUpdatingMandate: true,
        mandateProblem: null,
      }));

      try {
        const response = await scope.getFetch()(
          buildNightWireMandateUrl(targetRoomId, scope.baseUrl),
          buildNightWireMandatePatchInit(update, controller.signal),
        );
        if (!response.ok) {
          throw await parseNightWireProblemResponse(response);
        }
        const raw = await readBoundedResponseText(response);
        const result = parseNightWireMandateUpdateResultText(raw, targetRoomId);

        if (activeScopeRef.current.epoch === myEpoch && scope.isActive()) {
          const isLatest = myAttempt === scope.latestMandateAttemptSeq;
          if (result.changed) {
            scope.beginRebrief({
              mandateId: result.mandate.artifact_id,
              mandateRevision: result.mandate.revision,
              briefingId: result.briefing_artifact_id ?? null,
              eventSeq: 0,
              requiresBriefingPublication: result.rebrief_status === "queued",
            });
          }

          if (isLatest) {
            setState((current) => ({
              ...current,
              lastMandateResult: result,
              mandateProblem: null,
              isRebriefing: scope.hasPendingRebrief(),
            }));
          }

          if (result.changed) {
            try {
              await scope.fetchSnapshotNow();
            } catch {
              // Follow-up retry timer below recovers failed or incomplete snapshot convergence.
            }
            if (activeScopeRef.current.epoch === myEpoch && scope.isActive() && scope.hasPendingRebrief()) {
              scope.scheduleRebriefRetry();
            }
          }
        }

        return result;
      } catch (error) {
        const failure = errorToFailure(error, "Night Wire mandate update failed");
        if (activeScopeRef.current.epoch === myEpoch && scope.isActive()) {
          const authReason = authLossReasonFromError(failure);
          if (authReason !== null) {
            scope.applyAuthLoss(authReason, null, failure.message);
          } else {
            if (myAttempt === scope.latestMandateAttemptSeq) {
              setState((current) => ({
                ...current,
                mandateProblem: failure,
              }));
            }
            if (isMandateConflictProblemError(failure) && failure.code === "stale_revision") {
              void scope.fetchSnapshotNow().catch(() => undefined);
            }
          }
        }
        throw failure;
      } finally {
        scope.activeMutationControllers.delete(controller);
        if (activeScopeRef.current.epoch === myEpoch) {
          scope.mandateInFlightCount = Math.max(0, scope.mandateInFlightCount - 1);
          const stillUpdating = scope.mandateInFlightCount > 0;
          if (scope.isActive()) {
            setState((current) =>
              current.isUpdatingMandate === stillUpdating
                ? current
                : { ...current, isUpdatingMandate: stillUpdating },
            );
          }
        }
      }
    },
    [],
  );

  const clearSubmissionProblem = useCallback(() => {
    setState((current) =>
      current.submissionProblem === null ? current : { ...current, submissionProblem: null },
    );
  }, []);

  const clearMandateProblem = useCallback(() => {
    setState((current) =>
      current.mandateProblem === null ? current : { ...current, mandateProblem: null },
    );
  }, []);

  const effectiveState =
    state.roomId !== roomId || state.principalId !== principalId
      ? createInitialState(
          roomId,
          principalId,
          typeof state.principalId === "string" && state.principalId !== principalId
            ? null
            : suppressInitialSeed
              ? null
              : initialSession,
          typeof state.principalId === "string" && state.principalId !== principalId
            ? null
            : seedSnapshot,
        )
      : state;

  const snapshot = effectiveState.snapshot;
  const deskAgents = snapshot ? selectNightWireDeskAgents(snapshot.participants) : NO_AGENTS;
  const currentBriefing = snapshot ? selectCurrentArtifact(snapshot.artifacts, "briefing") : null;
  const briefingVersions = snapshot ? selectBriefingVersions(snapshot.artifacts) : NO_BRIEFINGS;
  const currentMandate = snapshot ? selectCurrentArtifact(snapshot.artifacts, "mandate") : null;
  const currentBook = snapshot ? selectCurrentArtifact(snapshot.artifacts, "book") : null;
  const currentLedger = snapshot ? selectCurrentArtifact(snapshot.artifacts, "ledger") : null;
  const currentVerdict = snapshot ? selectCurrentArtifact(snapshot.artifacts, "verdict") : null;

  return {
    status: effectiveState.status,
    streamStatus: effectiveState.streamStatus,
    transportMode: effectiveState.transportMode,
    session: effectiveState.session,
    snapshot,
    watermark: effectiveState.watermark,
    revision: effectiveState.revision,
    events: effectiveState.events,
    deskAgents,
    currentBriefing,
    briefingVersions,
    currentMandate,
    currentBook,
    currentLedger,
    currentVerdict,
    lastHeartbeatAt: effectiveState.lastHeartbeatAt,
    lastResetReason: effectiveState.lastResetReason,
    authorizationLost: effectiveState.authorizationLost,
    availableRooms: effectiveState.availableRooms,
    isSubmitting: effectiveState.isSubmitting,
    isUpdatingMandate: effectiveState.isUpdatingMandate,
    isRebriefing: effectiveState.isRebriefing,
    lastSubmissionResult: effectiveState.lastSubmissionResult,
    lastMandateResult: effectiveState.lastMandateResult,
    error: effectiveState.error,
    sessionError: effectiveState.sessionError,
    submissionProblem: effectiveState.submissionProblem,
    mandateProblem: effectiveState.mandateProblem,
    refresh,
    submitPrompt,
    updateMandate,
    clearSubmissionProblem,
    clearMandateProblem,
  };
}
