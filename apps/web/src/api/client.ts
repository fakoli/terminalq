import type { components, operations, paths } from "./schema";

export type { components, operations, paths };
export type ContractSchemas = components["schemas"];
export type ContractOperations = operations;
export type ContractPaths = paths;

export type Identifier = ContractSchemas["Identifier"];
export type Timestamp = ContractSchemas["Timestamp"];
export type Health = ContractSchemas["Health"];
export type BootstrapRequest = ContractSchemas["BootstrapRequest"];
export type PrincipalSummary = ContractSchemas["PrincipalSummary"];
export type Principal = ContractSchemas["Principal"];
export type Session = ContractSchemas["Session"];
export type RoomDescriptor = ContractSchemas["RoomDescriptor"];
export type Participant = ContractSchemas["Participant"];
export type Watermark = ContractSchemas["Watermark"];
export type DissentItem = ContractSchemas["DissentItem"];
export type EvidenceItem = ContractSchemas["EvidenceItem"];
export type FilingStep = ContractSchemas["FilingStep"];
export type FilingProgress = ContractSchemas["FilingProgress"];
export type DispatchSummary = ContractSchemas["DispatchSummary"];
export type Contribution = ContractSchemas["Contribution"];
export type BriefingArtifact = ContractSchemas["BriefingArtifact"];
export type MandateCap = ContractSchemas["MandateCap"];
export type MandateTarget = ContractSchemas["MandateTarget"];
export type MandateArtifact = ContractSchemas["MandateArtifact"];
export type Position = ContractSchemas["Position"];
export type BookTotals = ContractSchemas["BookTotals"];
export type BookArtifact = ContractSchemas["BookArtifact"];
export type LedgerEntry = ContractSchemas["LedgerEntry"];
export type LedgerArtifact = ContractSchemas["LedgerArtifact"];
export type VerdictArtifact = ContractSchemas["VerdictArtifact"];
export type WatchlistItem = ContractSchemas["WatchlistItem"];
export type WatchlistArtifact = ContractSchemas["WatchlistArtifact"];
export type Artifact = ContractSchemas["Artifact"];
export type SnapshotCounts = ContractSchemas["SnapshotCounts"];
export type RoomSnapshot = ContractSchemas["RoomSnapshot"];
export type SubmissionRequest = ContractSchemas["SubmissionRequest"];
export type SubmissionResult = ContractSchemas["SubmissionResult"];
export type PreferencesUpdate = ContractSchemas["PreferencesUpdate"];
export type Preferences = ContractSchemas["Preferences"];
export type ProblemFieldError = ContractSchemas["ProblemFieldError"];
export type Problem = ContractSchemas["Problem"];
export type ValidationProblem = ContractSchemas["ValidationProblem"];
export type UnauthorizedProblem = ContractSchemas["UnauthorizedProblem"];
export type BootstrapUnauthorizedProblem = ContractSchemas["BootstrapUnauthorizedProblem"];
export type ForbiddenProblem = ContractSchemas["ForbiddenProblem"];
export type NotFoundProblem = ContractSchemas["NotFoundProblem"];
export type SubmissionConflictProblem = ContractSchemas["SubmissionConflictProblem"];
export type StaleRevisionConflictProblem = ContractSchemas["StaleRevisionConflictProblem"];
export type InternalProblem = ContractSchemas["InternalProblem"];
export type UnavailableProblem = ContractSchemas["UnavailableProblem"];

type GeneratedRoomListResponse =
  operations["roomsList"]["responses"][200]["content"]["application/json"];
type GeneratedRoomSummary = GeneratedRoomListResponse["rooms"][number];
type AuthoritativeRoomIntegerField = "revision" | "participant_count" | "contribution_count";

export type RoomProfile = GeneratedRoomSummary["profile"];
export type RoomRole = GeneratedRoomSummary["role"];

export type ContractInteger = number | bigint;

