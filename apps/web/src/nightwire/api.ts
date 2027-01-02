import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  IDENTIFIER_PATTERN,
  PROBLEM_MEDIA_TYPE,
  UTF8_ENCODER,
  hasAllowedKeys,
  hasExactKeys,
  hasMediaType,
  isApiProblemError,
  isConflictProblemError,
  isIdentifier,
  isPrincipalSummary,
  isRecord,
  isSafeIntegerAtLeast,
  isUtcTimestamp,
  isValidationProblemError,
  parseProblemText,
  type Artifact,
  type ArtifactPublishedEvent,
  type BookArtifact,
  type BookTotals,
  type BriefingArtifact,
  type Contribution,
  type ContributionCreatedEvent,
  type DispatchSummary,
  type DissentItem,
  type EvidenceItem,
  type FetchImplementation,
  type FilingProgress,
  type FilingStep,
  type Identifier,
  type KnownProblem,
  type LedgerArtifact,
  type LedgerEntry,
  type MandateArtifact,
  type MandateCap,
  type MandateTarget,
  type MandateUpdatedEvent,
  type Participant,
  type Position,
  type Principal,
  type PrincipalSummary,
  type Problem,
  type ProblemFieldError,
  type ProblemVariantName,
  type RoomDescriptor,
  type RoomEvent,
  type RoomList,
  type RoomSnapshot,
  type RoomStreamHandlers,
  type RoomStreamHeartbeat,
  type RoomStreamReset,
  type RoomStreamResetReason,
  type RoomStreamSubscribeOptions,
  type RoomStreamSubscription,
  type RoomStreamTransport,
  type Session,
  type SnapshotCounts,
  type SubmissionFilingEvent,
  type SubmissionRequest,
  type SubmissionResult,
  type Timestamp,
  type VerdictArtifact,
  type WatchlistArtifact,
  type WatchlistItem,
  type Watermark,
} from "../api/client";
import type { components } from "../api/schema";
import {
  DEFAULT_POLLING_INTERVAL_MS,
  DEFAULT_RECONNECT_DELAYS_MS,
  deduplicateRoomSnapshot,
  mergeRoomEvent,
  type SnapshotConvergenceResult,
} from "../api/sse";

export {
  DEFAULT_POLLING_INTERVAL_MS,
  DEFAULT_RECONNECT_DELAYS_MS,
  IDENTIFIER_PATTERN,
  PROBLEM_MEDIA_TYPE,
  deduplicateRoomSnapshot,
  isApiProblemError,
  isConflictProblemError,
  isValidationProblemError,
  mergeRoomEvent,
};

export type {
  Artifact,
  ArtifactPublishedEvent,
  BookArtifact,
  BookTotals,
  BriefingArtifact,
  Contribution,
  ContributionCreatedEvent,
  DispatchSummary,
  DissentItem,
  EvidenceItem,
  FetchImplementation,
  FilingProgress,
  FilingStep,
  Identifier,
  KnownProblem,
  LedgerArtifact,
  LedgerEntry,
  MandateArtifact,
  MandateCap,
  MandateTarget,
  MandateUpdatedEvent,
  Participant,
  Position,
  Principal,
  PrincipalSummary,
  Problem,
  ProblemFieldError,
  ProblemVariantName,
  RoomDescriptor,
  RoomEvent,
  RoomList,
  RoomSnapshot,
  RoomStreamHandlers,
  RoomStreamHeartbeat,
  RoomStreamReset,
  RoomStreamResetReason,
  RoomStreamSubscribeOptions,
  RoomStreamSubscription,
  RoomStreamTransport,
  Session,
  SnapshotConvergenceResult,
  SnapshotCounts,
  SubmissionFilingEvent,
  SubmissionRequest,
  SubmissionResult,
  Timestamp,
  VerdictArtifact,
  WatchlistArtifact,
  WatchlistItem,
  Watermark,
};

export type MandateRiskBandOption = components["schemas"]["MandateRiskBandOption"];
export type MandateSelectOption = components["schemas"]["MandateSelectOption"];
export type MandateOptions = components["schemas"]["MandateOptions"];
export type MandateUpdateRequest = components["schemas"]["MandateUpdateRequest"];
export type MandateUpdateResult = components["schemas"]["MandateUpdateResult"];
export type MandateConflictProblem = components["schemas"]["MandateConflictProblem"];
export type BookCapStatus = components["schemas"]["BookCapStatus"];
export type ProvenanceLedgerEntry = components["schemas"]["ProvenanceLedgerEntry"];
export type StarterPrompt = components["schemas"]["StarterPrompt"];
export type CollapsedThreadSummary = components["schemas"]["CollapsedThreadSummary"];
export type ThreadParticipantMark = components["schemas"]["ThreadParticipantMark"];
export type RebriefDeltaRow = components["schemas"]["RebriefDeltaRow"];
export type RebriefComparisonSummary = components["schemas"]["RebriefComparisonSummary"];
export type RoomPin = components["schemas"]["RoomPin"];
export type ParentMessageSummary = components["schemas"]["ParentMessageSummary"];
export type TurnStatus = components["schemas"]["TurnStatus"];
export type ParticipantActivityStatus = NonNullable<Participant["activity_status"]>;
export type NightWireMode = RoomSnapshot["mode"];

export type KnownMandateConflictProblem = Readonly<{
  type: "https://terminalq.local/problems/mandate-conflict";
  title: "Conflict";
  status: 409;
  detail: "The mandate update could not be accepted because of a conflict.";
  code: "conflicting_idempotency_key" | "stale_revision";
  instance: string;
}>;

export type NightWireKnownProblem = KnownProblem | KnownMandateConflictProblem;
export type NightWireProblemVariantName = ProblemVariantName | "MandateConflictProblem";

type AssertAssignable<Sub, Super> = Sub extends Super ? true : never;
type MandateConflictParity = AssertAssignable<KnownMandateConflictProblem, MandateConflictProblem>;
const MANDATE_CONFLICT_PARITY: MandateConflictParity = true;
void MANDATE_CONFLICT_PARITY;

export const DEFAULT_NIGHT_WIRE_API_BASE_URL = "/api/v1";

const MAX_JSON_PAYLOAD_BYTES = 1_000_000;
const MAX_JSON_SCAN_DEPTH = 64;
const MAX_INTEGER_TOKEN_LENGTH = 64;
const MAX_SAFE_INTEGER_BIGINT = 9007199254740991n;
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;
const MAX_PROBLEM_INSTANCE_LENGTH = 240;
const MAX_STARTERS_COUNT = 6;
const MAX_PARTICIPANT_MARK_LENGTH = 4;
const MAX_PARTICIPANT_ACTIVITY_LENGTH = 40;
const MAX_MANDATE_CODE_LENGTH = 64;

const JSON_NUMBER_STICKY_PATTERN = /-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/uy;
const PROBLEM_INSTANCE_PATTERN = /^\/[A-Za-z0-9_./-]*$/;
const SESSION_ID_PATTERN = /^ses_[a-z0-9][a-z0-9_.-]*$/;
const PRINCIPAL_ID_PATTERN = /^prn_[a-z0-9][a-z0-9_.-]*$/;

const emptyFieldErrors: readonly Readonly<ProblemFieldError>[] = Object.freeze([]);

const participantActivityStatuses: ReadonlySet<string> = new Set<ParticipantActivityStatus>([
  "ready",
  "reading",
  "dissent",
  "watching",
  "awaiting_approval",
  "paused",
  "unavailable",
]);

const turnStatuses: ReadonlySet<string> = new Set<TurnStatus>([
  "queued",
  "running",
  "awaiting_approval",
  "complete",
  "partial",
  "failed",
  "cancelled",
]);

const rebriefDeltaFieldKeys: ReadonlySet<string> = new Set<RebriefDeltaRow["field_key"]>([
  "mandate",
  "stance",
  "move",
  "window",
  "cap_breach",
  "dissent",
]);

const PROBLEM_BASE_KEYS = ["type", "title", "status", "detail", "code", "instance"] as const;

