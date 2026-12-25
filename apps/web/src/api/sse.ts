import {
  ApiPayloadError,
  hasJsonObjectWithoutDuplicateKeys,
  parseProblemResponse,
  type Artifact,
  type ArtifactPublishedEvent,
  type Contribution,
  type ContributionCreatedEvent,
  type DissentItem,
  type EvidenceItem,
  type FetchImplementation,
  type Identifier,
  type Participant,
  type RoomEvent,
  type RoomEventCause,
  type RoomSnapshot,
  type RoomStreamHandlers,
  type RoomStreamHeartbeat,
  type RoomStreamReset,
  type RoomStreamResetReason,
  type RoomStreamSubscribeOptions,
  type RoomStreamSubscription,
  type RoomStreamTransport,
  type SubmissionFilingEvent,
  type VerdictArtifact,
} from "./client";

export const SSE_MEDIA_TYPE = "text/event-stream";
export const DEFAULT_POLLING_INTERVAL_MS = 5_000;
export const DEFAULT_HEARTBEAT_INTERVAL_MS = 15_000;
export const DEFAULT_RECONNECT_DELAYS_MS: readonly number[] = [250, 1_000, 2_500];
export const MAX_SSE_FRAME_BYTES = 256 * 1024;

const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const EVENT_ID_PATTERN = /^evt_[a-z0-9][a-z0-9_.-]*$/;
const REQUEST_ID_PATTERN = /^req_[a-z0-9][a-z0-9_.-]*$/;
const DECIMAL_CURSOR_PATTERN = /^[0-9]+$/;
const SNAPSHOT_URL_PATTERN = /^\/api\/v1\/rooms\/([a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*)\/snapshot$/;
const UTC_TIMESTAMP_PATTERN = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?Z$/;
const UTF8_ENCODER = new TextEncoder();

const HEARTBEAT_KEYS = ["at", "room_id"] as const;
const RESET_KEYS = ["required", "reason", "snapshot_url"] as const;
const ENVELOPE_KEYS = [
  "event_id",
  "room_id",
  "room_seq",
  "event_type",
  "entity_id",
  "entity_revision",
  "cause",
  "occurred_at",
  "payload",
] as const;
const SUBMISSION_FILING_PAYLOAD_KEYS = ["submission_id", "step_id", "label", "status"] as const;
const CONTRIBUTION_CREATED_REQUIRED_KEYS = [
  "contribution_id",
  "order",
  "author",
  "contribution_kind",
  "title",
  "summary",
  "status",
] as const;
const CONTRIBUTION_CREATED_OPTIONAL_KEYS = ["stance"] as const;
const ARTIFACT_PUBLISHED_REQUIRED_KEYS = [
  "artifact_id",
  "artifact_kind",
  "revision",
  "status",
] as const;
const ARTIFACT_PUBLISHED_OPTIONAL_KEYS = ["version"] as const;

export type ParsedSseFrame =
  | { readonly kind: "event"; readonly event: RoomEvent }
  | { readonly kind: "heartbeat"; readonly heartbeat: RoomStreamHeartbeat }
  | { readonly kind: "reset"; readonly reset: RoomStreamReset };

export interface SseFrameParser {
  push(chunk: string): readonly ParsedSseFrame[];
  finish(): readonly ParsedSseFrame[];
}

export interface FetchRoomStreamTransportOptions {
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly maxFrameBytes?: number;
}

export interface SnapshotConvergenceResult {
  readonly snapshot: RoomSnapshot;
  readonly applied: boolean;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasExactKeys(value: Record<string, unknown>, expected: readonly string[]): boolean {
  const keys = Object.keys(value);
  return keys.length === expected.length && expected.every((key) => Object.hasOwn(value, key));
}

function hasAllowedKeys(
  value: Record<string, unknown>,
  required: readonly string[],
  optional: readonly string[] = [],
): boolean {
  const allowed = new Set([...required, ...optional]);
  return (
    required.every((key) => Object.hasOwn(value, key)) &&
    Object.keys(value).every((key) => allowed.has(key))
  );
}

function isIdentifier(value: unknown): value is Identifier {
  return typeof value === "string" && IDENTIFIER_PATTERN.test(value);
}

function isPositiveSafeInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 1;
}

function isUtcTimestamp(value: unknown): value is string {
  if (typeof value !== "string") {
    return false;
  }
  const match = UTC_TIMESTAMP_PATTERN.exec(value);
  if (!match) {
    return false;
  }
  const [, yearText, monthText, dayText, hourText, minuteText, secondText] = match;
  const year = Number(yearText);
  const month = Number(monthText);
  const day = Number(dayText);
  const hour = Number(hourText);
  const minute = Number(minuteText);
  const second = Number(secondText);
  const leapYear = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const daysInMonth = [31, leapYear ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  return (
    month >= 1 &&
    month <= 12 &&
    day >= 1 &&
    day <= (daysInMonth[month - 1] ?? 0) &&
    hour <= 23 &&
    minute <= 59 &&
    second <= 59
  );
}

function isEventStreamMediaType(contentType: string | null): boolean {
  if (!contentType) {
    return false;
  }
  const semicolon = contentType.indexOf(";");
  const mediaType = (semicolon === -1 ? contentType : contentType.slice(0, semicolon)).trim();
  return mediaType.toLowerCase() === SSE_MEDIA_TYPE;
}

function isResetReason(value: unknown): value is RoomStreamResetReason {
  return (
    value === "replay_expired" ||
    value === "sequence_gap" ||
    value === "authorization_changed" ||
    value === "queue_overflow"
  );
}

function isEventCause(value: unknown): value is RoomEventCause {
  if (!isRecord(value) || !hasAllowedKeys(value, ["kind"], ["actor_principal_id", "request_id"])) {
    return false;
  }
  if (value.kind !== "submission" && value.kind !== "mutation" && value.kind !== "system") {
    return false;
  }
  if (
    value.actor_principal_id !== undefined &&
    value.actor_principal_id !== null &&
    !isIdentifier(value.actor_principal_id)
  ) {
    return false;
  }
  if (
    value.request_id !== undefined &&
    value.request_id !== null &&
    (typeof value.request_id !== "string" || !REQUEST_ID_PATTERN.test(value.request_id))
  ) {
    return false;
  }
  return true;
}

function isAuthorSummary(value: unknown): boolean {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(value, ["principal_id", "kind", "display_name"], ["handle"])
  ) {
    return false;
  }
  return (
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    (value.handle === undefined || typeof value.handle === "string")
  );
}

function parseJsonObjectStrict(rawData: string): Record<string, unknown> {
  if (!hasJsonObjectWithoutDuplicateKeys(rawData)) {
    throw new ApiPayloadError();
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawData);
  } catch {
    throw new ApiPayloadError();
  }
  if (!isRecord(parsed)) {
    throw new ApiPayloadError();
  }
  return parsed;
}

