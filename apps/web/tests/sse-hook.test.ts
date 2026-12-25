// @vitest-environment jsdom

import { StrictMode, createElement, type ReactNode } from "react";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  ApiPayloadError,
  ApiProblemError,
  PROBLEM_MEDIA_TYPE,
  createApiClient,
  isValidRoomSnapshot,
  parseRoomSnapshotText,
  type FetchImplementation,
  type RoomEvent,
  type RoomList,
  type RoomSnapshot,
  type RoomStreamResetReason,
} from "../src/api/client";
import {
  DEFAULT_HEARTBEAT_INTERVAL_MS,
  DEFAULT_POLLING_INTERVAL_MS,
  MAX_SSE_FRAME_BYTES,
  SSE_MEDIA_TYPE,
  convergeRoomSnapshot,
  createFetchRoomStreamTransport,
  createSseFrameParser,
  deduplicateRoomSnapshot,
  mergeRoomEvent,
} from "../src/api/sse";
import { useRoomStream } from "../src/hooks/useRoomStream";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const GOLDEN_STREAM = readFileSync(resolve(REPO_ROOT, "contracts/examples/events.stream.txt"), "utf8");
const GOLDEN_SNAPSHOT: RoomSnapshot = JSON.parse(
  readFileSync(resolve(REPO_ROOT, "contracts/examples/room-snapshot.json"), "utf8"),
) as RoomSnapshot;
const GOLDEN_ROOMS: RoomList = JSON.parse(
  readFileSync(resolve(REPO_ROOT, "contracts/examples/rooms.json"), "utf8"),
) as RoomList;

const TEXT_ENCODER = new TextEncoder();

interface ControlledSseStream {
  readonly response: Response;
  push(text: string): void;
  close(): void;
  error(err: Error): void;
  readonly cancelled: () => boolean;
}

function createControlledSseStream(): ControlledSseStream {
  let controllerRef: ReadableStreamDefaultController<Uint8Array> | null = null;
  let isCancelled = false;
  const pendingChunks: string[] = [];
  let pendingClose = false;

  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      controllerRef = controller;
      for (const chunk of pendingChunks.splice(0)) {
        controller.enqueue(TEXT_ENCODER.encode(chunk));
      }
      if (pendingClose) {
        controller.close();
      }
    },
    cancel() {
      isCancelled = true;
      controllerRef = null;
    },
  });

  const response = new Response(stream, {
    status: 200,
    headers: {
      "Content-Type": SSE_MEDIA_TYPE,
      "Cache-Control": "no-store",
    },
  });

  return {
    response,
    push(text: string) {
      if (isCancelled) {
        return;
      }
      if (controllerRef) {
        controllerRef.enqueue(TEXT_ENCODER.encode(text));
      } else {
        pendingChunks.push(text);
      }
    },
    close() {
      if (isCancelled) {
        return;
      }
      if (controllerRef) {
        controllerRef.close();
        controllerRef = null;
      } else {
        pendingClose = true;
      }
    },
    error(err: Error) {
      if (controllerRef) {
        controllerRef.error(err);
        controllerRef = null;
      }
    },
    cancelled: () => isCancelled,
  };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": "application/json",
      "Cache-Control": "no-store",
    },
  });
}

function problemResponse(
  status: 401 | 403 | 404 | 503,
  instance = "/api/v1/rooms/room_night_wire/snapshot",
): Response {
  const bodies = {
    401: {
      type: "https://terminalq.local/problems/unauthorized",
      title: "Unauthorized",
      status: 401,
      detail: "A valid application session is required.",
      code: "unauthorized",
      instance,
    },
    403: {
      type: "https://terminalq.local/problems/forbidden",
      title: "Forbidden",
      status: 403,
      detail: "Request host, origin or authorization is not permitted.",
      code: "forbidden",
      instance,
    },
    404: {
      type: "https://terminalq.local/problems/not-found",
      title: "Not found",
      status: 404,
      detail: "The requested resource is not available.",
      code: "room_not_found",
      instance,
    },
    503: {
      type: "https://terminalq.local/problems/unavailable",
      title: "Service unavailable",
      status: 503,
      detail: "The store is temporarily unavailable.",
      code: "store_unavailable",
      instance,
    },
  } as const;

  return new Response(JSON.stringify(bodies[status]), {
    status,
    headers: {
      "Content-Type": PROBLEM_MEDIA_TYPE,
      "Cache-Control": "no-store",
    },
  });
}

function snapshotAt(
  eventSeq: number,
  revision: number,
  extraContributions: RoomSnapshot["contributions"] = [],
): RoomSnapshot {
  const base = structuredClone(GOLDEN_SNAPSHOT);
  base.revision = revision;
  base.room.revision = revision;
  base.watermark.event_seq = eventSeq;
  base.contributions = [...base.contributions, ...extraContributions];
  base.counts.contributions = base.contributions.length;
  return base;
}

function makeContributionEvent(seq: number, contributionId = `ctb_${String(seq).padStart(4, "0")}`): RoomEvent {
  return {
    event_id: `evt_night_wire_${String(seq).padStart(4, "0")}`,
    room_id: "room_night_wire",
    room_seq: seq,
    event_type: "contribution.created",
    entity_id: contributionId,
    entity_revision: 1,
    cause: {
      kind: "submission",
      actor_principal_id: "prn_wire_bot",
      request_id: `req_demo_${seq}`,
    },
    occurred_at: "2026-01-15T14:31:00Z",
    payload: {
      contribution_id: contributionId,
      order: seq,
      author: {
        principal_id: "prn_wire_bot",
        kind: "bot",
        display_name: "Desk Wire",
        handle: "@wire",
      },
      contribution_kind: "dispatch",
      title: `Dispatch ${seq}`,
      summary: `Synthetic dispatch ${seq}`,
      status: "filed",
      stance: "supports",
    },
  };
}

function makeFilingEvent(
  seq: number,
  status: "pending" | "active" | "complete" | "skipped",
  stepId = "step_route_001",
  entityRevision = 1,
): RoomEvent {
  return {
    event_id: `evt_night_wire_${String(seq).padStart(4, "0")}`,
    room_id: "room_night_wire",
    room_seq: seq,
    event_type: "submission.filing",
    entity_id: "sub_demo_001",
    entity_revision: entityRevision,
    cause: {
      kind: "submission",
      actor_principal_id: "prn_owner_human",
      request_id: "req_demo_001",
    },
    occurred_at: "2026-01-15T14:31:00Z",
    payload: {
      submission_id: "sub_demo_001",
      step_id: stepId,
      label: "Routing to attributed contributors",
      status,
    },
  };
}

function encodeDurableFrame(event: RoomEvent): string {
  return `id: ${event.room_seq}\nevent: ${event.event_type}\ndata: ${JSON.stringify(event)}\n\n`;
}

function encodeHeartbeatFrame(roomId = "room_night_wire", at = "2026-01-15T14:31:15Z"): string {
  return `event: heartbeat\ndata: ${JSON.stringify({ at, room_id: roomId })}\n\n`;
}