const snapshotIntegerKeys: ReadonlySet<string> = new Set([
  "revision",
  "event_seq",
  "order",
  "version",
  "position_count",
  "source_count",
  "conflict_count",
  "reply_count",
  "handoff_count",
  "dissent_count",
  "target_seq",
  "previous_version",
  "current_version",
]);

const snapshotNullableIntegerKeys: ReadonlySet<string> = new Set([
  "latency_ms",
  "convened_ms",
  "wall_time_ms",
]);

const snapshotCountsIntegerKeys: ReadonlySet<string> = new Set([
  "participants",
  "human_participants",
  "bot_participants",
  "contributions",
  "messages",
  "dispatches",
  "syntheses",
  "evidence_items",
  "dissent_items",
]);

const mandateUpdateIntegerKeys: ReadonlySet<string> = new Set([
  "room_revision",
  "revision",
  "previous_version",
  "current_version",
]);
const submissionResultIntegerKeys: ReadonlySet<string> = new Set(["revision"]);
const submissionResultNullableIntegerKeys: ReadonlySet<string> = new Set(["convened_ms"]);
const problemStatusIntegerKeys: ReadonlySet<string> = new Set(["status"]);
const noIntegerKeys: ReadonlySet<string> = new Set();

export class MandateConflictProblemError extends ApiResponseError {
  readonly problem: KnownMandateConflictProblem;
  readonly variant: "MandateConflictProblem" = "MandateConflictProblem";
  readonly problemType: KnownMandateConflictProblem["type"];
  readonly title: KnownMandateConflictProblem["title"];
  readonly detail: KnownMandateConflictProblem["detail"];
  readonly code: KnownMandateConflictProblem["code"];
  readonly instance: string;
  readonly errors: readonly Readonly<ProblemFieldError>[] = emptyFieldErrors;
  readonly isValidation = false;
  readonly isConflict = true;
  readonly isMandateConflict = true;

  constructor(problem: KnownMandateConflictProblem) {
    super(problem.status, problem.detail);
    this.name = "MandateConflictProblemError";
    this.problem = problem;
    this.problemType = problem.type;
    this.title = problem.title;
    this.detail = problem.detail;
    this.code = problem.code;
    this.instance = problem.instance;
  }
}

export type NightWireProblemError = ApiProblemError | MandateConflictProblemError;

export function isMandateConflictProblemError(
  error: unknown,
): error is MandateConflictProblemError {
  return error instanceof MandateConflictProblemError;
}

export function isNightWireProblemError(error: unknown): error is NightWireProblemError {
  return isApiProblemError(error) || isMandateConflictProblemError(error);
}

export function isNightWireConflictError(error: unknown): boolean {
  return isConflictProblemError(error) || isMandateConflictProblemError(error);
}

function normalizeBaseUrl(baseUrl: string = DEFAULT_NIGHT_WIRE_API_BASE_URL): string {
  return baseUrl.replace(/\/$/, "");
}

function assertValidRoomId(roomId: string): Identifier {
  if (!IDENTIFIER_PATTERN.test(roomId)) {
    throw new RangeError("Invalid room identifier");
  }
  return roomId;
}

export function buildNightWireSessionUrl(
  baseUrl: string = DEFAULT_NIGHT_WIRE_API_BASE_URL,
): string {
  return `${normalizeBaseUrl(baseUrl)}/session`;
}

export function buildNightWireSnapshotUrl(
  roomId: string,
  baseUrl: string = DEFAULT_NIGHT_WIRE_API_BASE_URL,
): string {
  const validRoomId = assertValidRoomId(roomId);
  return `${normalizeBaseUrl(baseUrl)}/rooms/${validRoomId}/snapshot`;
}

export function buildNightWireSubmissionUrl(
  roomId: string,
  baseUrl: string = DEFAULT_NIGHT_WIRE_API_BASE_URL,
): string {
  const validRoomId = assertValidRoomId(roomId);
  return `${normalizeBaseUrl(baseUrl)}/rooms/${validRoomId}/submissions`;
}

export function buildNightWireMandateUrl(
  roomId: string,
  baseUrl: string = DEFAULT_NIGHT_WIRE_API_BASE_URL,
): string {
  const validRoomId = assertValidRoomId(roomId);
  return `${normalizeBaseUrl(baseUrl)}/rooms/${validRoomId}/mandate`;
}

export function buildNightWireGetInit(signal?: AbortSignal): RequestInit {
  return {
    method: "GET",
    credentials: "same-origin",
    headers: {
      Accept: "application/json, application/problem+json",
    },
    ...(signal ? { signal } : {}),
  };
}

export function buildNightWireSubmissionInit(
  submission: SubmissionRequest,
  signal?: AbortSignal,
): RequestInit {
  return {
    method: "POST",
    credentials: "same-origin",
    headers: {
      Accept: "application/json, application/problem+json",
      "Content-Type": "application/json",
    },
    body: JSON.stringify(submission),
    ...(signal ? { signal } : {}),
  };
}

export function buildNightWireMandatePatchInit(
  update: MandateUpdateRequest,
  signal?: AbortSignal,
): RequestInit {
  return {
    method: "PATCH",
    credentials: "same-origin",
    headers: {
      Accept: "application/json, application/problem+json",
      "Content-Type": "application/json",
    },
    body: JSON.stringify(update),
    ...(signal ? { signal } : {}),
  };
}

export async function readBoundedResponseText(
  response: Response,
  maxBytes: number = MAX_JSON_PAYLOAD_BYTES,
): Promise<string> {
  const body = response.body;
  if (body && typeof body.getReader === "function") {
    const reader = body.getReader();
    const decoder = new TextDecoder();
    const parts: string[] = [];
    let totalBytes = 0;
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      totalBytes += value.byteLength;
      if (totalBytes > maxBytes) {
        try {
          void Promise.resolve(reader.cancel()).catch(() => undefined);
        } catch {
          // Cancellation failures must not mask the payload error.
        }
        throw new ApiPayloadError();
      }
      parts.push(decoder.decode(value, { stream: true }));
    }
    parts.push(decoder.decode());
    return parts.join("");
  }

  const rawPayload = await response.text();
  if (UTF8_ENCODER.encode(rawPayload).byteLength > maxBytes) {
    throw new ApiPayloadError();
  }
  return rawPayload;
}

/**
 * Validates that a JSON number lexeme represents an exact non-negative safe integer
 * BEFORE JavaScript `JSON.parse` IEEE-754 rounding. Preserves mathematically integral
 * decimal and exponent representations (e.g., `8.0`, `1e2`) while rejecting rounded
 * fractional values (e.g., `8.0000000000000001`) and unsafe magnitudes.
 */
function parseExactSafeNonNegativeIntegerLexeme(token: string): number | null {
  if (token.length > MAX_INTEGER_TOKEN_LENGTH) {
    return null;
  }
  const match = /^(-?)(0|[1-9]\d*)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/u.exec(token);
  if (!match) {
    return null;
  }
  const [, sign, intDigits, fracDigits = "", expText = "0"] = match;
  const exp = Number(expText);
  if (!Number.isSafeInteger(exp)) {
    return null;
  }
  const digits = `${intDigits}${fracDigits}`;
  if (/^0+$/u.test(digits)) {
    return 0;
  }
  if (sign === "-") {
    return null;
  }
  const scale = exp - fracDigits.length;
  if (scale > 20 || scale < -MAX_INTEGER_TOKEN_LENGTH) {
    return null;
  }
  let value = BigInt(digits);
  if (scale > 0) {
    value *= 10n ** BigInt(scale);
  } else if (scale < 0) {
    const divisor = 10n ** BigInt(-scale);
    if (value % divisor !== 0n) {
      return null;
    }
    value /= divisor;
  }
  if (value < 0n || value > MAX_SAFE_INTEGER_BIGINT) {
    return null;
  }
  return Number(value);
}

interface StrictJsonScanOptions {
  readonly integerKeys: ReadonlySet<string>;
  /** For payloads whose only numbers are a closed set of signed protocol identifiers. */
  readonly allowedNumberTokens?: ReadonlySet<string>;
  readonly nullableIntegerKeys?: ReadonlySet<string>;
  readonly countsIntegerKeys?: ReadonlySet<string>;
}

