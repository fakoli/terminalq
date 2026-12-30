import {
  ApiPayloadError,
  ApiResponseError,
  IDENTIFIER_PATTERN,
  UTF8_ENCODER,
  hasAllowedKeys,
  hasExactKeys,
  hasJsonObjectWithoutDuplicateKeys,
  hasMediaType,
  isIdentifier,
  isPrincipalSummary,
  isRecord,
  isSafeIntegerAtLeast,
  isUtcTimestamp,
  parseProblemResponse,
  type Artifact,
  type ArtifactPublishedEvent,
  type Contribution,
  type ContributionCreatedEvent,
  type DissentItem,
  type EvidenceItem,
  type FetchImplementation,
  type Identifier,
  type MandateUpdatedEvent,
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

const EVENT_ID_PATTERN = /^evt_[a-z0-9][a-z0-9_.-]*$/;
const REQUEST_ID_PATTERN = /^req_[a-z0-9][a-z0-9_.-]*$/;
export const DECIMAL_CURSOR_PATTERN = /^[0-9]+$/;
const SNAPSHOT_URL_PATTERN = /^\/api\/v1\/rooms\/([a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*)\/snapshot$/;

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
const MANDATE_UPDATED_REQUIRED_KEYS = [
  "artifact_id",
  "revision",
  "risk_band",
  "horizon",
  "coverage",
  "summary",
  "rebrief_status",
] as const;
const MANDATE_UPDATED_OPTIONAL_KEYS = [
  "superseded_artifact_id",
  "briefing_artifact_id",
] as const;

export interface RawSseFrame {
  readonly id: string | null;
  readonly event: string;
  readonly data: string;
}

export interface RawSseFrameParser {
  push(chunk: string): readonly RawSseFrame[];
  finish(): readonly RawSseFrame[];
}

export type ParsedSseFrame =
  | { readonly kind: "event"; readonly event: RoomEvent }
  | { readonly kind: "heartbeat"; readonly heartbeat: RoomStreamHeartbeat }
  | { readonly kind: "reset"; readonly reset: RoomStreamReset };

export interface SseFrameParser {
  push(chunk: string): readonly ParsedSseFrame[];
  finish(): readonly ParsedSseFrame[];
}

export interface BoundedSseStreamHandlers {
  readonly onOpen: () => void;
  readonly onFrame: (frame: RawSseFrame, close: () => void) => boolean | void;
  readonly onClose?: () => void;
  readonly onError: (error: Error) => void;
}

export interface BoundedSseStreamOptions {
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly maxFrameBytes?: number;
  readonly lastEventId?: number | null;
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

export function parseHeartbeatFrame(
  expectedRoomId: Identifier,
  idField: string | null,
  rawData: string,
): { readonly kind: "heartbeat"; readonly heartbeat: RoomStreamHeartbeat } {
  if (idField !== null) {
    throw new ApiPayloadError();
  }
  const parsed = parseJsonObjectStrict(rawData);
  if (
    !hasExactKeys(parsed, HEARTBEAT_KEYS) ||
    typeof parsed.at !== "string" ||
    !isUtcTimestamp(parsed.at) ||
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

export function parseResetFrame(
  expectedRoomId: Identifier,
  idField: string | null,
  rawData: string,
): { readonly kind: "reset"; readonly reset: RoomStreamReset } {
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

export function parseDurableEventEnvelope(
  expectedRoomId: Identifier,
  eventName: string,
  idField: string | null,
  rawData: string,
) {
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
    parsed.room_id !== expectedRoomId ||
    parsed.room_seq !== frameSeq ||
    parsed.event_type !== eventName ||
    !isIdentifier(parsed.entity_id) ||
    !isSafeIntegerAtLeast(parsed.entity_revision, 1) ||
    !isEventCause(parsed.cause) ||
    typeof parsed.occurred_at !== "string" ||
    !isUtcTimestamp(parsed.occurred_at) ||
    !isRecord(parsed.payload)
  ) {
    throw new ApiPayloadError();
  }

  return {
    event_type: eventName,
    payload: parsed.payload,
    event_id: parsed.event_id,
    room_id: parsed.room_id,
    room_seq: parsed.room_seq,
    entity_id: parsed.entity_id,
    entity_revision: parsed.entity_revision,
    cause: parsed.cause,
    occurred_at: parsed.occurred_at,
  };
}

function parseDurableEventFrame(
  expectedRoomId: Identifier,
  eventName: string,
  idField: string | null,
  rawData: string,
): ParsedSseFrame {
  const { payload, ...envelopeBase } = parseDurableEventEnvelope(
    expectedRoomId, eventName, idField, rawData,
  );

  if (eventName === "submission.filing") {
    if (
      !hasExactKeys(payload, SUBMISSION_FILING_PAYLOAD_KEYS) ||
      payload.submission_id !== envelopeBase.entity_id ||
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
      ...envelopeBase,
      event_type: "submission.filing",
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
      payload.contribution_id !== envelopeBase.entity_id ||
      !isSafeIntegerAtLeast(payload.order, 1) ||
      !isPrincipalSummary(payload.author) ||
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
      ...envelopeBase,
      event_type: "contribution.created",
      payload: {
        contribution_id: payload.contribution_id,
        order: payload.order,
        author: payload.author,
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
      payload.artifact_id !== envelopeBase.entity_id ||
      (payload.artifact_kind !== "briefing" &&
        payload.artifact_kind !== "mandate" &&
        payload.artifact_kind !== "book" &&
        payload.artifact_kind !== "ledger" &&
        payload.artifact_kind !== "verdict" &&
        payload.artifact_kind !== "watchlist") ||
      payload.revision !== envelopeBase.entity_revision ||
      (payload.version !== undefined &&
        payload.version !== null &&
        !isSafeIntegerAtLeast(payload.version, 1)) ||
      (payload.status !== "current" && payload.status !== "superseded")
    ) {
      throw new ApiPayloadError();
    }
    const event: ArtifactPublishedEvent = {
      ...envelopeBase,
      event_type: "artifact.published",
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

  if (eventName === "mandate.updated") {
    if (
      !hasAllowedKeys(
        payload,
        MANDATE_UPDATED_REQUIRED_KEYS,
        MANDATE_UPDATED_OPTIONAL_KEYS,
      ) ||
      payload.artifact_id !== envelopeBase.entity_id ||
      payload.revision !== envelopeBase.entity_revision ||
      typeof payload.risk_band !== "string" ||
      payload.risk_band.length < 1 ||
      payload.risk_band.length > 64 ||
      typeof payload.horizon !== "string" ||
      payload.horizon.length < 1 ||
      payload.horizon.length > 64 ||
      typeof payload.coverage !== "string" ||
      payload.coverage.length < 1 ||
      payload.coverage.length > 64 ||
      typeof payload.summary !== "string" ||
      payload.summary.length < 1 ||
      (payload.rebrief_status !== "queued" && payload.rebrief_status !== "completed") ||
      (payload.superseded_artifact_id !== undefined &&
        payload.superseded_artifact_id !== null &&
        !isIdentifier(payload.superseded_artifact_id)) ||
      (payload.briefing_artifact_id !== undefined &&
        payload.briefing_artifact_id !== null &&
        !isIdentifier(payload.briefing_artifact_id))
    ) {
      throw new ApiPayloadError();
    }
    const event: MandateUpdatedEvent = {
      ...envelopeBase,
      event_type: "mandate.updated",
      payload: {
        artifact_id: payload.artifact_id,
        revision: payload.revision,
        risk_band: payload.risk_band,
        horizon: payload.horizon,
        coverage: payload.coverage,
        summary: payload.summary,
        rebrief_status: payload.rebrief_status,
        ...(payload.superseded_artifact_id !== undefined
          ? { superseded_artifact_id: payload.superseded_artifact_id }
          : {}),
        ...(payload.briefing_artifact_id !== undefined
          ? { briefing_artifact_id: payload.briefing_artifact_id }
          : {}),
      },
    };
    return { kind: "event", event };
  }

  throw new ApiPayloadError();
}

function assertValidMaxFrameBytes(maxFrameBytes: number): void {
  if (!Number.isSafeInteger(maxFrameBytes) || maxFrameBytes <= 0) {
    throw new RangeError("Invalid maxFrameBytes bound");
  }
}

/**
 * Low-level linear-time, byte-bounded blank-line-terminated SSE frame parser.
 * Ignores `:` comment lines, enforces `maxFrameBytes`, and rejects duplicate or
 * unknown SSE fields before event-specific payload validation.
 */
export function createRawSseFrameParser(
  maxFrameBytes: number = MAX_SSE_FRAME_BYTES,
): RawSseFrameParser {
  assertValidMaxFrameBytes(maxFrameBytes);

  let lineBuffer = "";
  let lineBytes = 0;
  let pendingCarriageReturn = false;
  let frameBytes = 0;
  let frameId: string | null = null;
  let frameEvent: string | null = null;
  let frameData: string | null = null;

  function resetFrameState(): void {
    frameBytes = 0;
    frameId = null;
    frameEvent = null;
    frameData = null;
  }

  function dispatchFrame(): RawSseFrame | null {
    if (frameId === null && frameEvent === null && frameData === null) {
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
    return {
      id: idField,
      event: eventField,
      data: dataField,
    };
  }

  function processLine(line: string, completedLineBytes: number, frames: RawSseFrame[]): void {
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

    frameBytes += completedLineBytes + 1;

    const colonIndex = line.indexOf(":");
    if (colonIndex <= 0) {
      throw new ApiPayloadError();
    }
    const fieldName = line.slice(0, colonIndex);
    let fieldValue = line.slice(colonIndex + 1);
    if (fieldValue.startsWith(" ")) {
      fieldValue = fieldValue.slice(1);
    }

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

  function appendSegment(segment: string): void {
    if (segment.length === 0) {
      return;
    }
    const segmentBytes = UTF8_ENCODER.encode(segment).byteLength;
    lineBytes += segmentBytes;
    const isCommentLine =
      lineBuffer.length > 0 ? lineBuffer.startsWith(":") : segment.startsWith(":");
    const projectedBytes = isCommentLine ? lineBytes + 1 : frameBytes + lineBytes + 1;
    if (projectedBytes > maxFrameBytes) {
      lineBuffer = "";
      lineBytes = 0;
      resetFrameState();
      throw new ApiPayloadError();
    }
    lineBuffer += segment;
  }

  return {
    push(chunk: string): readonly RawSseFrame[] {
      if (chunk.length === 0) {
        return [];
      }

      const frames: RawSseFrame[] = [];
      let index = 0;

      if (pendingCarriageReturn) {
        pendingCarriageReturn = false;
        if (chunk[0] === "\n") {
          index = 1;
        }
      }

      const lineBreakPattern = /\r|\n/g;
      lineBreakPattern.lastIndex = index;

      while (index < chunk.length) {
        const match = lineBreakPattern.exec(chunk);
        if (!match) {
          appendSegment(chunk.slice(index));
          break;
        }
        const breakIndex = match.index;
        appendSegment(chunk.slice(index, breakIndex));

        const completedLine = lineBuffer;
        const completedLineBytes = lineBytes;
        lineBuffer = "";
        lineBytes = 0;

        if (chunk[breakIndex] === "\r") {
          if (breakIndex + 1 < chunk.length) {
            if (chunk[breakIndex + 1] === "\n") {
              index = breakIndex + 2;
            } else {
              index = breakIndex + 1;
            }
          } else {
            pendingCarriageReturn = true;
            index = breakIndex + 1;
          }
        } else {
          index = breakIndex + 1;
        }

        lineBreakPattern.lastIndex = index;
        processLine(completedLine, completedLineBytes, frames);
      }

      return frames;
    },

    finish(): readonly RawSseFrame[] {
      // Blank-line-terminated frames only: discard any incomplete trailing frame at EOF.
      lineBuffer = "";
      lineBytes = 0;
      pendingCarriageReturn = false;
      resetFrameState();
      return [];
    },
  };
}

function parseRoomSseFrame(expectedRoomId: Identifier, raw: RawSseFrame): ParsedSseFrame {
  if (raw.event === "heartbeat") {
    return parseHeartbeatFrame(expectedRoomId, raw.id, raw.data);
  }
  if (raw.event === "reset") {
    return parseResetFrame(expectedRoomId, raw.id, raw.data);
  }
  return parseDurableEventFrame(expectedRoomId, raw.event, raw.id, raw.data);
}

/**
 * Incremental blank-line-terminated SSE frame parser for `terminalq-sse-v1`.
 * Ignores `:` comment lines, enforces linear-time UTF-8 frame byte bounds, and validates
 * every durable event, `heartbeat`, and `reset` frame against `contracts/events.yaml`.
 */
export function createSseFrameParser(
  expectedRoomId: Identifier,
  maxFrameBytes: number = MAX_SSE_FRAME_BYTES,
): SseFrameParser {
  if (!IDENTIFIER_PATTERN.test(expectedRoomId)) {
    throw new RangeError("Invalid room identifier");
  }

  const rawParser = createRawSseFrameParser(maxFrameBytes);

  return {
    push(chunk: string): readonly ParsedSseFrame[] {
      return rawParser.push(chunk).map((raw) => parseRoomSseFrame(expectedRoomId, raw));
    },

    finish(): readonly ParsedSseFrame[] {
      rawParser.finish();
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
    case "mandate.updated":
      return `mandate.updated:${event.payload.artifact_id}`;
  }
}

/**
 * Appends a durable room event while suppressing stale events (`room_seq <= minWatermark`),
 * duplicate `event_id` / `room_seq`, and duplicate entity notifications at equal or lower revision.
 * Same-revision `submission.filing` step status transitions at higher `room_seq` replace the prior entry.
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
    if (existing !== undefined) {
      const sameRevisionFilingTransition =
        incoming.event_type === "submission.filing" &&
        incoming.entity_revision === existing.entity_revision &&
        incoming.room_seq > existing.room_seq;
      if (incoming.entity_revision <= existing.entity_revision && !sameRevisionFilingTransition) {
        return currentEvents;
      }
    }
    const next = [...currentEvents];
    next[existingEntityIndex] = incoming;
    return next;
  }
  return [...currentEvents, incoming];
}

export function subscribeRoomList(
  refresh: () => void,
  disconnected: (error?: Error) => void,
  options: FetchRoomStreamTransportOptions = {},
): RoomStreamSubscription {
  const base = (options.baseUrl ?? "/api/v1").replace(/\/$/, "");
  return subscribeToEndpoint(`${base}/room-list/events`, {
    onOpen: refresh,
    onFrame(frame) {
      if (frame.event !== "room.created" || frame.id !== null || frame.data !== "{}") {
        throw new ApiPayloadError();
      }
      refresh();
    },
    onClose: disconnected,
    onError: disconnected,
  }, options);
}

function isAbortLikeError(error: unknown, signal: AbortSignal): boolean {
  if (signal.aborted) {
    return true;
  }
  return error instanceof DOMException && error.name === "AbortError";
}

/**
 * Canonical bounded fetch-based SSE stream subscriber shared across room and runtime hooks.
 * Enforces `credentials: "same-origin"`, `cache: "no-store"`, `Content-Type: text/event-stream`,
 * `parseProblemResponse` HTTP status preservation, `MAX_SSE_FRAME_BYTES` frame bounds,
 * `Last-Event-ID` cursor forwarding, and `reader.cancel()` + `AbortController` teardown.
 */
export function subscribeBoundedSseStream(
  roomId: string,
  handlers: BoundedSseStreamHandlers,
  options: BoundedSseStreamOptions = {},
): RoomStreamSubscription {
  if (!IDENTIFIER_PATTERN.test(roomId)) {
    throw new RangeError("Invalid room identifier");
  }

  const base = (options.baseUrl ?? "/api/v1").replace(/\/$/, "");
  return subscribeToEndpoint(`${base}/rooms/${roomId}/events`, handlers, options);
}

function subscribeToEndpoint(
  url: string,
  handlers: BoundedSseStreamHandlers,
  options: BoundedSseStreamOptions,
): RoomStreamSubscription {
  const lastEventId = options.lastEventId;
  if (
    lastEventId !== undefined &&
    lastEventId !== null &&
    (!Number.isSafeInteger(lastEventId) || lastEventId < 0)
  ) {
    throw new RangeError("Invalid Last-Event-ID cursor");
  }

  const request = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);
  const maxFrameBytes = options.maxFrameBytes ?? MAX_SSE_FRAME_BYTES;
  assertValidMaxFrameBytes(maxFrameBytes);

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

  function closeStream(): void {
    if (closed) {
      return;
    }
    closed = true;
    cancelReader();
    controller.abort();
  }

  const headers: Record<string, string> = {
    Accept: `${SSE_MEDIA_TYPE}, application/problem+json`,
  };
  if (lastEventId !== undefined && lastEventId !== null) {
    headers["Last-Event-ID"] = String(lastEventId);
  }

  void (async () => {
    try {
      const response = await request(url, {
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
        let error: Error;
        try {
          error = await parseProblemResponse(response);
        } catch {
          error = new ApiResponseError(response.status);
        }
        if (!closed && !controller.signal.aborted) {
          handlers.onError(error);
        }
        return;
      }

      const contentType =
        response.headers && typeof response.headers.get === "function"
          ? response.headers.get("content-type")
          : null;
      if (!hasMediaType(contentType, SSE_MEDIA_TYPE)) {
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

      const parser = createRawSseFrameParser(maxFrameBytes);
      const dispatchFrames = (frames: readonly RawSseFrame[]): boolean => {
        for (const frame of frames) {
          if (closed || controller.signal.aborted) {
            return true;
          }
          const stop = handlers.onFrame(frame, closeStream);
          if (stop === true || closed || controller.signal.aborted) {
            return true;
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
    close: closeStream,
  };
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
  const fetchImplementation = options.fetchImplementation;
  const maxFrameBytes = options.maxFrameBytes ?? MAX_SSE_FRAME_BYTES;

  return {
    subscribe(
      roomId: string,
      handlers: RoomStreamHandlers,
      subscribeOptions?: RoomStreamSubscribeOptions,
    ): RoomStreamSubscription {
      return subscribeBoundedSseStream(
        roomId,
        {
          onOpen: handlers.onOpen,
          onFrame(rawFrame, closeStream) {
            const parsed = parseRoomSseFrame(roomId, rawFrame);

            if (parsed.kind === "heartbeat") {
              handlers.onHeartbeat?.(parsed.heartbeat);
              return false;
            }
            if (parsed.kind === "reset") {
              closeStream();
              handlers.onReset?.(parsed.reset);
              return true;
            }
            handlers.onEvent(parsed.event);
            return false;
          },
          onClose: handlers.onClose,
          onError: handlers.onError,
        },
        {
          baseUrl,
          fetchImplementation,
          maxFrameBytes,
          lastEventId: subscribeOptions?.lastEventId,
        },
      );
    },
  };
}