function parseHeartbeatFrame(
  expectedRoomId: Identifier,
  idField: string | null,
  rawData: string,
): ParsedSseFrame {
  if (idField !== null) {
    throw new ApiPayloadError();
  }
  const parsed = parseJsonObjectStrict(rawData);
  if (
    !hasExactKeys(parsed, HEARTBEAT_KEYS) ||
    !isUtcTimestamp(parsed.at) ||
    !isIdentifier(parsed.room_id) ||
    parsed.room_id !== expectedRoomId
  ) {
    throw new ApiPayloadError();
  }
  return {
    kind: "heartbeat",
    heartbeat: Object.freeze({
      at: parsed.at,
      room_id: parsed.room_id,
    }),
  };
}

function parseResetFrame(
  expectedRoomId: Identifier,
  idField: string | null,
  rawData: string,
): ParsedSseFrame {
  if (idField !== null) {
    throw new ApiPayloadError();
  }
  const parsed = parseJsonObjectStrict(rawData);
  if (
    !hasExactKeys(parsed, RESET_KEYS) ||
    parsed.required !== true ||
    !isResetReason(parsed.reason) ||
    typeof parsed.snapshot_url !== "string"
  ) {
    throw new ApiPayloadError();
  }
  const urlMatch = SNAPSHOT_URL_PATTERN.exec(parsed.snapshot_url);
  if (!urlMatch || urlMatch[1] !== expectedRoomId) {
    throw new ApiPayloadError();
  }
  return {
    kind: "reset",
    reset: Object.freeze({
      required: true,
      reason: parsed.reason,
      snapshot_url: parsed.snapshot_url,
    }),
  };
}