/**
 * Single-pass strict JSON object scanner:
 * rejects duplicate keys anywhere in the payload, enforces nesting depth,
 * and verifies exact safe non-negative integer lexemes before `JSON.parse`.
 */
function scanStrictJsonObject(
  raw: string,
  options: StrictJsonScanOptions,
): ReadonlyMap<string, number> | null {
  const nullableIntegerKeys = options.nullableIntegerKeys ?? noIntegerKeys;
  const countsIntegerKeys = options.countsIntegerKeys ?? noIntegerKeys;
  const rootIntegers = new Map<string, number>();
  let cursor = 0;

  function skipWs(): void {
    while (cursor < raw.length && /\s/u.test(raw[cursor] ?? "")) {
      cursor += 1;
    }
  }

  function parseString(): string | null {
    skipWs();
    if (raw[cursor] !== '"') {
      return null;
    }
    const start = cursor;
    cursor += 1;
    let escaped = false;
    while (cursor < raw.length) {
      const ch = raw[cursor];
      cursor += 1;
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        try {
          const parsed: unknown = JSON.parse(raw.slice(start, cursor));
          return typeof parsed === "string" ? parsed : null;
        } catch {
          return null;
        }
      }
    }
    return null;
  }

  function parseNumberToken(): string | null {
    skipWs();
    JSON_NUMBER_STICKY_PATTERN.lastIndex = cursor;
    const match = JSON_NUMBER_STICKY_PATTERN.exec(raw);
    if (!match) {
      return null;
    }
    cursor = JSON_NUMBER_STICKY_PATTERN.lastIndex;
    return match[0];
  }

  function scanValue(
    depth: number,
    integerMode: "none" | "required" | "nullable",
    inCountsObject: boolean,
    recordRootKey: string | null,
  ): boolean {
    if (depth > MAX_JSON_SCAN_DEPTH) {
      return false;
    }
    skipWs();
    const ch = raw[cursor];
    if (ch === undefined) {
      return false;
    }
    if (ch === '"') {
      return integerMode === "none" && parseString() !== null;
    }
    if (ch === "{") {
      if (integerMode !== "none") {
        return false;
      }
      cursor += 1;
      skipWs();
      if (raw[cursor] === "}") {
        cursor += 1;
        return true;
      }
      const keys = new Set<string>();
      while (true) {
        const key = parseString();
        if (key === null || keys.has(key)) {
          return false;
        }
        keys.add(key);
        skipWs();
        if (raw[cursor] !== ":") {
          return false;
        }
        cursor += 1;
        const nextMode: "none" | "required" | "nullable" =
          options.integerKeys.has(key) || (inCountsObject && countsIntegerKeys.has(key))
            ? "required"
            : nullableIntegerKeys.has(key)
              ? "nullable"
              : "none";
        const rootCaptureKey = depth === 0 && nextMode === "required" ? key : null;
        if (!scanValue(depth + 1, nextMode, depth === 0 && key === "counts", rootCaptureKey)) {
          return false;
        }
        skipWs();
        if (raw[cursor] === "}") {
          cursor += 1;
          return true;
        }
        if (raw[cursor] !== ",") {
          return false;
        }
        cursor += 1;
      }
    }
    if (ch === "[") {
      if (integerMode !== "none") {
        return false;
      }
      cursor += 1;
      skipWs();
      if (raw[cursor] === "]") {
        cursor += 1;
        return true;
      }
      while (true) {
        if (!scanValue(depth + 1, "none", false, null)) {
          return false;
        }
        skipWs();
        if (raw[cursor] === "]") {
          cursor += 1;
          return true;
        }
        if (raw[cursor] !== ",") {
          return false;
        }
        cursor += 1;
      }
    }
    if (raw.startsWith("null", cursor)) {
      if (integerMode === "required") {
        return false;
      }
      cursor += 4;
      return true;
    }
    if (raw.startsWith("true", cursor)) {
      if (integerMode !== "none") {
        return false;
      }
      cursor += 4;
      return true;
    }
    if (raw.startsWith("false", cursor)) {
      if (integerMode !== "none") {
        return false;
      }
      cursor += 5;
      return true;
    }
    const token = parseNumberToken();
    if (token === null || (options.allowedNumberTokens && !options.allowedNumberTokens.has(token))) {
      return false;
    }
    if (integerMode !== "none") {
      const exact = parseExactSafeNonNegativeIntegerLexeme(token);
      if (exact === null) {
        return false;
      }
      if (recordRootKey !== null) {
        rootIntegers.set(recordRootKey, exact);
      }
    }
    return true;
  }

  skipWs();
  if (raw[cursor] !== "{") {
    return null;
  }
  if (!scanValue(0, "none", false, null)) {
    return null;
  }
  skipWs();
  return cursor === raw.length ? rootIntegers : null;
}

export function parseStrictJsonPayload(
  rawPayload: string,
  maxBytes: number,
  scanOptions: StrictJsonScanOptions,
): { readonly parsed: unknown; readonly exactIntegers: ReadonlyMap<string, number> } {
  if (UTF8_ENCODER.encode(rawPayload).byteLength > maxBytes) {
    throw new ApiPayloadError();
  }
  const exactIntegers = scanStrictJsonObject(rawPayload, scanOptions);
  if (!exactIntegers) {
    throw new ApiPayloadError();
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  return { parsed, exactIntegers };
}

function isValidProblemInstance(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length <= MAX_PROBLEM_INSTANCE_LENGTH &&
    PROBLEM_INSTANCE_PATTERN.test(value) &&
    !value.split("/").some((segment) => segment === "..")
  );
}

export function parseNightWireProblemText(
  rawPayload: string,
  expectedHttpStatus: number,
): NightWireKnownProblem {
  if (expectedHttpStatus === 409) {
    const { parsed, exactIntegers } = parseStrictJsonPayload(
      rawPayload,
      MAX_PROBLEM_PAYLOAD_BYTES,
      { integerKeys: problemStatusIntegerKeys },
    );
    if (exactIntegers.get("status") !== 409) {
      throw new ApiPayloadError();
    }
    if (
      isRecord(parsed) &&
      hasExactKeys(parsed, PROBLEM_BASE_KEYS) &&
      parsed.type === "https://terminalq.local/problems/mandate-conflict" &&
      parsed.title === "Conflict" &&
      parsed.detail === "The mandate update could not be accepted because of a conflict." &&
      (parsed.code === "conflicting_idempotency_key" || parsed.code === "stale_revision") &&
      isValidProblemInstance(parsed.instance)
    ) {
      return Object.freeze({
        type: parsed.type,
        title: parsed.title,
        status: 409,
        detail: parsed.detail,
        code: parsed.code,
        instance: parsed.instance,
      });
    }
  }

  return parseProblemText(rawPayload, expectedHttpStatus);
}

