import { useEffect, useState } from "react";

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

async function get(path: string, signal: AbortSignal): Promise<Response> {
  return fetch(path, {
    method: "GET",
    credentials: "same-origin",
    headers: { Accept: "application/json" },
    signal,
  });
}

async function restoreLastRoom(signal: AbortSignal): Promise<LastRoomState> {
  try {
    const preferencesResponse = await get(PREFERENCES_PATH, signal);
    if (preferencesResponse.status === 401 || preferencesResponse.status === 403) {
      return safeState("unauthorized", UNAUTHORIZED_NOTICE);
    }
    if (!preferencesResponse.ok) {
      return safeState("error", ERROR_NOTICE);
    }

    const rawPreferences = await readBoundedResponseText(preferencesResponse);
    const preferences: unknown = JSON.parse(rawPreferences);
    if (!hasPreferenceShape(preferences)) {
      return safeState("error", ERROR_NOTICE);
    }

    if (
      preferences.last_selected_status === "none" &&
      preferences.last_selected_room_id === null &&
      preferences.unavailable_notice === null
    ) {
      return { status: "empty", roomId: null, snapshot: null, notice: null };
    }

    if (preferences.last_selected_status === "unavailable") {
      const unavailableRoomId = preferences.last_selected_room_id;
      const notice = preferences.unavailable_notice;
      if (!isIdentifier(unavailableRoomId)) {
        return safeState("unavailable", UNAVAILABLE_NOTICE);
      }
      if (typeof notice !== "string" || notice.length === 0) {
        return safeState("error", ERROR_NOTICE);
      }
      return safeState("unavailable", notice);
    }

    const roomId = preferences.last_selected_room_id;
    if (
      preferences.last_selected_status !== "available" ||
      !isIdentifier(roomId) ||
      preferences.unavailable_notice !== null
    ) {
      return safeState("error", ERROR_NOTICE);
    }

    const snapshotResponse = await get(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/snapshot`,
      signal,
    );
    if (snapshotResponse.status === 401) {
      return safeState("unauthorized", UNAUTHORIZED_NOTICE);
    }
    if (snapshotResponse.status === 403 || snapshotResponse.status === 404) {
      return safeState("unavailable", UNAVAILABLE_NOTICE);
    }
    if (!snapshotResponse.ok) {
      return safeState("error", ERROR_NOTICE);
    }

    let parsedSnapshot: ApiRoomSnapshot;
    try {
      const rawSnapshot = await readBoundedResponseText(snapshotResponse);
      parsedSnapshot = parseNightWireSnapshotText(rawSnapshot, roomId);
    } catch {
      return safeState("unavailable", UNAVAILABLE_NOTICE);
    }

    return {
      status: "ready",
      roomId,
      snapshot: parsedSnapshot as unknown as RoomSnapshot,
      notice: null,
    };
  } catch {
    return safeState("error", ERROR_NOTICE);
  }
}

export function useLastRoom(): LastRoomState {
  const [state, setState] = useState<LastRoomState>(LOADING);

  useEffect(() => {
    const controller = new AbortController();
    let active = true;

    void restoreLastRoom(controller.signal).then((nextState) => {
      if (active) {
        setState(nextState);
      }
    });

    return () => {
      active = false;
      controller.abort();
    };
  }, []);

  return state;
}