function parseDurableEventFrame(
  expectedRoomId: Identifier,
  eventName: string,
  idField: string | null,
  rawData: string,
): ParsedSseFrame {
  if (idField === null || !DECIMAL_CURSOR_PATTERN.test(idField)) {
    throw new ApiPayloadError();
  }
  const frameSeq = Number(idField);
  if (!Number.isSafeInteger(frameSeq) || frameSeq < 1 || String(frameSeq) !== idField) {
    throw new ApiPayloadError();
  }

  const parsed = parseJsonObjectStrict(rawData);
  if (
    !hasExactKeys(parsed, ENVELOPE_KEYS) ||
    typeof parsed.event_id !== "string" ||
    !EVENT_ID_PATTERN.test(parsed.event_id) ||
    !isIdentifier(parsed.room_id) ||
    parsed.room_id !== expectedRoomId ||
    !isPositiveSafeInteger(parsed.room_seq) ||
    parsed.room_seq !== frameSeq ||
    parsed.event_type !== eventName ||
    !isIdentifier(parsed.entity_id) ||
    !isPositiveSafeInteger(parsed.entity_revision) ||
    !isEventCause(parsed.cause) ||
    !isUtcTimestamp(parsed.occurred_at) ||
    !isRecord(parsed.payload)
  ) {
    throw new ApiPayloadError();
  }

  const payload = parsed.payload;

  if (eventName === "submission.filing") {
    if (
      !hasExactKeys(payload, SUBMISSION_FILING_PAYLOAD_KEYS) ||
      !isIdentifier(payload.submission_id) ||
      payload.submission_id !== parsed.entity_id ||
      !isIdentifier(payload.step_id) ||
      typeof payload.label !== "string" ||
      (payload.status !== "pending" &&
        payload.status !== "active" &&
        payload.status !== "complete" &&
        payload.status !== "skipped")
    ) {
      throw new ApiPayloadError();
    }
    const event: SubmissionFilingEvent = {
      event_id: parsed.event_id,
      room_id: parsed.room_id,
      room_seq: parsed.room_seq,
      event_type: "submission.filing",
      entity_id: parsed.entity_id,
      entity_revision: parsed.entity_revision,
      cause: parsed.cause,
      occurred_at: parsed.occurred_at,
      payload: {
        submission_id: payload.submission_id,
        step_id: payload.step_id,
        label: payload.label,
        status: payload.status,
      },
    };
    return { kind: "event", event };
  }

  if (eventName === "contribution.created") {
    if (
      !hasAllowedKeys(
        payload,
        CONTRIBUTION_CREATED_REQUIRED_KEYS,
        CONTRIBUTION_CREATED_OPTIONAL_KEYS,
      ) ||
      !isIdentifier(payload.contribution_id) ||
      payload.contribution_id !== parsed.entity_id ||
      !isPositiveSafeInteger(payload.order) ||
      !isAuthorSummary(payload.author) ||
      (payload.contribution_kind !== "message" &&
        payload.contribution_kind !== "dispatch" &&
        payload.contribution_kind !== "synthesis") ||
      typeof payload.title !== "string" ||
      typeof payload.summary !== "string" ||
      (payload.status !== "filing" &&
        payload.status !== "filed" &&
        payload.status !== "superseded") ||
      (payload.stance !== undefined &&
        payload.stance !== null &&
        payload.stance !== "supports" &&
        payload.stance !== "challenges" &&
        payload.stance !== "neutral")
    ) {
      throw new ApiPayloadError();
    }
    const event: ContributionCreatedEvent = {
      event_id: parsed.event_id,
      room_id: parsed.room_id,
      room_seq: parsed.room_seq,
      event_type: "contribution.created",
      entity_id: parsed.entity_id,
      entity_revision: parsed.entity_revision,
      cause: parsed.cause,
      occurred_at: parsed.occurred_at,
      payload: {
        contribution_id: payload.contribution_id,
        order: payload.order,
        author: payload.author as ContributionCreatedEvent["payload"]["author"],
        contribution_kind: payload.contribution_kind,
        title: payload.title,
        summary: payload.summary,
        status: payload.status,
        ...(payload.stance !== undefined ? { stance: payload.stance } : {}),
      },
    };
    return { kind: "event", event };
  }

  if (eventName === "artifact.published") {
    if (
      !hasAllowedKeys(
        payload,
        ARTIFACT_PUBLISHED_REQUIRED_KEYS,
        ARTIFACT_PUBLISHED_OPTIONAL_KEYS,
      ) ||
      !isIdentifier(payload.artifact_id) ||
      payload.artifact_id !== parsed.entity_id ||
      (payload.artifact_kind !== "briefing" &&
        payload.artifact_kind !== "mandate" &&
        payload.artifact_kind !== "book" &&
        payload.artifact_kind !== "ledger" &&
        payload.artifact_kind !== "verdict" &&
        payload.artifact_kind !== "watchlist") ||
      !isPositiveSafeInteger(payload.revision) ||
      payload.revision !== parsed.entity_revision ||
      (payload.version !== undefined &&
        payload.version !== null &&
        !isPositiveSafeInteger(payload.version)) ||
      (payload.status !== "current" && payload.status !== "superseded")
    ) {
      throw new ApiPayloadError();
    }
    const event: ArtifactPublishedEvent = {
      event_id: parsed.event_id,
      room_id: parsed.room_id,
      room_seq: parsed.room_seq,
      event_type: "artifact.published",
      entity_id: parsed.entity_id,
      entity_revision: parsed.entity_revision,
      cause: parsed.cause,
      occurred_at: parsed.occurred_at,
      payload: {
        artifact_id: payload.artifact_id,
        artifact_kind: payload.artifact_kind,
        revision: payload.revision,
        ...(payload.version !== undefined ? { version: payload.version } : {}),
        status: payload.status,
      },
    };
    return { kind: "event", event };
  }

  throw new ApiPayloadError();
}

