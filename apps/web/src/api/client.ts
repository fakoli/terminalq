export type RoomProfile = "night_wire" | "general";
export type RoomRole = "owner" | "member" | "bot";

export interface RoomSummary {
  readonly room_id: string;
  readonly title: string;
  readonly profile: RoomProfile;
  readonly revision: number;
  readonly role: RoomRole;
  readonly participant_count: number;
  readonly contribution_count: number;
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

function isNonNegativeInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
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

function isAbortError(error: unknown): boolean {
  return isRecord(error) && error.name === "AbortError";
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

function authoritativeIntegerLosesPrecision(rawPayload: string): boolean {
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
      return false;
    }

    const token = rawPayload.slice(index, end + 1);
    let key: unknown;
    try {
      key = JSON.parse(token);
    } catch {
      return false;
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
      continue;
    }
    const numericValue = Number(numberToken);
    if (!Number.isInteger(numericValue) || numericValue < 0 || Number.isSafeInteger(numericValue)) {
      continue;
    }
    if (!/^\d+$/u.test(numberToken)) {
      return true;
    }
    try {
      if (BigInt(numberToken) !== BigInt(numericValue)) {
        return true;
      }
    } catch {
      return true;
    }
  }
  return false;
}

function parseRoomListText(rawPayload: string): RoomList {
  if (authoritativeIntegerLosesPrecision(rawPayload)) {
    throw new ApiPayloadError();
  }
  let payload: unknown;
  try {
    payload = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  return parseRoomList(payload);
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

      let rawPayload: string;
      try {
        rawPayload = await response.text();
      } catch (error) {
        if (isAbortError(error)) {
          throw error;
        }
        throw new ApiPayloadError();
      }
      return parseRoomListText(rawPayload);
    },
  };
}
