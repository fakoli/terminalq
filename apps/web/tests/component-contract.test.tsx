// @vitest-environment jsdom

import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import {
  createApiClient,
  type ContributionCreatedPayload,
  type RoomEvent,
  type RoomList,
  type RoomStreamHandlers,
  type RoomStreamTransport,
  type RoomSummary,
} from "../src/api/client";
import { useRoomStream } from "../src/hooks/useRoomStream";

const roomFixture = {
  room_id: "room_night_wire",
  title: "Night Wire",
  profile: "night_wire",
  revision: 7,
  role: "owner",
  participant_count: 3,
  contribution_count: 12,
  last_selected: true,
  updated_at: "2026-12-24T12:00:00Z",
} satisfies RoomSummary;

const eventFixture = {
  event_id: "evt_contribution_13",
  room_id: roomFixture.room_id,
  room_seq: 13,
  event_type: "contribution.created",
  entity_id: "contribution_13",
  entity_revision: 1,
  cause: { kind: "submission", actor_principal_id: "prn_owner", request_id: "req_demo_13" },
  occurred_at: "2026-12-24T12:00:01Z",
  payload: {
    contribution_id: "contribution_13",
    order: 13,
    author: {
      principal_id: "prn_wire",
      kind: "bot",
      display_name: "Desk Wire",
      handle: "@wire",
    },
    contribution_kind: "dispatch",
    title: "Synthetic dispatch",
    summary: "Fixture-backed dispatch",
    status: "filed",
  },
} satisfies RoomEvent;

const incompleteContributionPayload = {
  contribution_id: "contribution_incomplete",
  summary: "Missing required event fields",
};
// @ts-expect-error contribution.created payloads require order, author, kind, title and status
const rejectedContributionPayload: ContributionCreatedPayload = incompleteContributionPayload;
void rejectedContributionPayload;

const server = setupServer(
  http.get("http://terminalq.test/api/v1/rooms", () =>
    HttpResponse.json<RoomList>({ rooms: [roomFixture] }),
  ),
);

beforeAll(() => server.listen());
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

interface RoomListProps {
  readonly rooms: readonly RoomSummary[];
}

function RoomListView({ rooms }: RoomListProps) {
  return (
    <ul aria-label="Rooms">
      {rooms.map((room) => (
        <li key={room.room_id}>
          {room.title} · {room.participant_count} participants
        </li>
      ))}
    </ul>
  );
}

interface StreamProbeProps {
  readonly roomId: string;
  readonly transport: RoomStreamTransport;
  readonly onRender?: (value: string) => void;
}

function StreamProbe({ roomId, transport, onRender }: StreamProbeProps) {
  const stream = useRoomStream({ roomId, transport });
  const value = `${stream.status}:${stream.events.at(-1)?.event_type ?? "none"}`;
  onRender?.(`${roomId}:${value}`);
  return <output>{value}</output>;
}

describe("typed component contracts", () => {
  it("renders typed API fixtures through props instead of component-owned transport", async () => {
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });
    const fixtureResponse = await client.listRooms();

    render(<RoomListView rooms={fixtureResponse.rooms} />);

    expect(screen.getByRole("list", { name: "Rooms" }).textContent).toContain(
      "Night Wire · 3 participants",
    );
  });

  it("keeps subscription setup and cleanup inside the room hook", async () => {
    const close = vi.fn();
    const transport: RoomStreamTransport = {
      subscribe(roomId, handlers) {
        expect(roomId).toBe(roomFixture.room_id);
        queueMicrotask(() => {
          handlers.onOpen();
          handlers.onEvent(eventFixture);
        });
        return { close };
      },
    };

    const view = render(<StreamProbe roomId={roomFixture.room_id} transport={transport} />);

    await waitFor(() => {
      expect(screen.getByText("open:contribution.created")).toBeTruthy();
    });
    view.unmount();
    expect(close).toHaveBeenCalledOnce();
  });

  it("never exposes the previous room's events while switching rooms", async () => {
    const handlers = new Map<string, RoomStreamHandlers>();
    const transport: RoomStreamTransport = {
      subscribe(roomId, roomHandlers) {
        handlers.set(roomId, roomHandlers);
        return { close: vi.fn() };
      },
    };
    const renders: string[] = [];
    const onRender = (value: string) => renders.push(value);
    const nextRoomId = "room_general";
    const view = render(
      <StreamProbe roomId={roomFixture.room_id} transport={transport} onRender={onRender} />,
    );

    await waitFor(() => expect(handlers.has(roomFixture.room_id)).toBe(true));
    act(() => {
      const roomHandlers = handlers.get(roomFixture.room_id);
      if (!roomHandlers) {
        throw new Error("fixture room subscription missing");
      }
      roomHandlers.onOpen();
      roomHandlers.onEvent(eventFixture);
    });
    await waitFor(() => expect(screen.getByText("open:contribution.created")).toBeTruthy());

    const switchRender = renders.length;
    view.rerender(<StreamProbe roomId={nextRoomId} transport={transport} onRender={onRender} />);

    expect(renders.slice(switchRender)).not.toContain(`${nextRoomId}:open:contribution.created`);
    expect(screen.getByText("connecting:none")).toBeTruthy();
    await waitFor(() => expect(handlers.has(nextRoomId)).toBe(true));
  });
});