/**
 * Incremental blank-line-terminated SSE frame parser for `terminalq-sse-v1`.
 * Ignores `:` comment lines, enforces UTF-8 frame byte bounds, and validates
 * every durable event, `heartbeat`, and `reset` frame against `contracts/events.yaml`.
 */
export function createSseFrameParser(
  expectedRoomId: Identifier,
  maxFrameBytes: number = MAX_SSE_FRAME_BYTES,
): SseFrameParser {
  if (!IDENTIFIER_PATTERN.test(expectedRoomId)) {
    throw new RangeError("Invalid room identifier");
  }

  let lineBuffer = "";
  let pendingCarriageReturn = false;
  let frameBytes = 0;
  let frameId: string | null = null;
  let frameEvent: string | null = null;
  let frameData: string | null = null;
  let hasFrameField = false;

  function resetFrameState(): void {
    frameBytes = 0;
    frameId = null;
    frameEvent = null;
    frameData = null;
    hasFrameField = false;
  }

  function dispatchFrame(): ParsedSseFrame | null {
    if (!hasFrameField) {
      resetFrameState();
      return null;
    }
    const idField = frameId;
    const eventField = frameEvent;
    const dataField = frameData;
    resetFrameState();

    if (eventField === null || dataField === null) {
      throw new ApiPayloadError();
    }
    if (eventField === "heartbeat") {
      return parseHeartbeatFrame(expectedRoomId, idField, dataField);
    }
    if (eventField === "reset") {
      return parseResetFrame(expectedRoomId, idField, dataField);
    }
    return parseDurableEventFrame(expectedRoomId, eventField, idField, dataField);
  }

  function processLine(line: string, frames: ParsedSseFrame[]): void {
    if (line.length === 0) {
      const frame = dispatchFrame();
      if (frame !== null) {
        frames.push(frame);
      }
      return;
    }

    if (line.startsWith(":")) {
      return;
    }

    frameBytes += UTF8_ENCODER.encode(line).byteLength + 1;
    if (frameBytes > maxFrameBytes) {
      resetFrameState();
      throw new ApiPayloadError();
    }

    const colonIndex = line.indexOf(":");
    if (colonIndex <= 0) {
      throw new ApiPayloadError();
    }
    const fieldName = line.slice(0, colonIndex);
    let fieldValue = line.slice(colonIndex + 1);
    if (fieldValue.startsWith(" ")) {
      fieldValue = fieldValue.slice(1);
    }

    hasFrameField = true;
    if (fieldName === "id") {
      if (frameId !== null) {
        throw new ApiPayloadError();
      }
      frameId = fieldValue;
      return;
    }
    if (fieldName === "event") {
      if (frameEvent !== null) {
        throw new ApiPayloadError();
      }
      frameEvent = fieldValue;
      return;
    }
    if (fieldName === "data") {
      if (frameData !== null) {
        throw new ApiPayloadError();
      }
      frameData = fieldValue;
      return;
    }

    throw new ApiPayloadError();
  }

  return {
    push(chunk: string): readonly ParsedSseFrame[] {
      const frames: ParsedSseFrame[] = [];
      let index = 0;

      if (pendingCarriageReturn) {
        pendingCarriageReturn = false;
        if (chunk.length > 0 && chunk[0] === "\n") {
          index = 1;
        }
      }

      while (index < chunk.length) {
        const char = chunk[index];
        if (char === "\r" || char === "\n") {
          if (char === "\r") {
            if (index + 1 < chunk.length) {
              if (chunk[index + 1] === "\n") {
                index += 1;
              }
            } else {
              pendingCarriageReturn = true;
            }
          }
          const completedLine = lineBuffer;
          lineBuffer = "";
          processLine(completedLine, frames);
        } else {
          lineBuffer += char;
          if (frameBytes + UTF8_ENCODER.encode(lineBuffer).byteLength > maxFrameBytes) {
            lineBuffer = "";
            resetFrameState();
            throw new ApiPayloadError();
          }
        }
        index += 1;
      }

      return frames;
    },

    finish(): readonly ParsedSseFrame[] {
      // Blank-line-terminated frames only: discard any incomplete trailing frame at EOF.
      lineBuffer = "";
      pendingCarriageReturn = false;
      resetFrameState();
      return [];
    },
  };
}

