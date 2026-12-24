import { useEffect, useState } from "react";

const PREFERENCES_PATH = "/api/v1/preferences";
const ROOM_ID_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const UNAVAILABLE_NOTICE = "The saved room is no longer available.";
const UNAUTHORIZED_NOTICE = "Sign in to reopen your saved room.";
const ERROR_NOTICE = "The saved room could not be restored.";

type JsonObject = Record<string, unknown>;

export interface RoomSnapshot extends JsonObject {
  room: JsonObject & { room_id: string };
  contributions: JsonObject[];
  artifacts: JsonObject[];
  evidence: JsonObject[];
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

function isSnapshot(value: unknown, roomId: string): value is RoomSnapshot {
  return (
    isObject(value) &&
    isObject(value.room) &&
    value.room.room_id === roomId &&
    Array.isArray(value.contributions) &&
    Array.isArray(value.artifacts) &&
    Array.isArray(value.evidence)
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

    const preferences: unknown = await preferencesResponse.json();
    if (!isObject(preferences)) {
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
      const notice = preferences.unavailable_notice;
      if (typeof notice !== "string" || notice.length === 0) {
        return safeState("error", ERROR_NOTICE);
      }
      return safeState("unavailable", notice);
    }

    const roomId = preferences.last_selected_room_id;
    if (
      preferences.last_selected_status !== "available" ||
      typeof roomId !== "string" ||
      !ROOM_ID_PATTERN.test(roomId) ||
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

    const snapshot: unknown = await snapshotResponse.json();
    if (!isSnapshot(snapshot, roomId)) {
      return safeState("error", ERROR_NOTICE);
    }
    return { status: "ready", roomId, snapshot, notice: null };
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
