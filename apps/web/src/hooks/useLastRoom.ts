import { useEffect, useRef, useState } from "react";

import type { FetchImplementation } from "../api/client";
import {
  parseNightWireSnapshotText,
  readBoundedResponseText,
  type RoomSnapshot as ApiRoomSnapshot,
} from "../nightwire/api";

const PREFERENCES_PATH = "/api/v1/preferences";
const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const UTC_TIMESTAMP_PATTERN = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/;
const UNAVAILABLE_NOTICE = "The saved room is no longer available.";
const UNAUTHORIZED_NOTICE = "Sign in to reopen your saved room.";
const ERROR_NOTICE = "The saved room could not be restored.";
const PREFERENCE_KEYS = new Set([
  "principal_id",
  "last_selected_room_id",
  "last_selected_status",
  "unavailable_notice",
  "revision",
  "updated_at",
]);

type JsonObject = Record<string, unknown>;

export interface RoomSnapshot extends JsonObject {
  room: JsonObject & {
    room_id: string;
    title: string;
    profile: string;
    owner_principal_id: string;
    revision: number;
    created_at: string;
  };
  mode: string;
  synthetic: boolean;
  revision: number;
  watermark: JsonObject & { event_seq: number; captured_at: string };
  participants: JsonObject[];
  contributions: Array<JsonObject & { room_id: string }>;
  artifacts: Array<JsonObject & { artifact_id: string; room_id: string; kind: string }>;
  evidence: Array<JsonObject & { evidence_id: string; room_id: string }>;
  counts: JsonObject;
  generated_at: string;
  filing?: JsonObject;
  starters?: JsonObject[];
}

export type LastRoomAuthorizationLossReason = "unauthorized" | "forbidden";

export interface UseLastRoomOptions {
  readonly principalId?: string | null;
  readonly fetchImplementation?: FetchImplementation;
  readonly onAuthorizationLost?: (reason: LastRoomAuthorizationLossReason) => void;
  readonly onResolvedPrincipal?: (principalId: string | null) => void;
}

export type LastRoomState =
  | { status: "loading"; roomId: null; snapshot: null; notice: null }
  | { status: "ready"; roomId: string; snapshot: RoomSnapshot; notice: null }
  | { status: "empty"; roomId: null; snapshot: null; notice: null }
  | { status: "unavailable"; roomId: null; snapshot: null; notice: string }
  | { status: "unauthorized"; roomId: null; snapshot: null; notice: string }
  | { status: "error"; roomId: null; snapshot: null; notice: string };

const LOADING: LastRoomState = {
  status: "loading",
  roomId: null,
  snapshot: null,
  notice: null,
};

function safeState(
  status: "unavailable" | "unauthorized" | "error",
  notice: string,
): LastRoomState {
  return { status, roomId: null, snapshot: null, notice };
}

function isObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasOnlyKeys(value: JsonObject, allowed: ReadonlySet<string>): boolean {
  const keys = Object.keys(value);
  return keys.length === allowed.size && keys.every((key) => allowed.has(key));
}

function isIdentifier(value: unknown): value is string {
  return typeof value === "string" && IDENTIFIER_PATTERN.test(value);
}

function isTimestamp(value: unknown): value is string {
  return (
    typeof value === "string" &&
    UTC_TIMESTAMP_PATTERN.test(value) &&
    Number.isFinite(Date.parse(value))
  );
}

function isInteger(value: unknown, minimum: number): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= minimum;
}

function hasPreferenceShape(value: unknown): value is JsonObject {
  if (!isObject(value)) {
    return false;
  }
  return (
    hasOnlyKeys(value, PREFERENCE_KEYS) &&
    isIdentifier(value.principal_id) &&
    (value.last_selected_status === "available" ||
      value.last_selected_status === "unavailable" ||
      value.last_selected_status === "none") &&
    isInteger(value.revision, 0) &&
    isTimestamp(value.updated_at)
  );
}

async function get(
  path: string,
  signal: AbortSignal,
  fetchImpl: FetchImplementation,
): Promise<Response> {
  return fetchImpl(path, {
    method: "GET",
    credentials: "same-origin",
    cache: "no-store",
    headers: { Accept: "application/json" },
    signal,
  });
}

interface RestoreLastRoomResult {
  readonly state: LastRoomState;
  readonly authLossReason: LastRoomAuthorizationLossReason | null;
  readonly resolvedPrincipalId: string | null;
}

