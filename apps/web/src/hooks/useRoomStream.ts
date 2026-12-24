import { useEffect, useState } from "react";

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
  const [state, setState] = useState<ScopedRoomStreamState>(() => initialState(roomId, initialEvents));

  useEffect(() => {
    if (roomId === null) {
      setState({ ...IDLE_STATE, roomId, events: initialEvents });
      return;
    }

    let active = true;
    let close: (() => void) | undefined;
    setState(initialState(roomId, initialEvents));

    try {
      const subscription = transport.subscribe(roomId, {
        onOpen() {
          if (active) {
            setState((current) => ({
              roomId,
              status: "open",
              events: current.roomId === roomId ? current.events : initialEvents,
              error: null,
            }));
          }
        },
        onEvent(event) {
          if (!active) {
            return;
          }

          setState((current) => {
            const currentEvents = current.roomId === roomId ? current.events : initialEvents;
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
              events: current.roomId === roomId ? current.events : initialEvents,
              error: error.message,
            }));
          }
        },
      });
      close = () => subscription.close();
    } catch (error) {
      const message = error instanceof Error ? error.message : "Room stream subscription failed";
      setState({ ...initialState(roomId, initialEvents), status: "error", error: message });
    }

    return () => {
      active = false;
      close?.();
    };
  }, [initialEvents, roomId, transport]);

  if (state.roomId !== roomId) {
    return initialState(roomId, initialEvents);
  }
  return state;
}