function encodeResetFrame(
  reason: RoomStreamResetReason,
  roomId = "room_night_wire",
): string {
  return `event: reset\ndata: ${JSON.stringify({
    required: true,
    reason,
    snapshot_url: `/api/v1/rooms/${roomId}/snapshot`,
  })}\n\n`;
}

function headerValue(init: RequestInit | undefined, name: string): string | null {
  if (!init?.headers) {
    return null;
  }
  const headers = new Headers(init.headers);
  return headers.get(name);
}

function strictModeWrapper({ children }: { children: ReactNode }) {
  return createElement(StrictMode, null, children);
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("terminalq-sse-v1 frame parser and fetch transport", () => {
  it("matches contract polling and heartbeat cadence constants", () => {
    expect(DEFAULT_POLLING_INTERVAL_MS).toBe(5_000);
    expect(DEFAULT_HEARTBEAT_INTERVAL_MS).toBe(15_000);
  });

  it("parses the golden contracts/examples/events.stream.txt fixture end-to-end across split chunks", () => {
    const parser = createSseFrameParser("room_night_wire");
    const frames = [];
    // Split every 13 chars to exercise multi-chunk line boundaries.
    for (let index = 0; index < GOLDEN_STREAM.length; index += 13) {
      frames.push(...parser.push(GOLDEN_STREAM.slice(index, index + 13)));
    }
    frames.push(...parser.finish());

    const durableEvents = frames.filter((frame) => frame.kind === "event");
    const heartbeats = frames.filter((frame) => frame.kind === "heartbeat");
    const resets = frames.filter((frame) => frame.kind === "reset");

    expect(durableEvents.map((frame) => frame.event.room_seq)).toEqual([38, 39, 40, 41, 42]);
    expect(durableEvents.map((frame) => frame.event.event_type)).toEqual([
      "mandate.updated",
      "submission.filing",
      "contribution.created",
      "contribution.created",
      "artifact.published",
    ]);
    expect(heartbeats).toHaveLength(5);
    expect(resets).toEqual([
      {
        kind: "reset",
        reset: {
          required: true,
          reason: "replay_expired",
          snapshot_url: "/api/v1/rooms/room_night_wire/snapshot",
        },
      },
    ]);
  });

  it("handles CRLF split across chunk boundaries including intervening empty chunks", () => {
    const parser = createSseFrameParser("room_night_wire");
    const event = makeContributionEvent(43);
    const frame = `id: 43\r\nevent: contribution.created\r\ndata: ${JSON.stringify(event)}\r\n\r\n`;
    const splitAt = frame.indexOf("\r\n") + 1; // right between \r and \n

    expect(parser.push(frame.slice(0, splitAt))).toEqual([]);
    expect(parser.push("")).toEqual([]);
    expect(parser.push(frame.slice(splitAt))).toEqual([{ kind: "event", event }]);
  });

  it.each([
    [
      "heartbeat carrying an id field",
      `id: 43\nevent: heartbeat\ndata: {"at":"2026-01-15T14:31:15Z","room_id":"room_night_wire"}\n\n`,
    ],
    [
      "reset carrying an id field",
      `id: 43\nevent: reset\ndata: {"required":true,"reason":"replay_expired","snapshot_url":"/api/v1/rooms/room_night_wire/snapshot"}\n\n`,
    ],
    [
      "reset targeting another room snapshot_url",
      `event: reset\ndata: {"required":true,"reason":"replay_expired","snapshot_url":"/api/v1/rooms/room_other/snapshot"}\n\n`,
    ],
    [
      "durable frame whose id disagrees with envelope room_seq",
      `id: 99\nevent: contribution.created\ndata: ${JSON.stringify(makeContributionEvent(43))}\n\n`,
    ],
    [
      "durable frame belonging to another room",
      encodeDurableFrame({ ...makeContributionEvent(43), room_id: "room_other" }),
    ],
    [
      "durable frame with mismatched entity_id binding",
      encodeDurableFrame({ ...makeContributionEvent(43), entity_id: "ctb_mismatch" }),
    ],
    [
      "mandate.updated frame with forbidden rebrief_status unchanged",
      `id: 43\nevent: mandate.updated\ndata: ${JSON.stringify({
        event_id: "evt_night_wire_0043",
        room_id: "room_night_wire",
        room_seq: 43,
        event_type: "mandate.updated",
        entity_id: "mandate_0002",
        entity_revision: 2,
        cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_m_002" },
        occurred_at: "2026-01-15T14:32:00Z",
        payload: {
          artifact_id: "mandate_0002",
          revision: 2,
          risk_band: "conservative",
          horizon: "10y",
          coverage: "usdm",
          summary: "Conservative · 10% cap · 10Y · US+DM",
          rebrief_status: "unchanged",
        },
      })}\n\n`,
    ],
    [
      "mandate.updated frame with mismatched entity_revision binding",
      `id: 43\nevent: mandate.updated\ndata: ${JSON.stringify({
        event_id: "evt_night_wire_0043",
        room_id: "room_night_wire",
        room_seq: 43,
        event_type: "mandate.updated",
        entity_id: "mandate_0002",
        entity_revision: 3,
        cause: { kind: "mutation", actor_principal_id: "prn_owner_human", request_id: "req_m_002" },
        occurred_at: "2026-01-15T14:32:00Z",
        payload: {
          artifact_id: "mandate_0002",
          revision: 2,
          risk_band: "conservative",
          horizon: "10y",
          coverage: "usdm",
          summary: "Conservative · 10% cap · 10Y · US+DM",
          rebrief_status: "completed",
          briefing_artifact_id: "brief_0002",
        },
      })}\n\n`,
    ],
    [
      "duplicate JSON keys inside frame data",
      `event: heartbeat\ndata: {"at":"2026-01-15T14:31:15Z","room_id":"room_night_wire","room_id":"room_other"}\n\n`,
    ],
  ])("fails closed with ApiPayloadError on %s", (_label, rawFrame) => {
    const parser = createSseFrameParser("room_night_wire");
    expect(() => parser.push(rawFrame)).toThrow(ApiPayloadError);
  });

  it("enforces bounded frame size limits in linear time near MAX_SSE_FRAME_BYTES", () => {
    const smallParser = createSseFrameParser("room_night_wire", 128);
    expect(() => smallParser.push(`data: ${"x".repeat(200)}\n\n`)).toThrow(ApiPayloadError);

    // Large valid frame close to MAX_SSE_FRAME_BYTES parses cleanly without O(n^2) slowdown.
    const largeEvent = makeContributionEvent(43);
    const largeSummary = "a".repeat(MAX_SSE_FRAME_BYTES - 1024);
    const largePayloadEvent: RoomEvent = {
      ...largeEvent,
      payload: {
        ...largeEvent.payload,
        summary: largeSummary,
      },
    } as RoomEvent;
    const encoded = encodeDurableFrame(largePayloadEvent);
    expect(TEXT_ENCODER.encode(encoded).byteLength).toBeLessThan(MAX_SSE_FRAME_BYTES);
    const largeParser = createSseFrameParser("room_night_wire");
    const parsed = largeParser.push(encoded);
    expect(parsed).toEqual([{ kind: "event", event: largePayloadEvent }]);
  });

  it("uses fetch with cookie credentials and Last-Event-ID instead of EventSource", async () => {
    vi.stubGlobal(
      "EventSource",
      class ForbiddenEventSource {
        constructor() {
          throw new Error("EventSource must never be constructed");
        }
      },
    );

    const stream = createControlledSseStream();
    const fetchSpy = vi.fn<FetchImplementation>(async () => stream.response);
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchSpy });

    const onOpen = vi.fn();
    const onEvent = vi.fn();
    const onHeartbeat = vi.fn();
    const onError = vi.fn();

    const subscription = transport.subscribe(
      "room_night_wire",
      { onOpen, onEvent, onHeartbeat, onError },
      { lastEventId: 42 },
    );

    await waitFor(() => expect(onOpen).toHaveBeenCalledOnce());
    expect(fetchSpy).toHaveBeenCalledTimes(1);
    const [url, init] = fetchSpy.mock.calls[0]!;
    expect(url).toBe("/api/v1/rooms/room_night_wire/events");
    expect(init?.credentials).toBe("same-origin");
    expect(init?.cache).toBe("no-store");
    expect(headerValue(init, "Last-Event-ID")).toBe("42");
    expect(headerValue(init, "Accept")).toContain("text/event-stream");

    const evt43 = makeContributionEvent(43);
    stream.push(": keep-alive\n\n");
    stream.push(encodeHeartbeatFrame("room_night_wire", "2026-01-15T14:31:15Z"));
    stream.push(encodeDurableFrame(evt43));

    await waitFor(() => expect(onEvent).toHaveBeenCalledWith(evt43));
    expect(onHeartbeat).toHaveBeenCalledWith({
      at: "2026-01-15T14:31:15Z",
      room_id: "room_night_wire",
    });
    expect(onError).not.toHaveBeenCalled();

    subscription.close();
    await waitFor(() => expect(stream.cancelled()).toBe(true));
  });

  it("fails closed with ApiPayloadError when HTTP 200 stream response lacks text/event-stream", async () => {
    const fetchSpy = vi.fn<FetchImplementation>(async () => jsonResponse({ not: "sse" }, 200));
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchSpy });
    const onOpen = vi.fn();
    const onError = vi.fn();

    transport.subscribe("room_night_wire", { onOpen, onEvent: vi.fn(), onError });

    await waitFor(() => expect(onError).toHaveBeenCalledOnce());
    expect(onOpen).not.toHaveBeenCalled();
    expect(onError.mock.calls[0]?.[0]).toBeInstanceOf(ApiPayloadError);
  });

  it("parses HTTP 403 RFC 9457 problem responses on stream open into ApiProblemError", async () => {
    const fetchSpy = vi.fn<FetchImplementation>(async () =>
      problemResponse(403, "/api/v1/rooms/events"),
    );
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchSpy });
    const onError = vi.fn();

    transport.subscribe("room_night_wire", { onOpen: vi.fn(), onEvent: vi.fn(), onError });

    await waitFor(() => expect(onError).toHaveBeenCalledOnce());
    const error = onError.mock.calls[0]?.[0];
    expect(error).toBeInstanceOf(ApiProblemError);
    expect((error as ApiProblemError).status).toBe(403);
    expect((error as ApiProblemError).code).toBe("forbidden");
  });
});