function deduplicateById<T>(
  items: readonly T[],
  getId: (item: T) => string,
  getRevision?: (item: T) => number,
): T[] {
  const indexById = new Map<string, number>();
  const result: T[] = [];
  for (const item of items) {
    const id = getId(item);
    const existingIndex = indexById.get(id);
    if (existingIndex === undefined) {
      indexById.set(id, result.length);
      result.push(item);
    } else if (getRevision) {
      const existing = result[existingIndex];
      if (existing !== undefined && getRevision(item) >= getRevision(existing)) {
        result[existingIndex] = item;
      }
    }
  }
  return result;
}

function deduplicateVerdictDissent(artifact: VerdictArtifact): VerdictArtifact {
  const dissent = deduplicateById<DissentItem>(artifact.dissent, (item) => item.dissent_id);
  return dissent.length === artifact.dissent.length ? artifact : { ...artifact, dissent };
}

/**
 * Deduplicates visible room snapshot collections by canonical contract keys
 * (`contribution_id`, `artifact_id`, `evidence_id`, `dissent_id`, and `principal_id`)
 * while preserving authoritative server order.
 */
export function deduplicateRoomSnapshot(snapshot: RoomSnapshot): RoomSnapshot {
  const participants = deduplicateById<Participant>(
    snapshot.participants,
    (participant) => participant.principal_id,
  );
  const contributions = deduplicateById<Contribution>(
    snapshot.contributions,
    (contribution) => contribution.contribution_id,
    (contribution) => contribution.revision,
  );
  const artifacts = deduplicateById<Artifact>(
    snapshot.artifacts,
    (artifact) => artifact.artifact_id,
    (artifact) => artifact.revision,
  ).map((artifact) =>
    artifact.kind === "verdict" ? deduplicateVerdictDissent(artifact) : artifact,
  );
  const evidence = deduplicateById<EvidenceItem>(
    snapshot.evidence,
    (item) => item.evidence_id,
  );

  return {
    ...snapshot,
    participants,
    contributions,
    artifacts,
    evidence,
  };
}