export async function parseNightWireProblemResponse(
  response: Response,
): Promise<NightWireProblemError | ApiResponseError> {
  if (!Number.isInteger(response.status) || response.status < 100 || response.status > 599) {
    throw new ApiPayloadError();
  }
  const contentType =
    response.headers && typeof response.headers.get === "function"
      ? response.headers.get("content-type")
      : null;
  if (!hasMediaType(contentType, PROBLEM_MEDIA_TYPE)) {
    return new ApiResponseError(response.status);
  }
  if (response.status < 400 || response.status > 599) {
    throw new ApiPayloadError();
  }
  const rawPayload = await readBoundedResponseText(response, MAX_PROBLEM_PAYLOAD_BYTES);
  const problem = parseNightWireProblemText(rawPayload, response.status);
  if (problem.type === "https://terminalq.local/problems/mandate-conflict") {
    return new MandateConflictProblemError(problem);
  }
  return new ApiProblemError(problem);
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isNumberInRange(value: unknown, min: number, max: number): value is number {
  return isFiniteNumber(value) && value >= min && value <= max;
}

function unicodeScalarLength(value: string): number {
  let count = 0;
  for (const _char of value) {
    count += 1;
  }
  return count;
}

function isBoundedNonEmptyString(value: unknown, maxChars: number): value is string {
  if (typeof value !== "string") {
    return false;
  }
  const length = unicodeScalarLength(value);
  return length >= 1 && length <= maxChars;
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

function isNonEmptyStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string" && item.length >= 1);
}

function isIdentifierArray(value: unknown): value is Identifier[] {
  return Array.isArray(value) && value.every(isIdentifier);
}

function isUniqueIdentifierArray(value: unknown): value is Identifier[] {
  return isIdentifierArray(value) && new Set(value).size === value.length;
}

function isNullableIdentifier(value: unknown): value is Identifier | null {
  return value === null || isIdentifier(value);
}

function isOptionalNullableIdentifier(value: unknown): value is Identifier | null | undefined {
  return value === undefined || isNullableIdentifier(value);
}

function isOptionalBoundedNullableString(value: unknown, maxChars: number): boolean {
  return (
    value === undefined ||
    value === null ||
    (typeof value === "string" && unicodeScalarLength(value) <= maxChars)
  );
}

function isParentMessageSummary(value: unknown): value is ParentMessageSummary {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["contribution_id", "root_contribution_id", "restricted_by_history_boundary"],
      ["author", "excerpt"],
    ) &&
    isIdentifier(value.contribution_id) &&
    isIdentifier(value.root_contribution_id) &&
    typeof value.restricted_by_history_boundary === "boolean" &&
    (value.author === undefined || isPrincipalSummary(value.author)) &&
    isOptionalBoundedNullableString(value.excerpt, 240)
  );
}

function isThreadParticipantMark(value: unknown): value is ThreadParticipantMark {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["principal_id", "callsign", "mark", "dissent"]) &&
    isIdentifier(value.principal_id) &&
    isBoundedNonEmptyString(value.callsign, 24) &&
    isBoundedNonEmptyString(value.mark, MAX_PARTICIPANT_MARK_LENGTH) &&
    typeof value.dissent === "boolean"
  );
}

function isCollapsedThreadSummary(value: unknown): value is CollapsedThreadSummary {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "turn_id",
        "trigger_contribution_id",
        "participant_marks",
        "reply_count",
        "handoff_count",
        "dissent_count",
        "summary_label",
        "status",
        "default_collapsed",
        "dispatch_contribution_ids",
      ],
      ["synthesis_contribution_id", "briefing_artifact_id", "wall_time_ms", "convened_display"],
    ) &&
    isIdentifier(value.turn_id) &&
    isIdentifier(value.trigger_contribution_id) &&
    isOptionalNullableIdentifier(value.synthesis_contribution_id) &&
    isOptionalNullableIdentifier(value.briefing_artifact_id) &&
    Array.isArray(value.participant_marks) &&
    value.participant_marks.every(isThreadParticipantMark) &&
    isSafeIntegerAtLeast(value.reply_count, 0) &&
    isSafeIntegerAtLeast(value.handoff_count, 0) &&
    isSafeIntegerAtLeast(value.dissent_count, 0) &&
    (value.wall_time_ms === undefined ||
      value.wall_time_ms === null ||
      isSafeIntegerAtLeast(value.wall_time_ms, 0)) &&
    isOptionalBoundedNullableString(value.convened_display, 80) &&
    isBoundedNonEmptyString(value.summary_label, 160) &&
    typeof value.status === "string" &&
    turnStatuses.has(value.status) &&
    typeof value.default_collapsed === "boolean" &&
    isUniqueIdentifierArray(value.dispatch_contribution_ids)
  );
}

function isNightWireRoomPin(value: unknown, roomId: Identifier): value is RoomPin {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "pin_id",
        "room_id",
        "scope",
        "target_kind",
        "target_id",
        "target_seq",
        "revision",
        "created_by_principal_id",
        "created_at",
      ],
      ["label", "summary_pill"],
    ) &&
    isIdentifier(value.pin_id) &&
    value.room_id === roomId &&
    (value.scope === "personal" || value.scope === "room") &&
    (value.target_kind === "contribution" || value.target_kind === "artifact") &&
    isIdentifier(value.target_id) &&
    isSafeIntegerAtLeast(value.target_seq, 1) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    isOptionalBoundedNullableString(value.label, 120) &&
    isOptionalBoundedNullableString(value.summary_pill, 120) &&
    isIdentifier(value.created_by_principal_id) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at)
  );
}

function isRebriefDeltaRow(value: unknown): value is RebriefDeltaRow {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["field_key", "field_label", "previous_value", "current_value", "changed"],
      ["delta_badge"],
    ) &&
    typeof value.field_key === "string" &&
    rebriefDeltaFieldKeys.has(value.field_key) &&
    isBoundedNonEmptyString(value.field_label, 64) &&
    typeof value.previous_value === "string" &&
    unicodeScalarLength(value.previous_value) <= 400 &&
    typeof value.current_value === "string" &&
    unicodeScalarLength(value.current_value) <= 400 &&
    typeof value.changed === "boolean" &&
    isOptionalBoundedNullableString(value.delta_badge, 32)
  );
}

function isRebriefComparisonSummary(
  value: unknown,
  roomId: Identifier,
): value is RebriefComparisonSummary {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "comparison_id",
      "room_id",
      "previous_briefing_artifact_id",
      "current_briefing_artifact_id",
      "previous_version",
      "current_version",
      "mandate_artifact_id",
      "rows",
      "created_at",
    ]) &&
    isIdentifier(value.comparison_id) &&
    value.room_id === roomId &&
    isIdentifier(value.previous_briefing_artifact_id) &&
    isIdentifier(value.current_briefing_artifact_id) &&
    isSafeIntegerAtLeast(value.previous_version, 1) &&
    isSafeIntegerAtLeast(value.current_version, 2) &&
    isIdentifier(value.mandate_artifact_id) &&
    Array.isArray(value.rows) &&
    value.rows.length >= 1 &&
    value.rows.every(isRebriefDeltaRow) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at)
  );
}

function isNullableTimestamp(value: unknown): value is string | null {
  return value === null || (typeof value === "string" && isUtcTimestamp(value));
}

function isRoomDescriptor(value: unknown, expectedRoomId?: Identifier): value is RoomDescriptor {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "room_id",
      "title",
      "profile",
      "owner_principal_id",
      "revision",
      "created_at",
    ]) &&
    isIdentifier(value.room_id) &&
    (expectedRoomId === undefined || value.room_id === expectedRoomId) &&
    typeof value.title === "string" &&
    (value.profile === "night_wire" || value.profile === "general") &&
    isIdentifier(value.owner_principal_id) &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at)
  );
}

function isWatermark(value: unknown): value is Watermark {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["event_seq", "captured_at"]) &&
    isSafeIntegerAtLeast(value.event_seq, 0) &&
    typeof value.captured_at === "string" &&
    isUtcTimestamp(value.captured_at)
  );
}

function isNightWireParticipant(value: unknown): value is Participant {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["principal_id", "kind", "display_name", "role", "status", "joined_at"],
      ["handle", "specialty", "callsign", "mark", "activity", "activity_status"],
    ) &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    (value.handle === undefined || typeof value.handle === "string") &&
    (value.role === "owner" || value.role === "member" || value.role === "bot") &&
    (value.specialty === undefined ||
      value.specialty === null ||
      typeof value.specialty === "string") &&
    (value.status === "active" || value.status === "invited" || value.status === "removed") &&
    typeof value.joined_at === "string" &&
    isUtcTimestamp(value.joined_at) &&
    (value.callsign === undefined ||
      (typeof value.callsign === "string" && value.callsign.length >= 1)) &&
    (value.mark === undefined || isBoundedNonEmptyString(value.mark, MAX_PARTICIPANT_MARK_LENGTH)) &&
    (value.activity === undefined ||
      value.activity === null ||
      (typeof value.activity === "string" &&
        unicodeScalarLength(value.activity) <= MAX_PARTICIPANT_ACTIVITY_LENGTH)) &&
    (value.activity_status === undefined ||
      (typeof value.activity_status === "string" &&
        participantActivityStatuses.has(value.activity_status)))
  );
}