describe("snapshot parsing, convergence, and duplicate suppression", () => {
  it("parses the golden room-snapshot.json and rejects contract-violating snapshot payloads", () => {
    const goldenText = JSON.stringify(GOLDEN_SNAPSHOT);
    expect(parseRoomSnapshotText(goldenText, "room_night_wire").watermark.event_seq).toBe(42);
    expect(isValidRoomSnapshot(GOLDEN_SNAPSHOT, "room_night_wire")).toBe(true);
    expect(isValidRoomSnapshot(GOLDEN_SNAPSHOT, "room_other")).toBe(false);

    // Duplicate JSON keys rejected:
    const duplicateKeyJson = goldenText.replace('"revision":7', '"revision":7,"revision":8');
    expect(() => parseRoomSnapshotText(duplicateKeyJson, "room_night_wire")).toThrow(
      ApiPayloadError,
    );

    // Mismatched synthetic flag vs mode rejected:
    const badSynthetic = structuredClone(GOLDEN_SNAPSHOT);
    badSynthetic.synthetic = false;
    expect(() => parseRoomSnapshotText(JSON.stringify(badSynthetic), "room_night_wire")).toThrow(
      ApiPayloadError,
    );

    // Negative watermark rejected:
    const negativeWatermark = structuredClone(GOLDEN_SNAPSHOT);
    negativeWatermark.watermark.event_seq = -1;
    expect(() =>
      parseRoomSnapshotText(JSON.stringify(negativeWatermark), "room_night_wire"),
    ).toThrow(ApiPayloadError);

    // Calendar-invalid timestamp rejected:
    const badTimestamp = structuredClone(GOLDEN_SNAPSHOT);
    badTimestamp.generated_at = "2026-02-30T14:30:00Z";
    expect(() => parseRoomSnapshotText(JSON.stringify(badTimestamp), "room_night_wire")).toThrow(
      ApiPayloadError,
    );

    // Undeclared extra field rejected:
    const undeclaredField = { ...structuredClone(GOLDEN_SNAPSHOT), private_leak: "nope" };
    expect(() =>
      parseRoomSnapshotText(JSON.stringify(undeclaredField), "room_night_wire"),
    ).toThrow(ApiPayloadError);
  });

  it("deduplicates contributions, artifacts, evidence, and verdict dissent by contract IDs", () => {
    const duplicated = structuredClone(GOLDEN_SNAPSHOT);
    duplicated.contributions.push({
      ...duplicated.contributions[1]!,
      revision: 2,
      summary: "Updated revision summary",
    });
    duplicated.artifacts.push({
      ...duplicated.artifacts[0]!,
      revision: 2,
    });
    const verdict = duplicated.artifacts.find((item) => item.kind === "verdict");
    if (!verdict || verdict.kind !== "verdict") {
      throw new Error("golden verdict missing");
    }
    verdict.dissent.push({ ...verdict.dissent[0]! });
    duplicated.evidence.push({ ...duplicated.evidence[0]! });

    const deduped = deduplicateRoomSnapshot(duplicated);
    expect(deduped.contributions).toHaveLength(GOLDEN_SNAPSHOT.contributions.length);
    expect(
      deduped.contributions.find((item) => item.contribution_id === "ctb_0002")?.summary,
    ).toBe("Updated revision summary");
    expect(deduped.artifacts).toHaveLength(GOLDEN_SNAPSHOT.artifacts.length);
    const dedupedVerdict = deduped.artifacts.find((item) => item.kind === "verdict");
    expect(dedupedVerdict?.kind === "verdict" ? dedupedVerdict.dissent : []).toHaveLength(1);
    expect(deduped.evidence).toHaveLength(GOLDEN_SNAPSHOT.evidence.length);
  });

  it("enforces monotonic watermark.event_seq convergence and ignores regressive snapshots", () => {
    const current = snapshotAt(45, 9);
    const staleByWatermark = snapshotAt(44, 10);
    const staleByRevision = snapshotAt(45, 8);
    const newer = snapshotAt(46, 10);

    const rejectedWatermark = convergeRoomSnapshot(current, staleByWatermark);
    expect(rejectedWatermark.applied).toBe(false);
    expect(rejectedWatermark.snapshot.watermark.event_seq).toBe(45);

    const rejectedRevision = convergeRoomSnapshot(current, staleByRevision);
    expect(rejectedRevision.applied).toBe(false);
    expect(rejectedRevision.snapshot.revision).toBe(9);

    const accepted = convergeRoomSnapshot(current, newer);
    expect(accepted.applied).toBe(true);
    expect(accepted.snapshot.watermark.event_seq).toBe(46);
  });

  it("preserves same-revision submission.filing step status transitions in mergeRoomEvent without duplication", () => {
    const pending = makeFilingEvent(43, "pending", "step_route_001", 1);
    const active = makeFilingEvent(44, "active", "step_route_001", 1);
    const complete = makeFilingEvent(45, "complete", "step_route_001", 1);

    let events: readonly RoomEvent[] = [];
    events = mergeRoomEvent(events, pending, 42);
    events = mergeRoomEvent(events, active, 42);
    events = mergeRoomEvent(events, complete, 42);

    expect(events).toHaveLength(1);
    expect(events[0]?.event_type).toBe("submission.filing");
    expect(events[0]?.event_type === "submission.filing" ? events[0].payload.status : null).toBe(
      "complete",
    );
    expect(events[0]?.room_seq).toBe(45);
  });
});

