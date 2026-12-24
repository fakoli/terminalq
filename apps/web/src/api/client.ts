export type RoomProfile = "night_wire" | "general";
export type RoomRole = "owner" | "member" | "bot";

export type ContractInteger = number | bigint;

export interface RoomSummary {
  readonly room_id: string;
  readonly title: string;
  readonly profile: RoomProfile;
  readonly revision: ContractInteger;
  readonly role: RoomRole;
  readonly participant_count: ContractInteger;
  readonly contribution_count: ContractInteger;
  readonly last_selected: boolean;
  readonly updated_at: string;
}

export interface RoomList {
  readonly rooms: readonly RoomSummary[];
}

export type RoomEventType = "submission.filing" | "contribution.created" | "artifact.published";

export interface RoomEventCause {
  readonly kind: "submission" | "mutation" | "system";
  readonly actor_principal_id?: string | null;
  readonly request_id?: string | null;
}

interface RoomEventEnvelope<EventType extends RoomEventType, Payload> {
  readonly event_id: string;
  readonly room_id: string;
  readonly room_seq: number;
  readonly event_type: EventType;
  readonly entity_id: string;
  readonly entity_revision: number;
  readonly cause: RoomEventCause;
  readonly occurred_at: string;
  readonly payload: Payload;
}

export interface SubmissionFilingPayload {
  readonly submission_id: string;
  readonly step_id: string;
  readonly label: string;
  readonly status: "pending" | "active" | "complete" | "skipped";
}

export interface ContributionAuthor {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
}

export interface ContributionCreatedPayload {
  readonly contribution_id: string;
  readonly order: number;
  readonly author: ContributionAuthor;
  readonly contribution_kind: "message" | "dispatch" | "synthesis";
  readonly title: string;
  readonly summary: string;
  readonly status: "filing" | "filed" | "superseded";
  readonly stance?: "supports" | "challenges" | "neutral" | null;
}

export interface ArtifactPublishedPayload {
  readonly artifact_id: string;
  readonly artifact_kind:
    | "briefing"
    | "mandate"
    | "book"
    | "ledger"
    | "verdict"
    | "watchlist";
  readonly revision: number;
  readonly version?: number | null;
  readonly status: "current" | "superseded";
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
] as const;
const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const UTC_TIMESTAMP_PATTERN = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?Z$/;
const AUTHORITATIVE_INTEGER_KEYS = new Set([
  "revision",
  "participant_count",
  "contribution_count",
]);
const JSON_NUMBER_PATTERN = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/u;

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

type AuthoritativeIntegerKey = (typeof ROOM_SUMMARY_KEYS)[3 | 5 | 6];
type AuthoritativeIntegerValues = Record<AuthoritativeIntegerKey, ContractInteger[]>;

function parseExactNonNegativeIntegerLexeme(numberToken: string): ContractInteger | null {
  const match = /^(-?)(0|[1-9]\d*)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/u.exec(numberToken);
  if (!match || match[1] === "-") {
    return null;
  }
  const [, , integerDigits, fractionDigits = "", exponentText = "0"] = match;
  const exponent = Number(exponentText);
  if (!Number.isSafeInteger(exponent)) {
    return null;
  }

  let value = BigInt(`${integerDigits}${fractionDigits}`);
  const scale = exponent - fractionDigits.length;
  if (Math.abs(scale) > 100_000) {
    return value === 0n ? 0 : null;
  }
  if (scale > 0) {
    value *= 10n ** BigInt(scale);
  } else if (scale < 0) {
    const divisor = 10n ** BigInt(-scale);
    if (value % divisor !== 0n) {
      return null;
    }
    value /= divisor;
  }

  return value <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(value) : value;
}

function authoritativeIntegerValues(rawPayload: string): AuthoritativeIntegerValues | null {
  const values: AuthoritativeIntegerValues = {
    revision: [],
    participant_count: [],
    contribution_count: [],
  };
  for (let index = 0; index < rawPayload.length; index += 1) {
    if (rawPayload[index] !== '"') {
      continue;
    }

    let end = index + 1;
    let escaped = false;
    for (; end < rawPayload.length; end += 1) {
      const character = rawPayload[end];
      if (escaped) {
        escaped = false;
      } else if (character === "\\") {
        escaped = true;
      } else if (character === '"') {
        break;
      }
    }
    if (end >= rawPayload.length) {
      return null;
    }

    const token = rawPayload.slice(index, end + 1);
    let key: unknown;
    try {
      key = JSON.parse(token);
    } catch {
      return null;
    }
    index = end;
    if (typeof key !== "string" || !AUTHORITATIVE_INTEGER_KEYS.has(key)) {
      continue;
    }

    let cursor = end + 1;
    while (/\s/u.test(rawPayload[cursor] ?? "")) {
      cursor += 1;
    }
    if (rawPayload[cursor] !== ":") {
      continue;
    }
    cursor += 1;
    while (/\s/u.test(rawPayload[cursor] ?? "")) {
      cursor += 1;
    }
    const numberToken = JSON_NUMBER_PATTERN.exec(rawPayload.slice(cursor))?.[0];
    if (!numberToken) {
      return null;
    }
    const value = parseExactNonNegativeIntegerLexeme(numberToken);
    if (value === null) {
      return null;
    }
    values[key as AuthoritativeIntegerKey].push(value);
  }
  return values;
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
  if (
    integers.revision.length !== roomCount ||
    integers.participant_count.length !== roomCount ||
    integers.contribution_count.length !== roomCount
  ) {
    throw new ApiPayloadError();
  }
  const rooms = payload.rooms.map((room, index) =>
    isRecord(room)
      ? {
          ...room,
          revision: integers.revision[index],
          participant_count: integers.participant_count[index],
          contribution_count: integers.contribution_count[index],
        }
      : room,
  );
  return parseRoomList({ ...payload, rooms });
}

function parseRoomList(value: unknown): RoomList {
  if (
    !isRecord(value) ||
    !hasExactKeys(value, ["rooms"]) ||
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

      const rawPayload = await response.text();
      return parseRoomListText(rawPayload);
    },
  };
}