function isNightWireContribution(value: unknown, roomId: Identifier): value is Contribution {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "contribution_id",
        "room_id",
        "order",
        "author",
        "kind",
        "title",
        "summary",
        "body",
        "status",
        "revision",
        "created_at",
        "evidence_ids",
      ],
      [
        "stance",
        "linked_contribution_ids",
        "latency_ms",
        "latency_display",
        "dissent",
        "query",
        "in_collapsed_thread",
        "linked_briefing_artifact_id",
        "parent_summary",
        "linked_approval_ids",
        "linked_disclosure_ids",
        "linked_tool_call_ids",
        "root_contribution_id",
        "parent_contribution_id",
        "turn_id",
        "bot_run_id",
        "pinned_by_me",
        "pinned_in_room",
      ],
    ) &&
    isIdentifier(value.contribution_id) &&
    value.room_id === roomId &&
    isSafeIntegerAtLeast(value.order, 1) &&
    isPrincipalSummary(value.author) &&
    (value.kind === "message" || value.kind === "dispatch" || value.kind === "synthesis") &&
    typeof value.title === "string" &&
    typeof value.summary === "string" &&
    typeof value.body === "string" &&
    (value.status === "filing" || value.status === "filed" || value.status === "superseded") &&
    (value.stance === undefined ||
      value.stance === null ||
      value.stance === "supports" ||
      value.stance === "challenges" ||
      value.stance === "neutral") &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    isIdentifierArray(value.evidence_ids) &&
    (value.linked_contribution_ids === undefined ||
      isIdentifierArray(value.linked_contribution_ids)) &&
    (value.latency_ms === undefined ||
      value.latency_ms === null ||
      isSafeIntegerAtLeast(value.latency_ms, 0)) &&
    (value.latency_display === undefined ||
      value.latency_display === null ||
      typeof value.latency_display === "string") &&
    (value.dissent === undefined || typeof value.dissent === "boolean") &&
    (value.query === undefined || value.query === null || typeof value.query === "string") &&
    (value.in_collapsed_thread === undefined || typeof value.in_collapsed_thread === "boolean") &&
    isOptionalNullableIdentifier(value.linked_briefing_artifact_id) &&
    (value.parent_summary === undefined || isParentMessageSummary(value.parent_summary)) &&
    (value.linked_approval_ids === undefined ||
      isUniqueIdentifierArray(value.linked_approval_ids)) &&
    (value.linked_disclosure_ids === undefined ||
      isUniqueIdentifierArray(value.linked_disclosure_ids)) &&
    (value.linked_tool_call_ids === undefined ||
      isUniqueIdentifierArray(value.linked_tool_call_ids)) &&
    isOptionalNullableIdentifier(value.root_contribution_id) &&
    isOptionalNullableIdentifier(value.parent_contribution_id) &&
    isOptionalNullableIdentifier(value.turn_id) &&
    isOptionalNullableIdentifier(value.bot_run_id) &&
    (value.pinned_by_me === undefined || typeof value.pinned_by_me === "boolean") &&
    (value.pinned_in_room === undefined || typeof value.pinned_in_room === "boolean")
  );
}

function isDissentItem(value: unknown): value is DissentItem {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "dissent_id",
      "contributor",
      "label",
      "position",
      "rationale",
      "evidence_ids",
    ]) &&
    isIdentifier(value.dissent_id) &&
    isPrincipalSummary(value.contributor) &&
    (value.label === "challenge" || value.label === "objection") &&
    typeof value.position === "string" &&
    typeof value.rationale === "string" &&
    isIdentifierArray(value.evidence_ids)
  );
}

function isBriefingArtifact(value: Record<string, unknown>): boolean {
  return (
    hasAllowedKeys(
      value,
      [
        "artifact_id",
        "room_id",
        "kind",
        "revision",
        "created_at",
        "title",
        "lede",
        "version",
        "status",
        "contribution_ids",
        "evidence_ids",
      ],
      [
        "supersedes",
        "mandate_artifact_id",
        "verdict_artifact_id",
        "trigger_contribution_id",
      ],
    ) &&
    typeof value.title === "string" &&
    typeof value.lede === "string" &&
    isSafeIntegerAtLeast(value.version, 1) &&
    isOptionalNullableIdentifier(value.supersedes) &&
    isOptionalNullableIdentifier(value.mandate_artifact_id) &&
    isOptionalNullableIdentifier(value.verdict_artifact_id) &&
    isOptionalNullableIdentifier(value.trigger_contribution_id) &&
    isIdentifierArray(value.contribution_ids) &&
    isIdentifierArray(value.evidence_ids)
  );
}

function isMandateRiskBandOption(value: unknown): value is MandateRiskBandOption {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["value", "label", "short", "cap_pct"]) &&
    typeof value.value === "string" &&
    value.value.length >= 1 &&
    typeof value.label === "string" &&
    value.label.length >= 1 &&
    typeof value.short === "string" &&
    value.short.length >= 1 &&
    isNumberInRange(value.cap_pct, 0, 100)
  );
}

function isMandateSelectOption(value: unknown): value is MandateSelectOption {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["value", "label", "short"]) &&
    typeof value.value === "string" &&
    value.value.length >= 1 &&
    typeof value.label === "string" &&
    value.label.length >= 1 &&
    typeof value.short === "string" &&
    value.short.length >= 1
  );
}

function isMandateOptions(value: unknown): value is MandateOptions {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["risk_bands", "horizons", "coverages"]) &&
    Array.isArray(value.risk_bands) &&
    value.risk_bands.length >= 1 &&
    value.risk_bands.every(isMandateRiskBandOption) &&
    Array.isArray(value.horizons) &&
    value.horizons.length >= 1 &&
    value.horizons.every(isMandateSelectOption) &&
    Array.isArray(value.coverages) &&
    value.coverages.length >= 1 &&
    value.coverages.every(isMandateSelectOption)
  );
}

function isNightWireMandateArtifact(value: Record<string, unknown>): boolean {
  const cap = value.cap;
  const targets = value.targets;
  return (
    hasAllowedKeys(
      value,
      [
        "artifact_id",
        "room_id",
        "kind",
        "revision",
        "created_at",
        "mandate_text",
        "risk_band",
        "cap",
        "targets",
        "status",
      ],
      ["horizon", "coverage", "summary", "options"],
    ) &&
    typeof value.mandate_text === "string" &&
    typeof value.risk_band === "string" &&
    (value.horizon === undefined || isBoundedNonEmptyString(value.horizon, MAX_MANDATE_CODE_LENGTH)) &&
    (value.coverage === undefined ||
      isBoundedNonEmptyString(value.coverage, MAX_MANDATE_CODE_LENGTH)) &&
    (value.summary === undefined || (typeof value.summary === "string" && value.summary.length >= 1)) &&
    (value.options === undefined || isMandateOptions(value.options)) &&
    isRecord(cap) &&
    hasExactKeys(cap, ["max_weight_pct", "cap_label", "cap_status", "cap_detail"]) &&
    isFiniteNumber(cap.max_weight_pct) &&
    typeof cap.cap_label === "string" &&
    (cap.cap_status === "within_cap" ||
      cap.cap_status === "above_cap" ||
      cap.cap_status === "not_evaluated") &&
    typeof cap.cap_detail === "string" &&
    Array.isArray(targets) &&
    targets.every(
      (target) =>
        isRecord(target) &&
        hasExactKeys(target, [
          "target_id",
          "label",
          "target_pct",
          "target_display",
          "status_label",
          "detail",
        ]) &&
        isIdentifier(target.target_id) &&
        typeof target.label === "string" &&
        isFiniteNumber(target.target_pct) &&
        typeof target.target_display === "string" &&
        typeof target.status_label === "string" &&
        typeof target.detail === "string",
    )
  );
}