export type RoomSummary = Readonly<
  Omit<GeneratedRoomSummary, AuthoritativeRoomIntegerField> & {
    readonly [Key in AuthoritativeRoomIntegerField]: GeneratedRoomSummary[Key] extends number
      ? ContractInteger
      : never;
  }
>;

export type RoomList = Readonly<
  Omit<GeneratedRoomListResponse, "rooms"> & {
    readonly rooms: readonly RoomSummary[];
  }
>;

export type RoomEventType = "submission.filing" | "contribution.created" | "artifact.published";

export interface RoomEventCause {
  readonly kind: "submission" | "mutation" | "system";
  readonly actor_principal_id?: Identifier | null;
  readonly request_id?: string | null;
}

interface RoomEventEnvelope<EventType extends RoomEventType, Payload> {
  readonly event_id: string;
  readonly room_id: Identifier;
  readonly room_seq: number;
  readonly event_type: EventType;
  readonly entity_id: Identifier;
  readonly entity_revision: number;
  readonly cause: RoomEventCause;
  readonly occurred_at: Timestamp;
  readonly payload: Payload;
}

export interface SubmissionFilingPayload {
  readonly submission_id: Identifier;
  readonly step_id: Identifier;
  readonly label: string;
  readonly status: FilingStep["status"];
}

export type ContributionAuthor = Readonly<PrincipalSummary>;

export interface ContributionCreatedPayload {
  readonly contribution_id: Identifier;
  readonly order: number;
  readonly author: ContributionAuthor;
  readonly contribution_kind: Contribution["kind"];
  readonly title: string;
  readonly summary: string;
  readonly status: Contribution["status"];
  readonly stance?: Contribution["stance"];
}

export interface ArtifactPublishedPayload {
  readonly artifact_id: Identifier;
  readonly artifact_kind: Artifact["kind"];
  readonly revision: number;
  readonly version?: number | null;
  readonly status: BriefingArtifact["status"];
}

export type SubmissionFilingEvent = RoomEventEnvelope<"submission.filing", SubmissionFilingPayload>;
export type ContributionCreatedEvent = RoomEventEnvelope<"contribution.created", ContributionCreatedPayload>;
export type ArtifactPublishedEvent = RoomEventEnvelope<"artifact.published", ArtifactPublishedPayload>;
export type RoomEvent = SubmissionFilingEvent | ContributionCreatedEvent | ArtifactPublishedEvent;

export interface RoomStreamHandlers {
  readonly onOpen: () => void;
  readonly onEvent: (event: RoomEvent) => void;
  readonly onError: (error: Error) => void;
}

export interface RoomStreamSubscription {
  close(): void;
}

export interface RoomStreamTransport {
  subscribe(roomId: string, handlers: RoomStreamHandlers): RoomStreamSubscription;
}

export interface ApiClient {
  listRooms(signal?: AbortSignal): Promise<RoomList>;
}

export type FetchImplementation = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

export interface ApiClientOptions {
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
}

export class ApiResponseError extends Error {
  readonly status: number;

  constructor(status: number) {
    super(`TerminalQ API request failed with status ${status}`);
    this.name = "ApiResponseError";
    this.status = status;
  }
}

export class ApiPayloadError extends Error {
  constructor() {
    super("TerminalQ API returned an invalid response payload");
    this.name = "ApiPayloadError";
  }
}

type AssertExactKeys<Actual extends PropertyKey, Expected extends PropertyKey> =
  Exclude<Actual, Expected> extends never
    ? Exclude<Expected, Actual> extends never
      ? true
      : never
    : never;

const ROOM_LIST_KEYS = ["rooms"] as const satisfies readonly (keyof GeneratedRoomListResponse)[];
const ROOM_SUMMARY_KEYS = [
  "room_id",
  "title",
  "profile",
  "revision",
  "role",
  "participant_count",
  "contribution_count",
  "last_selected",
  "updated_at",
] as const satisfies readonly (keyof GeneratedRoomSummary)[];

