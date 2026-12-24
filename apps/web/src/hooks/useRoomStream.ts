import { useEffect, useRef, useState } from "react";

import type { RoomEvent, RoomStreamTransport } from "../api/client";

export type RoomStreamStatus = "idle" | "connecting" | "open" | "error";

export interface RoomStreamState {
  readonly status: RoomStreamStatus;
  readonly events: readonly RoomEvent[];
  readonly error: string | null;
}

export interface UseRoomStreamOptions {
  readonly roomId: string | null;
  readonly transport: RoomStreamTransport;
  readonly initialEvents?: readonly RoomEvent[];
}

const NO_EVENTS: readonly RoomEvent[] = [];
const IDLE_STATE: RoomStreamState = { status: "idle", events: NO_EVENTS, error: null };

interface ScopedRoomStreamState extends RoomStreamState {
  readonly roomId: string | null;
}

interface InitialEventSnapshot {
  readonly roomId: string | null;
  readonly fingerprint: string;
  readonly events: readonly RoomEvent[];
}

function roomEvents(roomId: string | null, events: readonly RoomEvent[]): readonly RoomEvent[] {
  return roomId === null ? NO_EVENTS : events.filter((event) => event.room_id === roomId);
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
  initialEvents: readonly RoomEvent[],
): InitialEventSnapshot {
  const scopedEvents = roomEvents(roomId, initialEvents);
  const fingerprint = JSON.stringify(canonicalJsonValue(scopedEvents));
  if (current?.roomId === roomId && current.fingerprint === fingerprint) {
    return current;
  }
  return { roomId, fingerprint, events: scopedEvents };
}

function initialState(roomId: string | null, initialEvents: readonly RoomEvent[]): ScopedRoomStreamState {
  return {
    roomId,
    status: roomId === null ? "idle" : "connecting",
    events: initialEvents,
    error: null,
  };
}

export function useRoomStream({
  roomId,
  transport,
  initialEvents = NO_EVENTS,
}: UseRoomStreamOptions): RoomStreamState {
  const initialSnapshotRef = useRef<InitialEventSnapshot | null>(null);
  initialSnapshotRef.current = stableInitialEventSnapshot(
    initialSnapshotRef.current,
    roomId,
    initialEvents,
  );
  const scopedInitialEvents = initialSnapshotRef.current.events;
  const [state, setState] = useState<ScopedRoomStreamState>(() =>
    initialState(roomId, scopedInitialEvents),
  );

  useEffect(() => {
    if (roomId === null) {
      setState({ ...IDLE_STATE, roomId, events: scopedInitialEvents });
      return;
    }

    let active = true;
    let close: (() => void) | undefined;
    setState(initialState(roomId, scopedInitialEvents));

    try {
      const subscription = transport.subscribe(roomId, {
        onOpen() {
          if (active) {
            setState((current) => ({
              roomId,
              status: "open",
              events: current.roomId === roomId ? current.events : scopedInitialEvents,
              error: null,
            }));
          }
        },
        onEvent(event) {
          if (!active || event.room_id !== roomId) {
            return;
          }

          setState((current) => {
            const currentEvents = current.roomId === roomId ? current.events : scopedInitialEvents;
            if (currentEvents.some(({ event_id }) => event_id === event.event_id)) {
              return { ...current, roomId, status: "open", events: currentEvents, error: null };
            }
            return {
              roomId,
              status: "open",
              events: [...currentEvents, event],
              error: null,
            };
          });
        },
        onError(error) {
          if (active) {
            setState((current) => ({
              roomId,
              status: "error",
              events: current.roomId === roomId ? current.events : scopedInitialEvents,
              error: error.message,
            }));
          }
        },
      });
      close = () => subscription.close();
    } catch (error) {
      const message = error instanceof Error ? error.message : "Room stream subscription failed";
      setState({ ...initialState(roomId, scopedInitialEvents), status: "error", error: message });
    }

    return () => {
      active = false;
      close?.();
    };
  }, [roomId, scopedInitialEvents, transport]);

  if (state.roomId !== roomId) {
    return initialState(roomId, scopedInitialEvents);
  }
  return state;
}