function isBookCapStatus(value: unknown): value is BookCapStatus {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["status", "text"],
      ["symbol", "weight_pct", "cap_pct", "over_pts"],
    ) ||
    typeof value.text !== "string" ||
    value.text.length < 1
  ) {
    return false;
  }

  if (value.status === "not_evaluated") {
    return (
      (value.symbol === undefined || value.symbol === null) &&
      (value.weight_pct === undefined || value.weight_pct === null) &&
      (value.cap_pct === undefined || value.cap_pct === null) &&
      (value.over_pts === undefined || value.over_pts === null)
    );
  }

  if (value.status === "over" || value.status === "inside") {
    return (
      typeof value.symbol === "string" &&
      value.symbol.length >= 1 &&
      isNumberInRange(value.weight_pct, 0, 100) &&
      isNumberInRange(value.cap_pct, 0, 100) &&
      isNumberInRange(value.over_pts, -100, 100)
    );
  }

  return false;
}

function isNightWireBookArtifact(value: Record<string, unknown>): boolean {
  const totals = value.totals;
  return (
    hasAllowedKeys(
      value,
      [
        "artifact_id",
        "room_id",
        "kind",
        "revision",
        "created_at",
        "as_of",
        "positions",
        "totals",
        "warnings",
        "status",
      ],
      ["cap_status", "target_mix_display"],
    ) &&
    typeof value.as_of === "string" &&
    isUtcTimestamp(value.as_of) &&
    Array.isArray(value.positions) &&
    value.positions.every(
      (position) =>
        isRecord(position) &&
        hasAllowedKeys(
          position,
          [
            "position_id",
            "symbol",
            "name",
            "weight_pct",
            "weight_display",
            "market_value",
            "market_value_display",
            "status_label",
          ],
          [
            "last_price",
            "last_display",
            "change_pct",
            "change_display",
            "cap_eligible",
            "flags",
          ],
        ) &&
        isIdentifier(position.position_id) &&
        typeof position.symbol === "string" &&
        typeof position.name === "string" &&
        isFiniteNumber(position.weight_pct) &&
        typeof position.weight_display === "string" &&
        isFiniteNumber(position.market_value) &&
        typeof position.market_value_display === "string" &&
        typeof position.status_label === "string" &&
        (position.last_price === undefined ||
          position.last_price === null ||
          isFiniteNumber(position.last_price)) &&
        (position.last_display === undefined || typeof position.last_display === "string") &&
        (position.change_pct === undefined ||
          position.change_pct === null ||
          isFiniteNumber(position.change_pct)) &&
        (position.change_display === undefined || typeof position.change_display === "string") &&
        (position.cap_eligible === undefined || typeof position.cap_eligible === "boolean") &&
        (position.flags === undefined || isNonEmptyStringArray(position.flags)),
    ) &&
    isRecord(totals) &&
    hasExactKeys(totals, ["market_value", "market_value_display", "position_count"]) &&
    isFiniteNumber(totals.market_value) &&
    typeof totals.market_value_display === "string" &&
    isSafeIntegerAtLeast(totals.position_count, 0) &&
    isStringArray(value.warnings) &&
    (value.cap_status === undefined || isBookCapStatus(value.cap_status)) &&
    (value.target_mix_display === undefined || typeof value.target_mix_display === "string")
  );
}

function isProvenanceLedgerEntry(value: unknown): value is ProvenanceLedgerEntry {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["entry_id", "tag", "text", "status"], ["recorded_at", "evidence_ids"]) &&
    isIdentifier(value.entry_id) &&
    typeof value.tag === "string" &&
    value.tag.length >= 1 &&
    typeof value.text === "string" &&
    value.text.length >= 1 &&
    (value.status === "ok" || value.status === "flag" || value.status === "warn") &&
    (value.recorded_at === undefined ||
      (typeof value.recorded_at === "string" && isUtcTimestamp(value.recorded_at))) &&
    (value.evidence_ids === undefined || isIdentifierArray(value.evidence_ids))
  );
}

function isNightWireLedgerArtifact(value: Record<string, unknown>): boolean {
  return (
    hasAllowedKeys(
      value,
      ["artifact_id", "room_id", "kind", "revision", "created_at", "entries", "status"],
      ["source_count", "conflict_count", "provenance_entries", "note"],
    ) &&
    Array.isArray(value.entries) &&
    value.entries.every(
      (entry) =>
        isRecord(entry) &&
        hasExactKeys(entry, [
          "entry_id",
          "recorded_at",
          "label",
          "detail",
          "status_label",
          "amount",
          "amount_display",
        ]) &&
        isIdentifier(entry.entry_id) &&
        typeof entry.recorded_at === "string" &&
        isUtcTimestamp(entry.recorded_at) &&
        typeof entry.label === "string" &&
        typeof entry.detail === "string" &&
        typeof entry.status_label === "string" &&
        isFiniteNumber(entry.amount) &&
        typeof entry.amount_display === "string",
    ) &&
    (value.source_count === undefined || isSafeIntegerAtLeast(value.source_count, 0)) &&
    (value.conflict_count === undefined || isSafeIntegerAtLeast(value.conflict_count, 0)) &&
    (value.provenance_entries === undefined ||
      (Array.isArray(value.provenance_entries) &&
        value.provenance_entries.every(isProvenanceLedgerEntry))) &&
    (value.note === undefined || typeof value.note === "string")
  );
}

function isNightWireVerdictArtifact(value: Record<string, unknown>): boolean {
  return (
    hasAllowedKeys(
      value,
      [
        "artifact_id",
        "room_id",
        "kind",
        "revision",
        "created_at",
        "verdict",
        "verdict_code",
        "confidence_label",
        "dissent",
        "status",
      ],
      ["stance_label", "move_summary", "window_label", "foot_note"],
    ) &&
    typeof value.verdict === "string" &&
    typeof value.verdict_code === "string" &&
    typeof value.confidence_label === "string" &&
    Array.isArray(value.dissent) &&
    value.dissent.every(isDissentItem) &&
    (value.stance_label === undefined || typeof value.stance_label === "string") &&
    (value.move_summary === undefined || typeof value.move_summary === "string") &&
    (value.window_label === undefined || typeof value.window_label === "string") &&
    (value.foot_note === undefined || typeof value.foot_note === "string")
  );
}

function isWatchlistArtifact(value: Record<string, unknown>): boolean {
  return (
    hasExactKeys(value, [
      "artifact_id",
      "room_id",
      "kind",
      "revision",
      "created_at",
      "items",
      "status",
    ]) &&
    Array.isArray(value.items) &&
    value.items.every(
      (item) =>
        isRecord(item) &&
        hasExactKeys(item, [
          "item_id",
          "symbol",
          "label",
          "observation_display",
          "status_label",
          "note",
          "observation_time",
          "evidence_ids",
        ]) &&
        isIdentifier(item.item_id) &&
        typeof item.symbol === "string" &&
        typeof item.label === "string" &&
        typeof item.observation_display === "string" &&
        typeof item.status_label === "string" &&
        typeof item.note === "string" &&
        typeof item.observation_time === "string" &&
        isUtcTimestamp(item.observation_time) &&
        isIdentifierArray(item.evidence_ids),
    )
  );
}

function isNightWireArtifact(value: unknown, roomId: Identifier): value is Artifact {
  if (
    !isRecord(value) ||
    !isIdentifier(value.artifact_id) ||
    value.room_id !== roomId ||
    typeof value.kind !== "string" ||
    !isSafeIntegerAtLeast(value.revision, 1) ||
    typeof value.created_at !== "string" ||
    !isUtcTimestamp(value.created_at) ||
    (value.status !== "current" && value.status !== "superseded")
  ) {
    return false;
  }
  switch (value.kind) {
    case "briefing":
      return isBriefingArtifact(value);
    case "mandate":
      return isNightWireMandateArtifact(value);
    case "book":
      return isNightWireBookArtifact(value);
    case "ledger":
      return isNightWireLedgerArtifact(value);
    case "verdict":
      return isNightWireVerdictArtifact(value);
    case "watchlist":
      return isWatchlistArtifact(value);
    default:
      return false;
  }
}

function isSourceLicenseClass(value: unknown): boolean {
  return (
    value === "open_government" ||
    value === "open_reference" ||
    value === "personal_free_tier" ||
    value === "byo_commercial" ||
    value === "user_supplied"
  );
}

