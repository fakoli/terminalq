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

export function useRoomStream({
  roomId,
  transport,
  initialEvents = NO_EVENTS,
}: UseRoomStreamOptions): RoomStreamState {
  const [state, setState] = useState<RoomStreamState>(() => ({
    ...IDLE_STATE,
    events: initialEvents,
  }));

  useEffect(() => {
    if (roomId === null) {
      setState({ ...IDLE_STATE, events: initialEvents });
      return;
    }

    let active = true;
    let close: (() => void) | undefined;
    setState({ status: "connecting", events: initialEvents, error: null });

    try {
      const subscription = transport.subscribe(roomId, {
        onOpen() {
          if (active) {
            setState((current) => ({ ...current, status: "open", error: null }));
          }
        },
        onEvent(event) {
          if (!active) {
            return;
          }

          setState((current) => {
            if (current.events.some(({ event_id }) => event_id === event.event_id)) {
              return { ...current, status: "open", error: null };
            }
            return {
              status: "open",
              events: [...current.events, event],
              error: null,
            };
          });
        },
        onError(error) {
          if (active) {
            setState((current) => ({ ...current, status: "error", error: error.message }));
          }
        },
      });
      close = () => subscription.close();
    } catch (error) {
      const message = error instanceof Error ? error.message : "Room stream subscription failed";
      setState({ status: "error", events: initialEvents, error: message });
    }

    return () => {
      active = false;
      close?.();
    };
  }, [initialEvents, roomId, transport]);

  return state;
}