describe("useRoomStream browser SSE hook, reset recovery, and polling fallback", () => {
  it("runs initial handshake, ignores stale duplicates (verified via sentinel heartbeats), prunes converged events, and ignores regressive snapshots", async () => {
    const sseStream = createControlledSseStream();
    const requestLog: Array<{ url: string; lastEventId: string | null }> = [];
    const extraContribution: RoomSnapshot["contributions"][number] = {
      ...GOLDEN_SNAPSHOT.contributions[1]!,
      contribution_id: "ctb_0043",
      order: 4,
      title: "Live converged dispatch",
    };

    const snapshotQueue: RoomSnapshot[] = [
      snapshotAt(42, 7),
      // Stale snapshot (41) that must be ignored monotonically if returned out of order:
      snapshotAt(41, 6),
      // Authoritative converged snapshot (44) covering events 43 and 44:
      snapshotAt(44, 8, [extraContribution]),
    ];

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      requestLog.push({ url, lastEventId: headerValue(init, "Last-Event-ID") });
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        const next = snapshotQueue.shift() ?? snapshotAt(44, 8, [extraContribution]);
        return jsonResponse(next);
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        return sseStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({ roomId: "room_night_wire", apiClient, transport }),
    );

    await waitFor(() => expect(result.current.status).toBe("open"));
    expect(requestLog[0]).toEqual({
      url: "/api/v1/rooms/room_night_wire/snapshot",
      lastEventId: null,
    });
    expect(requestLog[1]).toEqual({
      url: "/api/v1/rooms/room_night_wire/events",
      lastEventId: "42",
    });
    expect(result.current.watermark).toBe(42);
    expect(result.current.snapshot?.contributions).toHaveLength(3);

    // Heartbeat updates lastHeartbeatAt without advancing watermark.
    act(() => {
      sseStream.push(encodeHeartbeatFrame("room_night_wire", "2026-01-15T14:30:15Z"));
    });
    await waitFor(() => expect(result.current.lastHeartbeatAt).toBe("2026-01-15T14:30:15Z"));
    expect(result.current.watermark).toBe(42);

    // Duplicate/stale event (seq 42 <= applied watermark 42) followed by sentinel heartbeat.
    const requestsBeforeDuplicate = requestLog.length;
    act(() => {
      sseStream.push(
        encodeDurableFrame(makeContributionEvent(42, "ctb_0003")) +
          encodeHeartbeatFrame("room_night_wire", "2026-01-15T14:30:20Z"),
      );
    });
    await waitFor(() => expect(result.current.lastHeartbeatAt).toBe("2026-01-15T14:30:20Z"));
    expect(requestLog.length).toBe(requestsBeforeDuplicate);
    expect(result.current.events).toHaveLength(0);

    // Event 43 triggers snapshot fetch (which returns stale 41 -> ignored, watermark stays 42, event 43 stays pending).
    act(() => {
      sseStream.push(encodeDurableFrame(makeContributionEvent(43, "ctb_0043")));
    });
    await waitFor(() => expect(requestLog.length).toBe(3));
    expect(result.current.watermark).toBe(42);
    expect(result.current.events.map((e) => e.room_seq)).toEqual([43]);

    // Event 44 triggers next snapshot fetch -> converges monotonically to watermark 44 and prunes converged events <= 44.
    act(() => {
      sseStream.push(encodeDurableFrame(makeContributionEvent(44, "ctb_0044")));
    });
    await waitFor(() => expect(result.current.watermark).toBe(44));
    expect(result.current.events).toEqual([]);
    expect(result.current.snapshot?.contributions.map((c) => c.contribution_id)).toEqual([
      "ctb_0001",
      "ctb_0002",
      "ctb_0003",
      "ctb_0043",
    ]);

    // Re-delivering event 44 after watermark 44 is applied (verified via sentinel heartbeat) must not duplicate or refetch.
    const requestsAfter44 = requestLog.length;
    act(() => {
      sseStream.push(
        encodeDurableFrame(makeContributionEvent(44, "ctb_0044")) +
          encodeHeartbeatFrame("room_night_wire", "2026-01-15T14:30:25Z"),
      );
    });
    await waitFor(() => expect(result.current.lastHeartbeatAt).toBe("2026-01-15T14:30:25Z"));
    expect(requestLog.length).toBe(requestsAfter44);
    expect(result.current.events).toEqual([]);

    unmount();
    await waitFor(() => expect(sseStream.cancelled()).toBe(true));
  });

  it("falls back to polling and converges when an event-triggered snapshot refresh fails transiently with 503", async () => {
    vi.useFakeTimers();

    const firstStream = createControlledSseStream();
    const resumedStream = createControlledSseStream();
    const streamCursors: Array<string | null> = [];
    let snapshotCalls = 0;

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        if (snapshotCalls === 1) {
          return jsonResponse(snapshotAt(42, 7));
        }
        if (snapshotCalls === 2) {
          return problemResponse(503);
        }
        return jsonResponse(snapshotAt(43, 8));
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCursors.push(headerValue(init, "Last-Event-ID"));
        return streamCursors.length === 1 ? firstStream.response : resumedStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({ roomId: "room_night_wire", apiClient, transport }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.status).toBe("open");
    expect(result.current.watermark).toBe(42);

    // Event 43 arrives -> snapshot refresh hits 503 -> surfaces error and enters polling fallback.
    await act(async () => {
      firstStream.push(encodeDurableFrame(makeContributionEvent(43, "ctb_0043")));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.status).toBe("polling");
    expect(result.current.transportMode).toBe("polling");
    expect(result.current.error).toBe("The store is temporarily unavailable.");

    // After 5s poll succeeds with watermark 43, state converges and SSE resumes with Last-Event-ID: 43.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(DEFAULT_POLLING_INTERVAL_MS);
    });
    expect(result.current.watermark).toBe(43);
    expect(result.current.status).toBe("open");
    expect(result.current.events).toEqual([]);
    expect(streamCursors).toEqual(["42", "43"]);

    unmount();
  });

  it("resets lastObservedSeq on reset recovery returning an equal watermark so replayed events are not dropped", async () => {
    const firstStream = createControlledSseStream();
    const secondStream = createControlledSseStream();
    const streamCursors: Array<string | null> = [];
    let snapshotCalls = 0;

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        // Initial snapshot is 42; event 43 refresh lags at 42; reset recovery returns 42; replay refresh converges to 43.
        if (snapshotCalls <= 3) {
          return jsonResponse(snapshotAt(42, 7));
        }
        return jsonResponse(snapshotAt(43, 8));
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCursors.push(headerValue(init, "Last-Event-ID"));
        return streamCursors.length === 1 ? firstStream.response : secondStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({ roomId: "room_night_wire", apiClient, transport }),
    );

    await waitFor(() => expect(result.current.status).toBe("open"));

    // Event 43 advances lastObservedSeq to 43 while lagging snapshot keeps appliedWatermark at 42.
    act(() => {
      firstStream.push(encodeDurableFrame(makeContributionEvent(43, "ctb_0043")));
    });
    await waitFor(() => expect(snapshotCalls).toBe(2));
    expect(result.current.watermark).toBe(42);

    // Server emits reset(replay_expired); reset snapshot returns equal watermark 42 and reopens SSE with Last-Event-ID: 42.
    act(() => {
      firstStream.push(encodeResetFrame("replay_expired"));
    });
    await waitFor(() => expect(streamCursors).toEqual(["42", "42"]));
    expect(result.current.events).toEqual([]);

    // Replayed event 43 on the new stream MUST be processed (not dropped by stale lastObservedSeq).
    act(() => {
      secondStream.push(encodeDurableFrame(makeContributionEvent(43, "ctb_0043")));
    });
    await waitFor(() => expect(result.current.watermark).toBe(43));
    expect(snapshotCalls).toBe(4);
    expect(result.current.events).toEqual([]);

    unmount();
  });

  it.each(["replay_expired", "sequence_gap", "queue_overflow"] as const)(
    "discards incremental events, fetches fresh snapshot, and resumes Last-Event-ID on reset(%s)",
    async (reason) => {
      const firstStream = createControlledSseStream();
      const secondStream = createControlledSseStream();
      const streamCursors: Array<string | null> = [];
      let snapshotCalls = 0;

      const fetchImpl: FetchImplementation = async (input, init) => {
        const url = String(input);
        if (url === "/api/v1/rooms/room_night_wire/snapshot") {
          snapshotCalls += 1;
          return jsonResponse(snapshotCalls === 1 ? snapshotAt(42, 7) : snapshotAt(55, 11));
        }
        if (url === "/api/v1/rooms/room_night_wire/events") {
          streamCursors.push(headerValue(init, "Last-Event-ID"));
          return streamCursors.length === 1 ? firstStream.response : secondStream.response;
        }
        throw new Error(`Unexpected request: ${url}`);
      };

      const apiClient = createApiClient({ fetchImplementation: fetchImpl });
      const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

      const { result, unmount } = renderHook(() =>
        useRoomStream({ roomId: "room_night_wire", apiClient, transport }),
      );

      await waitFor(() => expect(result.current.status).toBe("open"));
      expect(streamCursors).toEqual(["42"]);

      act(() => {
        firstStream.push(encodeResetFrame(reason));
      });

      await waitFor(() => expect(streamCursors).toEqual(["42", "55"]));
      await waitFor(() => expect(result.current.status).toBe("open"));
      expect(result.current.watermark).toBe(55);
      expect(result.current.lastResetReason).toBe(reason);
      expect(result.current.events).toEqual([]);
      expect(firstStream.cancelled()).toBe(true);

      unmount();
    },
  );

  it("detects client-side sequence gaps and converges via fresh snapshot before resuming SSE", async () => {
    const firstStream = createControlledSseStream();
    const secondStream = createControlledSseStream();
    const streamCursors: Array<string | null> = [];
    let snapshotCalls = 0;

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        return jsonResponse(snapshotCalls === 1 ? snapshotAt(42, 7) : snapshotAt(46, 9));
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCursors.push(headerValue(init, "Last-Event-ID"));
        return streamCursors.length === 1 ? firstStream.response : secondStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({ roomId: "room_night_wire", apiClient, transport }),
    );

    await waitFor(() => expect(result.current.status).toBe("open"));
    expect(result.current.watermark).toBe(42);

    // Jump from 42 straight to 45 -> client detects sequence gap.
    act(() => {
      firstStream.push(encodeDurableFrame(makeContributionEvent(45, "ctb_0045")));
    });

    await waitFor(() => expect(streamCursors).toEqual(["42", "46"]));
    expect(result.current.watermark).toBe(46);
    expect(result.current.lastResetReason).toBe("sequence_gap");
    expect(result.current.events).toEqual([]);

    unmount();
  });

  it("immediately discards cached state, refreshes roomsList, and stops reconnecting on reset(authorization_changed)", async () => {
    const stream = createControlledSseStream();
    let snapshotCalls = 0;
    let streamCalls = 0;
    let roomsListCalls = 0;
    const onRoomsRefreshed = vi.fn();
    const onAuthorizationLost = vi.fn();

    const fetchImpl: FetchImplementation = async (input) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        return jsonResponse(snapshotAt(42, 7));
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCalls += 1;
        return stream.response;
      }
      if (url === "/api/v1/rooms") {
        roomsListCalls += 1;
        return jsonResponse({ rooms: [] });
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result } = renderHook(() =>
      useRoomStream({
        roomId: "room_night_wire",
        apiClient,
        transport,
        onRoomsRefreshed,
        onAuthorizationLost,
      }),
    );

    await waitFor(() => expect(result.current.status).toBe("open"));
    expect(result.current.snapshot).not.toBeNull();
    expect(snapshotCalls).toBe(1);
    expect(streamCalls).toBe(1);

    act(() => {
      stream.push(encodeResetFrame("authorization_changed"));
    });

    await waitFor(() => expect(result.current.status).toBe("unauthorized"));
    await waitFor(() => expect(roomsListCalls).toBe(1));

    expect(result.current.snapshot).toBeNull();
    expect(result.current.events).toEqual([]);
    expect(result.current.watermark).toBeNull();
    expect(result.current.authorizationLost).toBe(true);
    expect(result.current.transportMode).toBe("stopped");
    expect(result.current.lastResetReason).toBe("authorization_changed");
    expect(result.current.availableRooms).toEqual({ rooms: [] });
    expect(onAuthorizationLost).toHaveBeenCalledWith("authorization_changed");
    expect(onRoomsRefreshed).toHaveBeenCalledWith({ rooms: [] });
    // Must NEVER retry snapshot_url or reconnect to the revoked room stream.
    expect(snapshotCalls).toBe(1);
    expect(streamCalls).toBe(1);
  });

  it.each([401, 403, 404] as const)(
    "discards cached state, refreshes roomsList, and halts retries when reset snapshot fails with HTTP %d",
    async (status) => {
      const stream = createControlledSseStream();
      let snapshotCalls = 0;
      let streamCalls = 0;
      const onRoomsRefreshed = vi.fn();
      const onAuthorizationLost = vi.fn();

      const fetchImpl: FetchImplementation = async (input) => {
        const url = String(input);
        if (url === "/api/v1/rooms/room_night_wire/snapshot") {
          snapshotCalls += 1;
          return snapshotCalls === 1 ? jsonResponse(snapshotAt(42, 7)) : problemResponse(status);
        }
        if (url === "/api/v1/rooms/room_night_wire/events") {
          streamCalls += 1;
          return stream.response;
        }
        if (url === "/api/v1/rooms") {
          return jsonResponse(GOLDEN_ROOMS);
        }
        throw new Error(`Unexpected request: ${url}`);
      };

      const apiClient = createApiClient({ fetchImplementation: fetchImpl });
      const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

      const { result } = renderHook(() =>
        useRoomStream({
          roomId: "room_night_wire",
          apiClient,
          transport,
          onRoomsRefreshed,
          onAuthorizationLost,
        }),
      );

      await waitFor(() => expect(result.current.status).toBe("open"));

      act(() => {
        stream.push(encodeResetFrame("replay_expired"));
      });

      await waitFor(() => expect(result.current.status).toBe("unauthorized"));
      await waitFor(() => expect(onRoomsRefreshed).toHaveBeenCalledWith(GOLDEN_ROOMS));

      expect(result.current.snapshot).toBeNull();
      expect(result.current.events).toEqual([]);
      expect(result.current.watermark).toBeNull();
      expect(result.current.transportMode).toBe("stopped");
      expect(result.current.authorizationLost).toBe(true);
      expect(snapshotCalls).toBe(2);
      expect(streamCalls).toBe(1);
      expect(onAuthorizationLost).toHaveBeenCalledOnce();
    },
  );

  it("terminates protected delivery and clears stale private content synchronously when authenticated identity changes to null", async () => {
    const ownerStream = createControlledSseStream();
    let streamCalls = 0;
    let snapshotCalls = 0;

    const fetchImpl: FetchImplementation = async (input) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        return jsonResponse(snapshotAt(42, 7));
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCalls += 1;
        return ownerStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });
    const onAuthorizationLost = vi.fn();

    const { result, rerender } = renderHook(
      ({ principalId }: { principalId: string | null }) =>
        useRoomStream({
          roomId: "room_night_wire",
          principalId,
          apiClient,
          transport,
          onAuthorizationLost,
        }),
      { initialProps: { principalId: "prn_owner_human" as string | null } },
    );

    await waitFor(() => expect(result.current.status).toBe("open"));
    expect(result.current.snapshot?.room.room_id).toBe("room_night_wire");

    // Sign out / clear authenticated identity -> immediate clearance and stream termination.
    rerender({ principalId: null });

    expect(result.current.snapshot).toBeNull();
    expect(result.current.events).toEqual([]);
    expect(result.current.watermark).toBeNull();
    expect(result.current.status).toBe("unauthorized");
    expect(result.current.transportMode).toBe("stopped");
    expect(ownerStream.cancelled()).toBe(true);
    expect(onAuthorizationLost).toHaveBeenCalledWith("identity_changed");
    expect(snapshotCalls).toBe(1);
    expect(streamCalls).toBe(1);
  });

  it("clears stale initialSnapshot/initialEvents and fetches a fresh snapshot on direct non-null principalId switch under React StrictMode", async () => {
    const staleOwnerSnapshot = snapshotAt(42, 7);
    const staleOwnerEvent = makeContributionEvent(43, "ctb_owner_private");
    const otherPrincipalSnapshot = snapshotAt(60, 12);
    const streams: ControlledSseStream[] = [];
    const streamCursors: Array<string | null> = [];
    let snapshotCalls = 0;

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        return jsonResponse(otherPrincipalSnapshot);
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCursors.push(headerValue(init, "Last-Event-ID"));
        const stream = createControlledSseStream();
        streams.push(stream);
        return stream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });
    const onAuthorizationLost = vi.fn();

    const { result, rerender, unmount } = renderHook(
      ({ principalId }: { principalId: string }) =>
        useRoomStream({
          roomId: "room_night_wire",
          principalId,
          apiClient,
          transport,
          initialSnapshot: staleOwnerSnapshot,
          initialEvents: [staleOwnerEvent],
          onAuthorizationLost,
        }),
      {
        initialProps: { principalId: "prn_owner_human" },
        wrapper: strictModeWrapper,
      },
    );

    await waitFor(() => expect(result.current.status).toBe("open"));
    expect(result.current.watermark).toBe(42);
    expect(snapshotCalls).toBe(0);

    // Switch directly to a different non-null principal while stale props are still present.
    rerender({ principalId: "prn_other_human" });

    // Stale owner snapshot and events must never be exposed after principal switch.
    expect(result.current.snapshot).toBeNull();
    expect(result.current.events).toEqual([]);
    expect(result.current.watermark).toBeNull();

    // Must fetch a fresh authorized snapshot under StrictMode instead of re-seeding stale watermark 42.
    await waitFor(() => expect(result.current.watermark).toBe(60));
    await waitFor(() => expect(result.current.status).toBe("open"));
    expect(snapshotCalls).toBeGreaterThanOrEqual(1);
    expect(streamCursors.at(-1)).toBe("60");
    expect(result.current.events).toEqual([]);
    expect(onAuthorizationLost).toHaveBeenCalledWith("identity_changed");

    unmount();
  });

  it("exhausts reconnect budget and enters 5s polling fallback on repeated HTTP 200 post-header EOF without frames", async () => {
    vi.useFakeTimers();

    const healthyStream = createControlledSseStream();
    let snapshotCalls = 0;
    let streamCalls = 0;

    const fetchImpl: FetchImplementation = async (input) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        return jsonResponse(snapshotCalls === 1 ? snapshotAt(42, 7) : snapshotAt(44, 8));
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCalls += 1;
        if (streamCalls <= 2) {
          // HTTP 200 text/event-stream that immediately closes with zero frames.
          const emptyEofStream = createControlledSseStream();
          emptyEofStream.close();
          return emptyEofStream.response;
        }
        return healthyStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({
        roomId: "room_night_wire",
        apiClient,
        transport,
        reconnectDelaysMs: [100],
      }),
    );

    // Initial snapshot + first HTTP 200 immediate-EOF stream -> schedules single 100ms reconnect.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(streamCalls).toBe(1);
    expect(result.current.status).toBe("connecting");

    // Second HTTP 200 immediate-EOF stream -> budget exhausted -> enters 5s polling fallback.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(streamCalls).toBe(2);
    expect(result.current.status).toBe("polling");
    expect(result.current.transportMode).toBe("polling");

    // At 5s poll succeeds and opens healthy stream.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(DEFAULT_POLLING_INTERVAL_MS);
    });
    expect(snapshotCalls).toBe(2);
    expect(streamCalls).toBe(3);
    expect(result.current.watermark).toBe(44);
    expect(result.current.status).toBe("open");

    unmount();
  });

  it("falls back to 5-second snapshot polling when SSE is unavailable and resumes SSE with the polled watermark", async () => {
    vi.useFakeTimers();

    const recoveredStream = createControlledSseStream();
    const streamCursors: Array<string | null> = [];
    let snapshotCalls = 0;
    let streamCalls = 0;
    const polledContribution: RoomSnapshot["contributions"][number] = {
      ...GOLDEN_SNAPSHOT.contributions[1]!,
      contribution_id: "ctb_polled_47",
      order: 4,
      title: "Polled convergence dispatch",
    };

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        if (snapshotCalls === 1) {
          return jsonResponse(snapshotAt(42, 7));
        }
        // Return a snapshot with a duplicate contribution entry to verify polling deduplication.
        return jsonResponse(snapshotAt(47, 9, [polledContribution, polledContribution]));
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCalls += 1;
        streamCursors.push(headerValue(init, "Last-Event-ID"));
        // Initial open + 1 reconnect attempt fail with 503; post-poll resume succeeds.
        if (streamCalls <= 2) {
          return problemResponse(503, "/api/v1/rooms/events");
        }
        return recoveredStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({
        roomId: "room_night_wire",
        apiClient,
        transport,
        reconnectDelaysMs: [100],
      }),
    );

    // Flush initial snapshot + first failed SSE attempt.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(snapshotCalls).toBe(1);
    expect(streamCalls).toBe(1);
    expect(streamCursors).toEqual(["42"]);

    // Advance past 100ms reconnect delay -> 2nd SSE attempt fails -> enters 5s polling fallback.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(streamCalls).toBe(2);
    expect(result.current.status).toBe("polling");
    expect(result.current.transportMode).toBe("polling");

    // Not yet 5s -> no poll yet.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4_900);
    });
    expect(snapshotCalls).toBe(1);

    // At 5,000ms -> polls snapshot (watermark 47), deduplicates, and reconnects SSE with Last-Event-ID: 47.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(snapshotCalls).toBe(2);
    expect(streamCalls).toBe(3);
    expect(streamCursors).toEqual(["42", "42", "47"]);
    expect(result.current.status).toBe("open");
    expect(result.current.transportMode).toBe("sse");
    expect(result.current.watermark).toBe(47);
    expect(result.current.snapshot?.contributions.map((c) => c.contribution_id)).toEqual([
      "ctb_0001",
      "ctb_0002",
      "ctb_0003",
      "ctb_polled_47",
    ]);

    unmount();
  });

  it("serializes concurrent snapshot refreshes across rapid SSE event bursts without overlapping requests", async () => {
    const stream = createControlledSseStream();
    let inFlightSnapshots = 0;
    let maxConcurrentSnapshots = 0;
    let snapshotCallCount = 0;
    let resolveSecondSnapshot: ((response: Response) => void) | null = null;

    const fetchImpl: FetchImplementation = async (input) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCallCount += 1;
        inFlightSnapshots += 1;
        maxConcurrentSnapshots = Math.max(maxConcurrentSnapshots, inFlightSnapshots);
        try {
          if (snapshotCallCount === 1) {
            return jsonResponse(snapshotAt(42, 7));
          }
          if (snapshotCallCount === 2) {
            return await new Promise<Response>((resolve) => {
              resolveSecondSnapshot = resolve;
            });
          }
          return jsonResponse(snapshotAt(45, 10));
        } finally {
          inFlightSnapshots -= 1;
        }
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        return stream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({ roomId: "room_night_wire", apiClient, transport }),
    );

    await waitFor(() => expect(result.current.status).toBe("open"));

    // Emit burst of 3 contiguous events (43, 44, 45) while snapshot fetch #2 is held open.
    act(() => {
      stream.push(
        encodeDurableFrame(makeContributionEvent(43, "ctb_0043")) +
          encodeDurableFrame(makeContributionEvent(44, "ctb_0044")) +
          encodeDurableFrame(makeContributionEvent(45, "ctb_0045")),
      );
    });

    await waitFor(() => expect(resolveSecondSnapshot).not.toBeNull());
    expect(maxConcurrentSnapshots).toBe(1);
    expect(snapshotCallCount).toBe(2);

    // Resolve fetch #2 with watermark 43 -> queued follow-up fetch #3 runs serially and converges to 45.
    act(() => {
      resolveSecondSnapshot?.(jsonResponse(snapshotAt(43, 8)));
    });

    await waitFor(() => expect(result.current.watermark).toBe(45));
    expect(maxConcurrentSnapshots).toBe(1);
    expect(snapshotCallCount).toBe(3);
    expect(result.current.events).toEqual([]);

    unmount();
  });

  it("preserves initialSnapshot seeding on initial sign-in and async hydration, blocks stale seeds across two-step sign-out/sign-in, and restores seeding after room switches", async () => {
    const generalSnapshot = structuredClone(GOLDEN_SNAPSHOT);
    generalSnapshot.room.room_id = "room_general";
    generalSnapshot.watermark.event_seq = 12;
    generalSnapshot.contributions = generalSnapshot.contributions.map((c) => ({
      ...c,
      room_id: "room_general",
    }));
    generalSnapshot.artifacts = generalSnapshot.artifacts.map((a) => ({
      ...a,
      room_id: "room_general",
    }));
    generalSnapshot.evidence = generalSnapshot.evidence.map((e) => ({
      ...e,
      room_id: "room_general",
    }));
    if (generalSnapshot.filing) {
      generalSnapshot.filing.room_id = "room_general";
    }

    const streamRequests: Array<{ url: string; lastEventId: string | null }> = [];
    let snapshotCalls = 0;

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      if (url.endsWith("/snapshot")) {
        snapshotCalls += 1;
        return jsonResponse(snapshotAt(snapshotCalls === 1 ? 60 : 75, 12 + snapshotCalls));
      }
      if (url.endsWith("/events")) {
        streamRequests.push({ url, lastEventId: headerValue(init, "Last-Event-ID") });
        return createControlledSseStream().response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });
    const onAuthorizationLost = vi.fn();

    // 1) Async auth hydration (undefined -> prn_owner_human) must NOT fire identity_changed and MUST seed initialSnapshot.
    const hydrationHook = renderHook(
      ({ principalId }: { principalId: string | undefined }) =>
        useRoomStream({
          roomId: "room_night_wire",
          principalId,
          apiClient,
          transport,
          initialSnapshot: snapshotAt(42, 7),
          onAuthorizationLost,
        }),
      { initialProps: { principalId: undefined as string | undefined } },
    );

    await waitFor(() => expect(hydrationHook.result.current.status).toBe("open"));
    hydrationHook.rerender({ principalId: "prn_owner_human" });
    await waitFor(() => expect(hydrationHook.result.current.status).toBe("open"));
    expect(hydrationHook.result.current.watermark).toBe(42);
    expect(snapshotCalls).toBe(0);
    expect(onAuthorizationLost).not.toHaveBeenCalled();
    hydrationHook.unmount();

    streamRequests.length = 0;

    // 2) Initial sign-in (null -> prn_owner_human), two-step sign-out/sign-in (prn_owner_human -> null -> prn_other_human),
    //    and subsequent room switch under prn_other_human.
    const { result, rerender, unmount } = renderHook(
      ({
        roomId,
        principalId,
        initialSnapshot,
      }: {
        roomId: string;
        principalId: string | null;
        initialSnapshot: RoomSnapshot | null;
      }) =>
        useRoomStream({
          roomId,
          principalId,
          apiClient,
          transport,
          initialSnapshot,
          onAuthorizationLost,
        }),
      {
        initialProps: {
          roomId: "room_night_wire",
          principalId: null as string | null,
          initialSnapshot: snapshotAt(42, 7) as RoomSnapshot | null,
        },
      },
    );

    expect(result.current.status).toBe("unauthorized");
    expect(onAuthorizationLost).not.toHaveBeenCalled();

    // Sign in: null -> prn_owner_human must NOT fire identity_changed and MUST seed initialSnapshot (watermark 42).
    rerender({
      roomId: "room_night_wire",
      principalId: "prn_owner_human",
      initialSnapshot: snapshotAt(42, 7),
    });

    await waitFor(() => expect(result.current.status).toBe("open"));
    expect(result.current.watermark).toBe(42);
    expect(snapshotCalls).toBe(0);
    expect(onAuthorizationLost).not.toHaveBeenCalled();
    expect(streamRequests[0]).toEqual({
      url: "/api/v1/rooms/room_night_wire/events",
      lastEventId: "42",
    });

    // Two-step sign-out (prn_owner_human -> null) then sign-in (null -> prn_other_human) on the same roomId
    // with stale initialSnapshot props still passed: MUST NOT leak watermark 42 and MUST fetch a fresh snapshot (60).
    rerender({
      roomId: "room_night_wire",
      principalId: null,
      initialSnapshot: snapshotAt(42, 7),
    });
    expect(result.current.status).toBe("unauthorized");
    expect(result.current.snapshot).toBeNull();
    expect(onAuthorizationLost).toHaveBeenCalledTimes(1);
    expect(onAuthorizationLost).toHaveBeenCalledWith("identity_changed");

    rerender({
      roomId: "room_night_wire",
      principalId: "prn_other_human",
      initialSnapshot: snapshotAt(42, 7),
    });
    expect(result.current.snapshot).toBeNull();
    expect(result.current.watermark).toBeNull();

    await waitFor(() => expect(result.current.watermark).toBe(60));
    expect(snapshotCalls).toBe(1);
    expect(onAuthorizationLost).toHaveBeenCalledTimes(1);
    expect(streamRequests.at(-1)).toEqual({
      url: "/api/v1/rooms/room_night_wire/events",
      lastEventId: "60",
    });

    // Later switching to a new room under prn_other_human can seed its fresh initialSnapshot cleanly.
    rerender({
      roomId: "room_general",
      principalId: "prn_other_human",
      initialSnapshot: generalSnapshot,
    });

    await waitFor(() => expect(result.current.watermark).toBe(12));
    expect(snapshotCalls).toBe(1);
    expect(streamRequests.at(-1)).toEqual({
      url: "/api/v1/rooms/room_general/events",
      lastEventId: "12",
    });

    unmount();
  });

  it("aborts in-flight event snapshot refreshes on SSE disconnect so they cannot cancel reconnect backoff", async () => {
    vi.useFakeTimers();

    const firstStream = createControlledSseStream();
    const secondStream = createControlledSseStream();
    let snapshotCalls = 0;
    let streamCalls = 0;
    let secondSnapshotSignal: AbortSignal | undefined;

    const fetchImpl: FetchImplementation = async (input, init) => {
      const url = String(input);
      if (url === "/api/v1/rooms/room_night_wire/snapshot") {
        snapshotCalls += 1;
        if (snapshotCalls === 1) {
          return jsonResponse(snapshotAt(42, 7));
        }
        secondSnapshotSignal = init?.signal ?? undefined;
        return await new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => {
            reject(new DOMException("Aborted", "AbortError"));
          });
        });
      }
      if (url === "/api/v1/rooms/room_night_wire/events") {
        streamCalls += 1;
        return streamCalls === 1 ? firstStream.response : secondStream.response;
      }
      throw new Error(`Unexpected request: ${url}`);
    };

    const apiClient = createApiClient({ fetchImplementation: fetchImpl });
    const transport = createFetchRoomStreamTransport({ fetchImplementation: fetchImpl });

    const { result, unmount } = renderHook(() =>
      useRoomStream({
        roomId: "room_night_wire",
        apiClient,
        transport,
        reconnectDelaysMs: [250],
      }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.status).toBe("open");

    // Push event 43 to start an in-flight snapshot refresh, then drop the SSE stream before it resolves.
    await act(async () => {
      firstStream.push(encodeDurableFrame(makeContributionEvent(43, "ctb_0043")));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(snapshotCalls).toBe(2);
    expect(secondSnapshotSignal?.aborted).toBe(false);

    await act(async () => {
      firstStream.error(new Error("transient socket reset"));
      await vi.advanceTimersByTimeAsync(0);
    });

    // In-flight refresh MUST be aborted and hook must remain in reconnect backoff (not prematurely in polling).
    expect(secondSnapshotSignal?.aborted).toBe(true);
    expect(result.current.status).toBe("connecting");
    expect(result.current.transportMode).toBe("sse");

    // Reconnect timer fires at 250ms and opens the second SSE stream.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(streamCalls).toBe(2);
    expect(result.current.status).toBe("open");

    unmount();
  });
});