type RoomContractKeysMatchSchema = readonly [
  AssertExactKeys<(typeof ROOM_LIST_KEYS)[number], keyof GeneratedRoomListResponse>,
  AssertExactKeys<(typeof ROOM_SUMMARY_KEYS)[number], keyof GeneratedRoomSummary>,
];
const ROOM_CONTRACT_KEYS_MATCH_SCHEMA: RoomContractKeysMatchSchema = [true, true];
void ROOM_CONTRACT_KEYS_MATCH_SCHEMA;

const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const UTC_TIMESTAMP_PATTERN = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?Z$/;
const AUTHORITATIVE_INTEGER_KEYS: ReadonlySet<string> = new Set<AuthoritativeRoomIntegerField>([
  "revision",
  "participant_count",
  "contribution_count",
]);
const JSON_NUMBER_PATTERN = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/u;
const MAX_JSON_SCAN_DEPTH = 64;
const MAX_JSON_PAYLOAD_BYTES = 1_000_000;
const MAX_CONTRACT_INTEGER_DIGITS = 1024;
const MAX_INTEGER_TOKEN_LENGTH = 4096;
const UTF8_ENCODER = new TextEncoder();

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasExactKeys(value: Record<string, unknown>, expected: readonly string[]): boolean {
  const keys = Object.keys(value);
  return keys.length === expected.length && expected.every((key) => Object.hasOwn(value, key));
}