function isEvidenceItem(value: unknown, roomId: Identifier): value is EvidenceItem {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "evidence_id",
        "room_id",
        "source_name",
        "source_kind",
        "title",
        "locator",
        "excerpt",
        "observation_time",
        "retrieved_at",
      ],
      ["license_class", "redistribution_allowed", "attribution_text"],
    ) &&
    isIdentifier(value.evidence_id) &&
    value.room_id === roomId &&
    typeof value.source_name === "string" &&
    (value.source_kind === "filing" ||
      value.source_kind === "market_data" ||
      value.source_kind === "portfolio" ||
      value.source_kind === "calculation" ||
      value.source_kind === "document") &&
    typeof value.title === "string" &&
    typeof value.locator === "string" &&
    typeof value.excerpt === "string" &&
    typeof value.observation_time === "string" &&
    isUtcTimestamp(value.observation_time) &&
    typeof value.retrieved_at === "string" &&
    isUtcTimestamp(value.retrieved_at) &&
    (value.license_class === undefined || isSourceLicenseClass(value.license_class)) &&
    (value.redistribution_allowed === undefined ||
      typeof value.redistribution_allowed === "boolean") &&
    (value.attribution_text === undefined ||
      value.attribution_text === null ||
      (typeof value.attribution_text === "string" &&
        value.attribution_text.length >= 1 &&
        value.attribution_text.length <= 320))
  );
}

function isSnapshotCounts(value: unknown): value is SnapshotCounts {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "participants",
      "human_participants",
      "bot_participants",
      "contributions",
      "messages",
      "dispatches",
      "syntheses",
      "evidence_items",
      "dissent_items",
    ]) &&
    isSafeIntegerAtLeast(value.participants, 0) &&
    isSafeIntegerAtLeast(value.human_participants, 0) &&
    isSafeIntegerAtLeast(value.bot_participants, 0) &&
    isSafeIntegerAtLeast(value.contributions, 0) &&
    isSafeIntegerAtLeast(value.messages, 0) &&
    isSafeIntegerAtLeast(value.dispatches, 0) &&
    isSafeIntegerAtLeast(value.syntheses, 0) &&
    isSafeIntegerAtLeast(value.evidence_items, 0) &&
    isSafeIntegerAtLeast(value.dissent_items, 0)
  );
}

function isFilingStep(value: unknown): value is FilingStep {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["step_id", "label", "status", "started_at", "completed_at"]) &&
    isIdentifier(value.step_id) &&
    typeof value.label === "string" &&
    (value.status === "pending" ||
      value.status === "active" ||
      value.status === "complete" ||
      value.status === "skipped") &&
    isNullableTimestamp(value.started_at) &&
    isNullableTimestamp(value.completed_at)
  );
}

function isNightWireFilingProgress(value: unknown): value is FilingProgress {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "submission_id",
        "room_id",
        "status",
        "steps",
        "started_at",
        "completed_at",
        "scope_explanation",
      ],
      ["starter_id", "convened_ms"],
    )
  ) {
    return false;
  }
  if (
    !isIdentifier(value.submission_id) ||
    !isIdentifier(value.room_id) ||
    (value.status !== "filed" && value.status !== "unsupported") ||
    !Array.isArray(value.steps) ||
    !value.steps.every(isFilingStep) ||
    typeof value.started_at !== "string" ||
    !isUtcTimestamp(value.started_at) ||
    !isNullableTimestamp(value.completed_at) ||
    (value.starter_id !== undefined &&
      value.starter_id !== null &&
      !isIdentifier(value.starter_id)) ||
    (value.convened_ms !== undefined &&
      value.convened_ms !== null &&
      !isSafeIntegerAtLeast(value.convened_ms, 0))
  ) {
    return false;
  }
  return value.status === "filed"
    ? value.scope_explanation === null
    : typeof value.scope_explanation === "string" && value.scope_explanation.length >= 1;
}

function isStarterPrompt(value: unknown): value is StarterPrompt {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["starter_id", "label", "prompt"], ["action_mode", "addressing_hint"]) &&
    isIdentifier(value.starter_id) &&
    typeof value.label === "string" &&
    value.label.length >= 1 &&
    typeof value.prompt === "string" &&
    value.prompt.length >= 1 &&
    (value.action_mode === undefined ||
      value.action_mode === "submit" ||
      value.action_mode === "populate_draft") &&
    isOptionalBoundedNullableString(value.addressing_hint, 64)
  );
}

export function isValidNightWireSnapshot(
  value: unknown,
  expectedRoomId?: Identifier,
): value is RoomSnapshot {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "room",
        "mode",
        "synthetic",
        "revision",
        "watermark",
        "participants",
        "contributions",
        "artifacts",
        "evidence",
        "counts",
        "generated_at",
      ],
      ["filing", "starters", "thread_summaries", "pins", "rebrief_comparisons"],
    ) ||
    !isRoomDescriptor(value.room, expectedRoomId)
  ) {
    return false;
  }
  const roomId = value.room.room_id;
  return (
    (value.mode === "synthetic" || value.mode === "live") &&
    typeof value.synthetic === "boolean" &&
    value.synthetic === (value.mode === "synthetic") &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    isWatermark(value.watermark) &&
    Array.isArray(value.participants) &&
    value.participants.every(isNightWireParticipant) &&
    Array.isArray(value.contributions) &&
    value.contributions.every((contribution) => isNightWireContribution(contribution, roomId)) &&
    Array.isArray(value.artifacts) &&
    value.artifacts.every((artifact) => isNightWireArtifact(artifact, roomId)) &&
    Array.isArray(value.evidence) &&
    value.evidence.every((evidence) => isEvidenceItem(evidence, roomId)) &&
    isSnapshotCounts(value.counts) &&
    (value.filing === undefined ||
      (isNightWireFilingProgress(value.filing) && value.filing.room_id === roomId)) &&
    (value.starters === undefined ||
      (Array.isArray(value.starters) &&
        value.starters.length <= MAX_STARTERS_COUNT &&
        value.starters.every(isStarterPrompt))) &&
    (value.thread_summaries === undefined ||
      (Array.isArray(value.thread_summaries) &&
        value.thread_summaries.every(isCollapsedThreadSummary))) &&
    (value.pins === undefined ||
      (Array.isArray(value.pins) &&
        value.pins.every((pin) => isNightWireRoomPin(pin, roomId)))) &&
    (value.rebrief_comparisons === undefined ||
      (Array.isArray(value.rebrief_comparisons) &&
        value.rebrief_comparisons.every((comparison) =>
          isRebriefComparisonSummary(comparison, roomId),
        ))) &&
    typeof value.generated_at === "string" &&
    isUtcTimestamp(value.generated_at)
  );
}

export function parseNightWireSnapshotText(
  rawPayload: string,
  expectedRoomId?: Identifier,
): RoomSnapshot {
  const { parsed, exactIntegers } = parseStrictJsonPayload(rawPayload, MAX_JSON_PAYLOAD_BYTES, {
    integerKeys: snapshotIntegerKeys,
    nullableIntegerKeys: snapshotNullableIntegerKeys,
    countsIntegerKeys: snapshotCountsIntegerKeys,
  });
  if (exactIntegers.get("revision") === undefined) {
    throw new ApiPayloadError();
  }
  if (!isValidNightWireSnapshot(parsed, expectedRoomId)) {
    throw new ApiPayloadError();
  }
  return deduplicateRoomSnapshot(parsed);
}

function isDispatchSummary(value: unknown): value is DispatchSummary {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["contribution_id", "author", "title", "summary", "stance"]) &&
    isIdentifier(value.contribution_id) &&
    isPrincipalSummary(value.author) &&
    typeof value.title === "string" &&
    typeof value.summary === "string" &&
    (value.stance === "supports" || value.stance === "challenges" || value.stance === "neutral")
  );
}