/**
 * Monotonic snapshot convergence per `contracts/events.yaml`:
 * rejects cross-room snapshots and discards stale snapshots whose
 * `watermark.event_seq` (or `revision` at an equal watermark) would regress state.
 */
export function convergeRoomSnapshot(
  current: RoomSnapshot | null,
  incoming: RoomSnapshot,
): SnapshotConvergenceResult {
  const normalizedIncoming = deduplicateRoomSnapshot(incoming);
  if (current === null) {
    return { snapshot: normalizedIncoming, applied: true };
  }
  if (normalizedIncoming.room.room_id !== current.room.room_id) {
    return { snapshot: current, applied: false };
  }
  if (normalizedIncoming.watermark.event_seq < current.watermark.event_seq) {
    return { snapshot: current, applied: false };
  }
  if (
    normalizedIncoming.watermark.event_seq === current.watermark.event_seq &&
    normalizedIncoming.revision < current.revision
  ) {
    return { snapshot: current, applied: false };
  }
  return { snapshot: normalizedIncoming, applied: true };
}

function eventEntityKey(event: RoomEvent): string {
  switch (event.event_type) {
    case "submission.filing":
      return `submission.filing:${event.payload.submission_id}:${event.payload.step_id}`;
    case "contribution.created":
      return `contribution.created:${event.payload.contribution_id}`;
    case "artifact.published":
      return `artifact.published:${event.payload.artifact_id}`;
  }
}

/**
 * Appends a durable room event while suppressing stale events (`room_seq <= minWatermark`),
 * duplicate `event_id` / `room_seq`, and duplicate entity notifications at equal or lower revision.
 */
export function mergeRoomEvent(
  currentEvents: readonly RoomEvent[],
  incoming: RoomEvent,
  minWatermark: number = 0,
): readonly RoomEvent[] {
  if (incoming.room_seq <= minWatermark) {
    return currentEvents;
  }
  if (
    currentEvents.some(
      (existing) =>
        existing.event_id === incoming.event_id || existing.room_seq === incoming.room_seq,
    )
  ) {
    return currentEvents;
  }
  const incomingKey = eventEntityKey(incoming);
  const existingEntityIndex = currentEvents.findIndex(
    (existing) => eventEntityKey(existing) === incomingKey,
  );
  if (existingEntityIndex >= 0) {
    const existing = currentEvents[existingEntityIndex];
    if (existing !== undefined && incoming.entity_revision <= existing.entity_revision) {
      return currentEvents;
    }
    const next = [...currentEvents];
    next[existingEntityIndex] = incoming;
    return next;
  }
  return [...currentEvents, incoming];
}

function buildEventsUrl(baseUrl: string, roomId: Identifier): string {
  return `${baseUrl.replace(/\/$/, "")}/rooms/${roomId}/events`;
}

function isAbortLikeError(error: unknown, signal: AbortSignal): boolean {
  if (signal.aborted) {
    return true;
  }
  return error instanceof DOMException && error.name === "AbortError";
}

/**
 * Fetch-based SSE transport implementing `terminalq-sse-v1`.
 * Uses `fetch` with `credentials: "same-origin"` and `Last-Event-ID` headers so
 * HttpOnly session cookies and custom replay headers work on every request.
 */