function isNonNegativeInteger(value: unknown): value is ContractInteger {
  return typeof value === "bigint"
    ? value >= 0n
    : typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isUtcTimestamp(value: string): boolean {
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

function isRoomSummary(value: unknown): value is RoomSummary {
  if (!isRecord(value) || !hasExactKeys(value, ROOM_SUMMARY_KEYS)) {
    return false;
  }
  return (
    typeof value.room_id === "string" &&
    IDENTIFIER_PATTERN.test(value.room_id) &&
    typeof value.title === "string" &&
    (value.profile === "night_wire" || value.profile === "general") &&
    isNonNegativeInteger(value.revision) &&
    (value.role === "owner" || value.role === "member" || value.role === "bot") &&
    isNonNegativeInteger(value.participant_count) &&
    isNonNegativeInteger(value.contribution_count) &&
    typeof value.last_selected === "boolean" &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

type AuthoritativeIntegerKey = AuthoritativeRoomIntegerField;
type RoomAuthoritativeIntegerValues = Record<AuthoritativeIntegerKey, ContractInteger>;
type AuthoritativeIntegerValues = readonly RoomAuthoritativeIntegerValues[];

function parseExactNonNegativeIntegerLexeme(numberToken: string): ContractInteger | null {
  if (numberToken.length > MAX_INTEGER_TOKEN_LENGTH) {
    return null;
  }
  const match = /^(-?)(0|[1-9]\d*)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/u.exec(numberToken);
  if (!match) {
    return null;
  }
  const [, sign, integerDigits, fractionDigits = "", exponentText = "0"] = match;
  const exponent = Number(exponentText);
  if (!Number.isSafeInteger(exponent)) {
    return null;
  }
  const digits = `${integerDigits}${fractionDigits}`;
  if (digits.length > MAX_CONTRACT_INTEGER_DIGITS) {
    return null;
  }
  if (/^0+$/u.test(digits)) {
    return 0;
  }

  const scale = exponent - fractionDigits.length;
  if (Math.abs(scale) > MAX_CONTRACT_INTEGER_DIGITS || digits.length + scale > MAX_CONTRACT_INTEGER_DIGITS) {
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
  if (sign === "-" && value !== 0n) {
    return null;
  }

  return value <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(value) : value;
}

function authoritativeIntegerValues(rawPayload: string): AuthoritativeIntegerValues | null {
  let cursor = 0;

  function claimNode(depth: number): boolean {
    return depth <= MAX_JSON_SCAN_DEPTH;
  }

  function skipWhitespace(): void {
    while (/\s/u.test(rawPayload[cursor] ?? "")) {
      cursor += 1;
    }
  }

  function consume(character: string): boolean {
    skipWhitespace();
    if (rawPayload[cursor] !== character) {
      return false;
    }
    cursor += 1;
    return true;
  }

  function parseString(): string | null {
    skipWhitespace();
    if (rawPayload[cursor] !== '"') {
      return null;
    }
    const start = cursor;
    cursor += 1;
    let escaped = false;
    while (cursor < rawPayload.length) {
      const character = rawPayload[cursor];
      cursor += 1;
      if (escaped) {
        escaped = false;
      } else if (character === "\\") {
        escaped = true;
      } else if (character === '"') {
        try {
          const value: unknown = JSON.parse(rawPayload.slice(start, cursor));
          return typeof value === "string" ? value : null;
        } catch {
          return null;
        }
      }
    }
    return null;
  }

  function parseNumberToken(): string | null {
    skipWhitespace();
    const numberToken = JSON_NUMBER_PATTERN.exec(rawPayload.slice(cursor))?.[0] ?? null;
    if (!numberToken) {
      return null;
    }
    cursor += numberToken.length;
    return numberToken;
  }

  function skipArray(depth: number): boolean {
    if (!consume("[")) {
      return false;
    }
    skipWhitespace();
    if (rawPayload[cursor] === "]") {
      cursor += 1;
      return true;
    }
    while (skipValue(depth + 1)) {
      skipWhitespace();
      if (rawPayload[cursor] === "]") {
        cursor += 1;
        return true;
      }
      if (rawPayload[cursor] !== ",") {
        return false;
      }
      cursor += 1;
    }
    return false;
  }

  function skipObject(depth: number): boolean {
    if (!consume("{")) {
      return false;
    }
    const keys = new Set<string>();
    skipWhitespace();
    if (rawPayload[cursor] === "}") {
      cursor += 1;
      return true;
    }
    while (true) {
      const key = parseString();
      if (key === null || keys.has(key)) {
        return false;
      }
      keys.add(key);
      if (!consume(":") || !skipValue(depth + 1)) {
        return false;
      }
      skipWhitespace();
      if (rawPayload[cursor] === "}") {
        cursor += 1;
        return true;
      }
      if (rawPayload[cursor] !== ",") {
        return false;
      }
      cursor += 1;
    }
  }

  function skipValue(depth: number): boolean {
    if (!claimNode(depth)) {
      return false;
    }
    skipWhitespace();
    const character = rawPayload[cursor];
    if (character === '"') {
      return parseString() !== null;
    }
    if (character === "{") {
      return skipObject(depth);
    }
    if (character === "[") {
      return skipArray(depth);
    }
    for (const literal of ["true", "false", "null"]) {
      if (rawPayload.startsWith(literal, cursor)) {
        cursor += literal.length;
        return true;
      }
    }
    return parseNumberToken() !== null;
  }

  function parseRoom(): RoomAuthoritativeIntegerValues | null {
    if (!claimNode(2) || !consume("{")) {
      return null;
    }
    const keys = new Set<string>();
    const integers: Partial<RoomAuthoritativeIntegerValues> = {};
    skipWhitespace();
    if (rawPayload[cursor] === "}") {
      cursor += 1;
      return null;
    }
    while (true) {
      const key = parseString();
      if (key === null || keys.has(key) || !consume(":")) {
        return null;
      }
      keys.add(key);
      if (AUTHORITATIVE_INTEGER_KEYS.has(key)) {
        if (!claimNode(3)) {
          return null;
        }
        const numberToken = parseNumberToken();
        const value = numberToken ? parseExactNonNegativeIntegerLexeme(numberToken) : null;
        if (value === null) {
          return null;
        }
        integers[key as AuthoritativeIntegerKey] = value;
      } else if (!skipValue(3)) {
        return null;
      }
      skipWhitespace();
      if (rawPayload[cursor] === "}") {
        cursor += 1;
        break;
      }
      if (rawPayload[cursor] !== ",") {
        return null;
      }
      cursor += 1;
    }
    if (
      keys.size !== ROOM_SUMMARY_KEYS.length ||
      !ROOM_SUMMARY_KEYS.every((key) => keys.has(key)) ||
      integers.revision === undefined ||
      integers.participant_count === undefined ||
      integers.contribution_count === undefined
    ) {
      return null;
    }
    return {
      revision: integers.revision,
      participant_count: integers.participant_count,
      contribution_count: integers.contribution_count,
    };
  }

  function parseRooms(): AuthoritativeIntegerValues | null {
    if (!claimNode(1) || !consume("[")) {
      return null;
    }
    const rooms: RoomAuthoritativeIntegerValues[] = [];
    skipWhitespace();
    if (rawPayload[cursor] === "]") {
      cursor += 1;
      return rooms;
    }
    while (true) {
      const room = parseRoom();
      if (!room) {
        return null;
      }
      rooms.push(room);
      skipWhitespace();
      if (rawPayload[cursor] === "]") {
        cursor += 1;
        return rooms;
      }
      if (rawPayload[cursor] !== ",") {
        return null;
      }
      cursor += 1;
    }
  }

  if (!claimNode(0) || !consume("{")) {
    return null;
  }
  const rootKeys = new Set<string>();
  let rooms: AuthoritativeIntegerValues | null = null;
  while (true) {
    skipWhitespace();
    if (rawPayload[cursor] === "}") {
      cursor += 1;
      break;
    }
    const key = parseString();
    if (key === null || rootKeys.has(key) || !consume(":")) {
      return null;
    }
    rootKeys.add(key);
    if (key === "rooms") {
      rooms = parseRooms();
      if (!rooms) {
        return null;
      }
    } else if (!skipValue(1)) {
      return null;
    }
    skipWhitespace();
    if (rawPayload[cursor] === "}") {
      cursor += 1;
      break;
    }
    if (rawPayload[cursor] !== ",") {
      return null;
    }
    cursor += 1;
  }
  skipWhitespace();
  return cursor === rawPayload.length && rootKeys.size === 1 && rootKeys.has("rooms") ? rooms : null;
}

function parseRoomListText(rawPayload: string): RoomList {
  const integers = authoritativeIntegerValues(rawPayload);
  if (!integers) {
    throw new ApiPayloadError();
  }
  let payload: unknown;
  try {
    payload = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  if (!isRecord(payload) || !Array.isArray(payload.rooms)) {
    throw new ApiPayloadError();
  }
  const roomCount = payload.rooms.length;
  if (integers.length !== roomCount) {
    throw new ApiPayloadError();
  }
  const rooms = payload.rooms.map((room, index) => {
    const roomIntegers = integers[index];
    return isRecord(room) && roomIntegers
      ? {
          ...room,
          ...roomIntegers,
        }
      : room;
  });
  return parseRoomList({ ...payload, rooms });
}

function parseRoomList(value: unknown): RoomList {
  if (
    !isRecord(value) ||
    !hasExactKeys(value, ROOM_LIST_KEYS) ||
    !Array.isArray(value.rooms) ||
    !value.rooms.every(isRoomSummary)
  ) {
    throw new ApiPayloadError();
  }
  return { rooms: value.rooms };
}

function apiUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, "")}/${path.replace(/^\//, "")}`;
}

async function readResponseBodyText(response: Response): Promise<string> {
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
      if (totalBytes > MAX_JSON_PAYLOAD_BYTES) {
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
  if (UTF8_ENCODER.encode(rawPayload).byteLength > MAX_JSON_PAYLOAD_BYTES) {
    throw new ApiPayloadError();
  }
  return rawPayload;
}

export function createApiClient(options: ApiClientOptions = {}): ApiClient {
  const baseUrl = options.baseUrl ?? "/api/v1";
  const request = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);

  return {
    async listRooms(signal) {
      const response = await request(apiUrl(baseUrl, "rooms"), {
        credentials: "same-origin",
        headers: { Accept: "application/json" },
        signal,
      });

      if (!response.ok) {
        throw new ApiResponseError(response.status);
      }

      const rawPayload = await readResponseBodyText(response);
      return parseRoomListText(rawPayload);
    },
  };
}