export function parseNightWireSubmissionResultText(
  rawPayload: string,
  expectedRoomId?: Identifier,
): SubmissionResult {
  const { parsed, exactIntegers } = parseStrictJsonPayload(rawPayload, MAX_JSON_PAYLOAD_BYTES, {
    integerKeys: submissionResultIntegerKeys,
    nullableIntegerKeys: submissionResultNullableIntegerKeys,
  });
  if (exactIntegers.get("revision") === undefined) {
    throw new ApiPayloadError();
  }
  if (
    !isRecord(parsed) ||
    !hasExactKeys(parsed, [
      "submission_id",
      "room_id",
      "status",
      "scope_explanation",
      "revision",
      "filing",
      "dispatches",
      "artifact_ids",
      "lede",
      "generated_at",
    ])
  ) {
    throw new ApiPayloadError();
  }
  if (
    !isIdentifier(parsed.submission_id) ||
    !isIdentifier(parsed.room_id) ||
    (expectedRoomId !== undefined && parsed.room_id !== expectedRoomId) ||
    (parsed.status !== "filed" && parsed.status !== "unsupported") ||
    !isSafeIntegerAtLeast(parsed.revision, 0) ||
    !isNightWireFilingProgress(parsed.filing) ||
    parsed.filing.submission_id !== parsed.submission_id ||
    parsed.filing.room_id !== parsed.room_id ||
    parsed.filing.status !== parsed.status ||
    !Array.isArray(parsed.dispatches) ||
    !parsed.dispatches.every(isDispatchSummary) ||
    !Array.isArray(parsed.artifact_ids) ||
    !parsed.artifact_ids.every(isIdentifier) ||
    typeof parsed.generated_at !== "string" ||
    !isUtcTimestamp(parsed.generated_at)
  ) {
    throw new ApiPayloadError();
  }
  if (parsed.status === "filed") {
    if (
      parsed.scope_explanation !== null ||
      typeof parsed.lede !== "string" ||
      parsed.lede.length === 0 ||
      parsed.dispatches.length === 0 ||
      parsed.artifact_ids.length === 0
    ) {
      throw new ApiPayloadError();
    }
  } else {
    if (
      typeof parsed.scope_explanation !== "string" ||
      parsed.scope_explanation.length === 0 ||
      parsed.lede !== null ||
      parsed.dispatches.length !== 0 ||
      parsed.artifact_ids.length !== 0
    ) {
      throw new ApiPayloadError();
    }
  }
  return parsed as unknown as SubmissionResult;
}

export function parseNightWireMandateUpdateResultText(
  rawPayload: string,
  expectedRoomId?: Identifier,
): MandateUpdateResult {
  const { parsed, exactIntegers } = parseStrictJsonPayload(rawPayload, MAX_JSON_PAYLOAD_BYTES, {
    integerKeys: mandateUpdateIntegerKeys,
  });
  if (exactIntegers.get("room_revision") === undefined) {
    throw new ApiPayloadError();
  }
  if (
    !isRecord(parsed) ||
    !hasAllowedKeys(
      parsed,
      ["mandate", "room_revision", "changed", "rebrief_status"],
      ["superseded_artifact_id", "briefing_artifact_id", "comparison"],
    ) ||
    !isRecord(parsed.mandate) ||
    !isIdentifier(parsed.mandate.room_id) ||
    (expectedRoomId !== undefined && parsed.mandate.room_id !== expectedRoomId) ||
    parsed.mandate.kind !== "mandate" ||
    !isNightWireArtifact(parsed.mandate, parsed.mandate.room_id) ||
    !isSafeIntegerAtLeast(parsed.room_revision, 0) ||
    typeof parsed.changed !== "boolean" ||
    (parsed.rebrief_status !== "queued" &&
      parsed.rebrief_status !== "completed" &&
      parsed.rebrief_status !== "unchanged") ||
    !isOptionalNullableIdentifier(parsed.superseded_artifact_id) ||
    !isOptionalNullableIdentifier(parsed.briefing_artifact_id) ||
    (parsed.comparison !== undefined &&
      !isRebriefComparisonSummary(parsed.comparison, parsed.mandate.room_id))
  ) {
    throw new ApiPayloadError();
  }
  if (parsed.changed === false) {
    if (
      parsed.rebrief_status !== "unchanged" ||
      (parsed.superseded_artifact_id !== undefined && parsed.superseded_artifact_id !== null) ||
      (parsed.briefing_artifact_id !== undefined && parsed.briefing_artifact_id !== null) ||
      parsed.comparison !== undefined
    ) {
      throw new ApiPayloadError();
    }
  } else {
    if (parsed.rebrief_status === "unchanged") {
      throw new ApiPayloadError();
    }
    if (parsed.rebrief_status === "completed" && !isIdentifier(parsed.briefing_artifact_id)) {
      throw new ApiPayloadError();
    }
  }
  return parsed as unknown as MandateUpdateResult;
}

function isValidSessionPrincipal(value: unknown): value is Principal {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["principal_id", "kind", "display_name", "role", "owner_principal_id"],
      ["handle"],
    ) ||
    !isIdentifier(value.principal_id) ||
    typeof value.display_name !== "string" ||
    (value.handle !== undefined && typeof value.handle !== "string")
  ) {
    return false;
  }

  if (value.kind === "human") {
    return (value.role === "owner" || value.role === "member") && value.owner_principal_id === null;
  }

  if (value.kind === "bot") {
    return (
      value.role === "bot" &&
      typeof value.owner_principal_id === "string" &&
      PRINCIPAL_ID_PATTERN.test(value.owner_principal_id)
    );
  }

  return false;
}

export function parseNightWireSessionText(rawPayload: string): Session {
  const { parsed } = parseStrictJsonPayload(rawPayload, MAX_JSON_PAYLOAD_BYTES, {
    integerKeys: noIntegerKeys,
  });
  return parseNightWireSession(parsed);
}

export function parseNightWireSession(parsed: unknown): Session {
  if (
    !isRecord(parsed) ||
    !hasExactKeys(parsed, ["session_id", "principal", "mode", "issued_at", "expires_at"]) ||
    typeof parsed.session_id !== "string" ||
    !SESSION_ID_PATTERN.test(parsed.session_id) ||
    (parsed.mode !== "synthetic" && parsed.mode !== "live") ||
    typeof parsed.issued_at !== "string" ||
    !isUtcTimestamp(parsed.issued_at) ||
    typeof parsed.expires_at !== "string" ||
    !isUtcTimestamp(parsed.expires_at) ||
    !isValidSessionPrincipal(parsed.principal)
  ) {
    throw new ApiPayloadError();
  }
  return parsed as unknown as Session;
}

/**
 * Monotonic snapshot convergence for Night Wire:
 * rejects cross-room snapshots and ignores any incoming snapshot whose
 * `watermark.event_seq`, `revision`, or `room.revision` would regress state.
 */
export function convergeNightWireSnapshot(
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
    normalizedIncoming.revision < current.revision ||
    normalizedIncoming.room.revision < current.room.revision
  ) {
    return { snapshot: current, applied: false };
  }
  return { snapshot: normalizedIncoming, applied: true };
}

/** Returns active specialist bot participants in authoritative server order. */
export function selectNightWireDeskAgents(
  participants: readonly Participant[],
): readonly Participant[] {
  return participants.filter(
    (participant) => participant.kind === "bot" && participant.status !== "removed",
  );
}

/** Selects the current authoritative artifact of a given kind from a snapshot. */
export function selectCurrentArtifact<K extends Artifact["kind"]>(
  artifacts: readonly Artifact[],
  kind: K,
): Extract<Artifact, { kind: K }> | null {
  let latest: Extract<Artifact, { kind: K }> | null = null;
  for (const artifact of artifacts) {
    if (artifact.kind === kind && artifact.status === "current") {
      const typed = artifact as Extract<Artifact, { kind: K }>;
      if (latest === null || typed.revision >= latest.revision) {
        latest = typed;
      }
    }
  }
  return latest;
}

/** Returns preserved briefing versions ordered newest version first. */
export function selectBriefingVersions(
  artifacts: readonly Artifact[],
): readonly BriefingArtifact[] {
  return artifacts
    .filter((artifact): artifact is BriefingArtifact => artifact.kind === "briefing")
    .sort((left, right) => right.version - left.version || right.revision - left.revision);
}
