// @vitest-environment jsdom

import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import {
  ApiPayloadError,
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

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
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
  readonly initialEvents?: readonly RoomEvent[];
  readonly onRender?: (value: string) => void;
}

function StreamProbe({ roomId, transport, initialEvents, onRender }: StreamProbeProps) {
  const stream = useRoomStream({ roomId, transport, initialEvents });
  const eventIds = stream.events.map(({ event_id }) => event_id).join(",") || "none";
  const value = `${stream.status}:${eventIds}`;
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

  it("fails closed with a safe error when a successful room response violates the contract", async () => {
    server.use(
      http.get("http://terminalq.test/api/v1/rooms", () =>
        HttpResponse.json({
          rooms: [{ ...roomFixture, revision: "not-an-integer", leaked_detail: "do-not-report" }],
        }),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    const result = client.listRooms();

    await expect(result).rejects.toBeInstanceOf(ApiPayloadError);
    await expect(result).rejects.toThrow("TerminalQ API returned an invalid response payload");
    await expect(result).rejects.not.toThrow("do-not-report");
  });

  it("bounds untrusted JSON nesting, node count and payload size with typed errors", async () => {
    const room = JSON.stringify(roomFixture);
    const deepObject = `${'{"next":'.repeat(20_000)}null${"}".repeat(20_000)}`;
    const deepArray = `${"[".repeat(20_000)}null${"]".repeat(20_000)}`;
    const wideArray = `[${Array.from({ length: 20_000 }, () => "null").join(",")}]`;
    const oversizedString = JSON.stringify("x".repeat(1_100_000));
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    for (const untrustedValue of [deepObject, deepArray, wideArray, oversizedString]) {
      server.use(
        http.get(
          "http://terminalq.test/api/v1/rooms",
          () =>
            new HttpResponse(`{"rooms":[${room}],"untrusted":${untrustedValue}}`, {
              headers: { "Content-Type": "application/json" },
            }),
        ),
      );

      await expect(client.listRooms()).rejects.toBeInstanceOf(ApiPayloadError);
    }
  });

  it("rejects calendar-invalid RFC3339-shaped timestamps", async () => {
    server.use(
      http.get("http://terminalq.test/api/v1/rooms", () =>
        HttpResponse.json({ rooms: [{ ...roomFixture, updated_at: "2026-02-30T12:00:00Z" }] }),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    await expect(client.listRooms()).rejects.toBeInstanceOf(ApiPayloadError);
  });

  it("accepts a schema-valid thousand-room room list without node or size caps rejecting it", async () => {
    const rooms = Array.from({ length: 1000 }, (_, index) => ({
      ...roomFixture,
      room_id: `room_${index}`,
      title: `Room ${index}`,
      revision: index + 1,
      participant_count: index + 2,
      contribution_count: index + 3,
      last_selected: index === 0,
    }));
    const payload = JSON.stringify({ rooms });
    expect(payload.length).toBeGreaterThan(190_000);
    server.use(
      http.get(
        "http://terminalq.test/api/v1/rooms",
        () =>
          new HttpResponse(payload, {
            headers: { "Content-Type": "application/json" },
          }),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    const response = await client.listRooms();
    expect(response.rooms).toHaveLength(1000);
    expect(response.rooms[999]?.room_id).toBe("room_999");
  });

  it.each([
    ["1e100000", "large positive exponent"],
    ["1e-100000", "large negative exponent"],
    ["9".repeat(2000), "overlong integer digits"],
    ["1e999999999999999999999999999", "unsafe exponent magnitude"],
  ])(
    "rejects hostile integer lexeme %s (%s) with a typed payload error",
    async (revisionLexeme) => {
      server.use(
        http.get(
          "http://terminalq.test/api/v1/rooms",
          () =>
            new HttpResponse(
              `{"rooms":[{"room_id":"room_night_wire","title":"Night Wire","profile":"night_wire","revision":${revisionLexeme},"role":"owner","participant_count":3,"contribution_count":12,"last_selected":true,"updated_at":"2026-12-24T12:00:00Z"}]}`,
              { headers: { "Content-Type": "application/json" } },
            ),
        ),
      );
      const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

      await expect(client.listRooms()).rejects.toBeInstanceOf(ApiPayloadError);
    },
  );

  it("enforces the response byte limit while streaming instead of buffering the whole body", async () => {
    const cancel = vi.fn();
    const client = createApiClient({
      fetchImplementation: async () =>
        ({
          ok: true,
          status: 200,
          body: {
            getReader() {
              return {
                read: async () => ({
                  done: false,
                  value: new Uint8Array(1_000_001),
                }),
                cancel: async () => {
                  cancel();
                },
              };
            },
          },
          text: async () => {
            throw new Error("buffered text must not be read");
          },
        }) as unknown as Response,
    });

    await expect(client.listRooms()).rejects.toBeInstanceOf(ApiPayloadError);
    expect(cancel).toHaveBeenCalled();
  });

  it("measures the buffered fallback response cap in UTF-8 bytes rather than UTF-16 code units", async () => {
    const payload = JSON.stringify({
      rooms: [{ ...roomFixture, title: "é".repeat(500_000) }],
    });
    expect(payload.length).toBeLessThanOrEqual(1_000_000);
    expect(new TextEncoder().encode(payload).byteLength).toBeGreaterThan(1_000_000);

    const client = createApiClient({
      fetchImplementation: async () =>
        ({
          ok: true,
          status: 200,
          text: async () => payload,
        }) as unknown as Response,
    });

    await expect(client.listRooms()).rejects.toBeInstanceOf(ApiPayloadError);
  });

  it("accepts a multibyte buffered response at exactly the UTF-8 byte limit", async () => {
    const encoder = new TextEncoder();
    const basePayload = JSON.stringify({ rooms: [{ ...roomFixture, title: "" }] });
    const remainingBytes = 1_000_000 - encoder.encode(basePayload).byteLength;
    const title = `${"é".repeat(Math.floor(remainingBytes / 2))}${remainingBytes % 2 === 1 ? "a" : ""}`;
    const payload = JSON.stringify({ rooms: [{ ...roomFixture, title }] });
    expect(payload.length).toBeLessThan(1_000_000);
    expect(encoder.encode(payload).byteLength).toBe(1_000_000);

    const client = createApiClient({
      fetchImplementation: async () =>
        ({
          ok: true,
          status: 200,
          text: async () => payload,
        }) as unknown as Response,
    });

    const response = await client.listRooms();
    expect(response.rooms[0]?.title).toBe(title);
  });

  it("preserves a contract-valid exact integer above the safe range", async () => {
    server.use(
      http.get(
        "http://terminalq.test/api/v1/rooms",
        () =>
          new HttpResponse(
            '{"rooms":[{"room_id":"room_night_wire","title":"Night Wire","profile":"night_wire","revision":9007199254740992,"role":"owner","participant_count":3,"contribution_count":12,"last_selected":true,"updated_at":"2026-12-24T12:00:00Z"}]}',
            { headers: { "Content-Type": "application/json" } },
          ),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    const response = await client.listRooms();
    expect(response.rooms[0]?.revision).toBe(9007199254740992n);
  });

  it("preserves an exact integer that JSON number parsing would otherwise corrupt", async () => {
    server.use(
      http.get(
        "http://terminalq.test/api/v1/rooms",
        () =>
          new HttpResponse(
            '{"rooms":[{"room_id":"room_night_wire","title":"Night Wire","profile":"night_wire","revision":9007199254740993,"role":"owner","participant_count":3,"contribution_count":12,"last_selected":true,"updated_at":"2026-12-24T12:00:00Z"}]}',
            { headers: { "Content-Type": "application/json" } },
          ),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    const response = await client.listRooms();
    expect(response.rooms[0]?.revision).toBe(9007199254740993n);
  });

  it.each([
    ["9007199254740992.0", 9007199254740992n],
    ["9007199254740992e0", 9007199254740992n],
    ["1e20", 100000000000000000000n],
  ])("preserves mathematically integral JSON number lexeme %s", async (revisionLexeme, expected) => {
    server.use(
      http.get(
        "http://terminalq.test/api/v1/rooms",
        () =>
          new HttpResponse(
            `{"rooms":[{"room_id":"room_night_wire","title":"Night Wire","profile":"night_wire","revision":${revisionLexeme},"role":"owner","participant_count":3,"contribution_count":12,"last_selected":true,"updated_at":"2026-12-24T12:00:00Z"}]}`,
            { headers: { "Content-Type": "application/json" } },
          ),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    const response = await client.listRooms();
    expect(response.rooms[0]?.revision).toBe(expected);
  });

  it("accepts contract-valid negative zero as a nonnegative integer", async () => {
    server.use(
      http.get(
        "http://terminalq.test/api/v1/rooms",
        () =>
          new HttpResponse(
            '{"rooms":[{"room_id":"room_night_wire","title":"Night Wire","profile":"night_wire","revision":-0,"role":"owner","participant_count":3,"contribution_count":12,"last_selected":true,"updated_at":"2026-12-24T12:00:00Z"}]}',
            { headers: { "Content-Type": "application/json" } },
          ),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    const response = await client.listRooms();
    expect(response.rooms[0]?.revision).toBe(0);
  });

  it("rejects duplicate and missing room integers instead of assigning them across rooms", async () => {
    server.use(
      http.get(
        "http://terminalq.test/api/v1/rooms",
        () =>
          new HttpResponse(
            '{"rooms":[{"room_id":"room_night_wire","title":"Night Wire","profile":"night_wire","revision":1,"revision":2,"role":"owner","participant_count":3,"contribution_count":12,"last_selected":true,"updated_at":"2026-12-24T12:00:00Z"},{"room_id":"room_general","title":"General","profile":"general","role":"member","participant_count":2,"contribution_count":4,"last_selected":false,"updated_at":"2026-12-24T12:01:00Z"}]}',
            { headers: { "Content-Type": "application/json" } },
          ),
      ),
    );
    const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

    await expect(client.listRooms()).rejects.toBeInstanceOf(ApiPayloadError);
  });

  it.each([
    "1e-400",
    "-1e-400",
    "1.0000000000000000000001",
    "9007199254740991.4",
  ])(
    "rejects non-canonical authoritative integer lexeme %s",
    async (revisionLexeme) => {
      server.use(
        http.get(
          "http://terminalq.test/api/v1/rooms",
          () =>
            new HttpResponse(
              `{"rooms":[{"room_id":"room_night_wire","title":"Night Wire","profile":"night_wire","revision":${revisionLexeme},"role":"owner","participant_count":3,"contribution_count":12,"last_selected":true,"updated_at":"2026-12-24T12:00:00Z"}]}`,
              { headers: { "Content-Type": "application/json" } },
            ),
        ),
      );
      const client = createApiClient({ baseUrl: "http://terminalq.test/api/v1" });

      await expect(client.listRooms()).rejects.toBeInstanceOf(ApiPayloadError);
    },
  );

  it("preserves AbortError cancellation while parsing a successful response", async () => {
    const abortError = new DOMException("The operation was aborted", "AbortError");
    const client = createApiClient({
      fetchImplementation: async () =>
        ({
          ok: true,
          status: 200,
          text: async () => {
            throw abortError;
          },
        }) as unknown as Response,
    });

    await expect(client.listRooms()).rejects.toBe(abortError);
  });

  it("preserves mid-stream transport failures while reading a successful response", async () => {
    const disconnect = new TypeError("response body terminated");
    const client = createApiClient({
      fetchImplementation: async () =>
        ({
          ok: true,
          status: 200,
          text: async () => {
            throw disconnect;
          },
        }) as unknown as Response,
    });

    await expect(client.listRooms()).rejects.toBe(disconnect);
  });

  it("preserves timeout cancellation while reading a successful response", async () => {
    const timeout = new DOMException("The operation timed out", "TimeoutError");
    const client = createApiClient({
      fetchImplementation: async () =>
        ({
          ok: true,
          status: 200,
          text: async () => {
            throw timeout;
          },
        }) as unknown as Response,
    });

    await expect(client.listRooms()).rejects.toBe(timeout);
  });

  it("preserves a caller-provided abort reason while reading a successful response", async () => {
    const controller = new AbortController();
    const cancellation = new Error("room navigation superseded the request");
    controller.abort(cancellation);
    const client = createApiClient({
      fetchImplementation: async () =>
        ({
          ok: true,
          status: 200,
          text: async () => {
            throw cancellation;
          },
        }) as unknown as Response,
    });

    await expect(client.listRooms(controller.signal)).rejects.toBe(cancellation);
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
      expect(screen.getByText(`open:${eventFixture.event_id}`)).toBeTruthy();
    });
    view.unmount();
    expect(close).toHaveBeenCalledOnce();
  });

  it("never exposes or accepts another room's events while switching rooms", async () => {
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
    const nextRoomEvent = {
      ...eventFixture,
      event_id: "evt_general_1",
      room_id: nextRoomId,
      room_seq: 1,
      entity_id: "contribution_general_1",
      payload: {
        ...eventFixture.payload,
        contribution_id: "contribution_general_1",
        order: 1,
      },
    } satisfies RoomEvent;
    const latePreviousRoomEvent = {
      ...eventFixture,
      event_id: "evt_late_night_wire",
      room_seq: 14,
    } satisfies RoomEvent;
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
    await waitFor(() => expect(screen.getByText(`open:${eventFixture.event_id}`)).toBeTruthy());

    const switchRender = renders.length;
    view.rerender(<StreamProbe roomId={nextRoomId} transport={transport} onRender={onRender} />);

    expect(screen.getByText("connecting:none")).toBeTruthy();
    await waitFor(() => expect(handlers.has(nextRoomId)).toBe(true));

    act(() => {
      handlers.get(roomFixture.room_id)?.onEvent(latePreviousRoomEvent);
      const nextHandlers = handlers.get(nextRoomId);
      if (!nextHandlers) {
        throw new Error("next room subscription missing");
      }
      nextHandlers.onOpen();
      nextHandlers.onEvent(eventFixture);
    });

    expect(screen.getByText("open:none")).toBeTruthy();
    expect(renders.slice(switchRender)).not.toContain(`${nextRoomId}:open:${eventFixture.event_id}`);
    expect(renders.slice(switchRender)).not.toContain(
      `${nextRoomId}:open:${latePreviousRoomEvent.event_id}`,
    );

    act(() => handlers.get(nextRoomId)?.onEvent(nextRoomEvent));
    await waitFor(() => expect(screen.getByText(`open:${nextRoomEvent.event_id}`)).toBeTruthy());
  });

  it("filters initial event snapshots to the selected room", () => {
    const selectedRoomId = "room_general";
    const selectedRoomEvent = {
      ...eventFixture,
      event_id: "evt_general_initial",
      room_id: selectedRoomId,
      room_seq: 1,
      entity_id: "contribution_general_initial",
      payload: {
        ...eventFixture.payload,
        contribution_id: "contribution_general_initial",
        order: 1,
      },
    } satisfies RoomEvent;
    const transport: RoomStreamTransport = {
      subscribe() {
        return { close: vi.fn() };
      },
    };

    render(
      <StreamProbe
        roomId={selectedRoomId}
        transport={transport}
        initialEvents={[eventFixture, selectedRoomEvent]}
      />,
    );

    expect(screen.getByText(`connecting:${selectedRoomEvent.event_id}`)).toBeTruthy();
    expect(screen.queryByText(new RegExp(eventFixture.event_id))).toBeNull();
  });

  it("stabilizes semantically unchanged inline initial event arrays", async () => {
    const subscribe = vi.fn<RoomStreamTransport["subscribe"]>(() => ({ close: vi.fn() }));
    const transport: RoomStreamTransport = { subscribe };

    function InlineInitialEventsProbe() {
      const stream = useRoomStream({
        roomId: roomFixture.room_id,
        transport,
        initialEvents: [{ ...eventFixture, payload: { ...eventFixture.payload } }],
      });
      const eventIds = stream.events.map(({ event_id }) => event_id).join(",") || "none";
      return <output>{`${stream.status}:${eventIds}`}</output>;
    }

    const view = render(<InlineInitialEventsProbe />);

    await waitFor(() => expect(subscribe).toHaveBeenCalledOnce());
    view.rerender(<InlineInitialEventsProbe />);
    await act(async () => {
      await new Promise((resolveDelay) => setTimeout(resolveDelay, 20));
    });
    expect(subscribe).toHaveBeenCalledOnce();
    expect(screen.getByText(`connecting:${eventFixture.event_id}`)).toBeTruthy();
  });
});