export function createFetchRoomStreamTransport(
  options: FetchRoomStreamTransportOptions = {},
): RoomStreamTransport {
  const baseUrl = options.baseUrl ?? "/api/v1";
  const request = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);
  const maxFrameBytes = options.maxFrameBytes ?? MAX_SSE_FRAME_BYTES;

  return {
    subscribe(
      roomId: string,
      handlers: RoomStreamHandlers,
      subscribeOptions?: RoomStreamSubscribeOptions,
    ): RoomStreamSubscription {
      if (!IDENTIFIER_PATTERN.test(roomId)) {
        throw new RangeError("Invalid room identifier");
      }

      const lastEventId = subscribeOptions?.lastEventId;
      if (
        lastEventId !== undefined &&
        lastEventId !== null &&
        (!Number.isSafeInteger(lastEventId) || lastEventId < 0)
      ) {
        throw new RangeError("Invalid Last-Event-ID cursor");
      }

      const controller = new AbortController();
      let closed = false;
      let activeReader: ReadableStreamDefaultReader<Uint8Array> | null = null;

      function cancelReader(): void {
        const reader = activeReader;
        activeReader = null;
        if (reader) {
          try {
            void Promise.resolve(reader.cancel()).catch(() => undefined);
          } catch {
            // Cancellation errors must not mask shutdown or reset handling.
          }
        }
      }

      const headers: Record<string, string> = {
        Accept: `${SSE_MEDIA_TYPE}, application/problem+json`,
      };
      if (lastEventId !== undefined && lastEventId !== null) {
        headers["Last-Event-ID"] = String(lastEventId);
      }

      void (async () => {
        try {
          const response = await request(buildEventsUrl(baseUrl, roomId), {
            method: "GET",
            credentials: "same-origin",
            cache: "no-store",
            headers,
            signal: controller.signal,
          });

          if (closed || controller.signal.aborted) {
            return;
          }

          if (!response.ok) {
            const error = await parseProblemResponse(response);
            if (!closed && !controller.signal.aborted) {
              handlers.onError(error);
            }
            return;
          }

          const contentType =
            response.headers && typeof response.headers.get === "function"
              ? response.headers.get("content-type")
              : null;
          if (!isEventStreamMediaType(contentType)) {
            if (response.body && typeof response.body.getReader === "function") {
              activeReader = response.body.getReader();
              cancelReader();
            }
            if (!closed && !controller.signal.aborted) {
              handlers.onError(new ApiPayloadError());
            }
            return;
          }

          handlers.onOpen();

          const parser = createSseFrameParser(roomId, maxFrameBytes);
          const dispatchFrames = (frames: readonly ParsedSseFrame[]): boolean => {
            for (const frame of frames) {
              if (closed || controller.signal.aborted) {
                return true;
              }
              if (frame.kind === "heartbeat") {
                handlers.onHeartbeat?.(frame.heartbeat);
              } else if (frame.kind === "reset") {
                closed = true;
                cancelReader();
                controller.abort();
                handlers.onReset?.(frame.reset);
                return true;
              } else {
                handlers.onEvent(frame.event);
              }
            }
            return false;
          };

          if (response.body && typeof response.body.getReader === "function") {
            const reader = response.body.getReader();
            activeReader = reader;
            const decoder = new TextDecoder("utf-8");

            while (!closed && !controller.signal.aborted) {
              const { done, value } = await reader.read();
              if (done) {
                break;
              }
              if (closed || controller.signal.aborted) {
                break;
              }
              const chunk = decoder.decode(value, { stream: true });
              if (dispatchFrames(parser.push(chunk))) {
                return;
              }
            }

            if (!closed && !controller.signal.aborted) {
              const trailing = decoder.decode();
              if (trailing.length > 0 && dispatchFrames(parser.push(trailing))) {
                return;
              }
              parser.finish();
              activeReader = null;
              handlers.onClose?.();
            }
            return;
          }

          const rawText = await response.text();
          if (closed || controller.signal.aborted) {
            return;
          }
          if (dispatchFrames(parser.push(rawText))) {
            return;
          }
          parser.finish();
          if (!closed && !controller.signal.aborted) {
            handlers.onClose?.();
          }
        } catch (error) {
          cancelReader();
          if (closed || isAbortLikeError(error, controller.signal)) {
            return;
          }
          handlers.onError(
            error instanceof Error ? error : new Error("Room event stream disconnected"),
          );
        }
      })();

      return {
        close(): void {
          if (closed) {
            return;
          }
          closed = true;
          cancelReader();
          controller.abort();
        },
      };
    },
  };
}