async function restoreLastRoom(
  signal: AbortSignal,
  fetchImpl: FetchImplementation,
  expectedPrincipalId?: string,
): Promise<RestoreLastRoomResult> {
  try {
    const preferencesResponse = await get(PREFERENCES_PATH, signal, fetchImpl);
    if (preferencesResponse.status === 401 || preferencesResponse.status === 403) {
      return {
        state: safeState("unauthorized", UNAUTHORIZED_NOTICE),
        authLossReason: preferencesResponse.status === 401 ? "unauthorized" : "forbidden",
        resolvedPrincipalId: null,
      };
    }
    if (!preferencesResponse.ok) {
      return {
        state: safeState("error", ERROR_NOTICE),
        authLossReason: null,
        resolvedPrincipalId: null,
      };
    }

    const rawPreferences = await readBoundedResponseText(preferencesResponse);
    const preferences: unknown = JSON.parse(rawPreferences);
    if (!hasPreferenceShape(preferences)) {
      return {
        state: safeState("error", ERROR_NOTICE),
        authLossReason: null,
        resolvedPrincipalId: null,
      };
    }

    if (
      expectedPrincipalId !== undefined &&
      preferences.principal_id !== expectedPrincipalId
    ) {
      return {
        state: safeState("unauthorized", UNAUTHORIZED_NOTICE),
        authLossReason: "forbidden",
        resolvedPrincipalId: null,
      };
    }

    const resolvedPrincipalId = preferences.principal_id as string;

    if (
      preferences.last_selected_status === "none" &&
      preferences.last_selected_room_id === null &&
      preferences.unavailable_notice === null
    ) {
      return {
        state: { status: "empty", roomId: null, snapshot: null, notice: null },
        authLossReason: null,
        resolvedPrincipalId,
      };
    }

    if (preferences.last_selected_status === "unavailable") {
      const unavailableRoomId = preferences.last_selected_room_id;
      const notice = preferences.unavailable_notice;
      if (!isIdentifier(unavailableRoomId)) {
        return {
          state: safeState("unavailable", UNAVAILABLE_NOTICE),
          authLossReason: null,
          resolvedPrincipalId,
        };
      }
      if (typeof notice !== "string" || notice.length === 0) {
        return {
          state: safeState("error", ERROR_NOTICE),
          authLossReason: null,
          resolvedPrincipalId,
        };
      }
      return {
        state: safeState("unavailable", notice),
        authLossReason: null,
        resolvedPrincipalId,
      };
    }

    const roomId = preferences.last_selected_room_id;
    if (
      preferences.last_selected_status !== "available" ||
      !isIdentifier(roomId) ||
      preferences.unavailable_notice !== null
    ) {
      return {
        state: safeState("error", ERROR_NOTICE),
        authLossReason: null,
        resolvedPrincipalId,
      };
    }

    const snapshotResponse = await get(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/snapshot`,
      signal,
      fetchImpl,
    );
    if (snapshotResponse.status === 401 || snapshotResponse.status === 403) {
      return {
        state: safeState("unauthorized", UNAUTHORIZED_NOTICE),
        authLossReason: snapshotResponse.status === 401 ? "unauthorized" : "forbidden",
        resolvedPrincipalId: null,
      };
    }
    if (snapshotResponse.status === 404) {
      return {
        state: safeState("unavailable", UNAVAILABLE_NOTICE),
        authLossReason: null,
        resolvedPrincipalId,
      };
    }
    if (!snapshotResponse.ok) {
      return {
        state: safeState("error", ERROR_NOTICE),
        authLossReason: null,
        resolvedPrincipalId,
      };
    }

    let parsedSnapshot: ApiRoomSnapshot;
    try {
      const rawSnapshot = await readBoundedResponseText(snapshotResponse);
      parsedSnapshot = parseNightWireSnapshotText(rawSnapshot, roomId);
    } catch {
      return {
        state: safeState("error", ERROR_NOTICE),
        authLossReason: null,
        resolvedPrincipalId,
      };
    }

    return {
      state: {
        status: "ready",
        roomId,
        snapshot: parsedSnapshot as unknown as RoomSnapshot,
        notice: null,
      },
      authLossReason: null,
      resolvedPrincipalId,
    };
  } catch {
    return {
      state: safeState("error", ERROR_NOTICE),
      authLossReason: null,
      resolvedPrincipalId: null,
    };
  }
}

export function useLastRoom(options: UseLastRoomOptions = {}): LastRoomState {
  const { principalId, fetchImplementation, onAuthorizationLost, onResolvedPrincipal } = options;
  const onAuthorizationLostRef = useRef(onAuthorizationLost);
  onAuthorizationLostRef.current = onAuthorizationLost;
  const onResolvedPrincipalRef = useRef(onResolvedPrincipal);
  onResolvedPrincipalRef.current = onResolvedPrincipal;

  const [state, setState] = useState<LastRoomState>(() =>
    principalId === null ? safeState("unauthorized", UNAUTHORIZED_NOTICE) : LOADING,
  );
  const [scopedPrincipalId, setScopedPrincipalId] = useState<string | null | undefined>(
    principalId,
  );

  // Immediately drop any previous principal's roomId/snapshot before committing a principal change.
  let effectiveState = state;
  if (scopedPrincipalId !== principalId) {
    const nextScopedState =
      principalId === null ? safeState("unauthorized", UNAUTHORIZED_NOTICE) : LOADING;
    setScopedPrincipalId(principalId);
    setState(nextScopedState);
    effectiveState = nextScopedState;
  }

  useEffect(() => {
    if (principalId === null) {
      onResolvedPrincipalRef.current?.(null);
      return;
    }

    const controller = new AbortController();
    let active = true;
    const fetchImpl: FetchImplementation =
      fetchImplementation ?? ((input, init) => fetch(input, init));

    setState(LOADING);

    void restoreLastRoom(controller.signal, fetchImpl, principalId).then((result) => {
      if (!active || controller.signal.aborted) {
        return;
      }
      onResolvedPrincipalRef.current?.(result.resolvedPrincipalId);
      setState(result.state);
      if (result.authLossReason !== null) {
        onAuthorizationLostRef.current?.(result.authLossReason);
      }
    });

    return () => {
      active = false;
      controller.abort();
    };
  }, [principalId, fetchImplementation]);

  return effectiveState;
}
