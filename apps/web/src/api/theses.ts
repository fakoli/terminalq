import {
  ApiPayloadError,
  hasAllowedKeys,
  hasMediaType,
  isRecord,
  isUtcTimestamp,
  parseProblemResponse,
  type ContractSchemas,
  type FetchImplementation,
} from "./client";
import { parseStrictJsonPayload, readBoundedResponseText } from "../nightwire/api";

export type ThesisStance = ContractSchemas["ThesisStance"];
export type ThesisReviewStatus = ContractSchemas["ThesisReviewStatus"];
export type ThesisEntry = ContractSchemas["ThesisEntry"];
export type ThesisEntryListResponse = ContractSchemas["ThesisEntryListResponse"];
export type ThesisCreateRequest = ContractSchemas["ThesisCreateRequest"];
export type ThesisUpdateRequest = ContractSchemas["ThesisUpdateRequest"];
export type ThesisDeleteResult = ContractSchemas["ThesisDeleteResult"];

export interface RoomThesesQuery {
  readonly ticker?: string;
  readonly stance?: ThesisStance;
  readonly dueOnly?: boolean;
}

export class ThesesApiError extends Error {
  readonly status: number;
  readonly code: string | null;
  readonly detail: string;

  constructor(status: number, detail: string, code: string | null = null) {
    super(detail || `Thesis journal request failed (HTTP ${status})`);
    this.name = "ThesesApiError";
    this.status = status;
    this.code = code;
    this.detail = detail;
  }
}

export interface ThesesApiClient {
  list(
    roomId: string,
    query?: RoomThesesQuery,
    signal?: AbortSignal,
  ): Promise<ThesisEntryListResponse>;
  create(
    roomId: string,
    request: ThesisCreateRequest,
    signal?: AbortSignal,
  ): Promise<ThesisEntry>;
  update(
    roomId: string,
    thesisId: string,
    request: ThesisUpdateRequest,
    signal?: AbortSignal,
  ): Promise<ThesisEntry>;
  remove(
    roomId: string,
    thesisId: string,
    signal?: AbortSignal,
  ): Promise<ThesisDeleteResult>;
}

const MAX_THESES_RESPONSE_BYTES = 512 * 1024;
const ROOM_ID_PATTERN = /^room_[a-z0-9][a-z0-9_.-]*$/;
const ID_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const TICKER_PATTERN = /^[A-Z0-9][A-Z0-9.-]{0,15}$/;
const CURRENCY_PATTERN = /^[A-Z]{3}$/;

const STANCES: ReadonlySet<string> = new Set(["watch", "hold", "trim", "pass"]);
const STANCE_LABELS: ReadonlySet<string> = new Set(["Watch", "Hold", "Trim", "Pass"]);
const REVIEW_STATUSES: ReadonlySet<string> = new Set([
  "upcoming",
  "due",
  "reviewed",
  "invalidated",
  "archived",
]);

const THESIS_INTEGER_KEYS = new Set(["reference_price_cents", "revision", "total", "due_count"]);

export function isThesisEntry(value: unknown): value is ThesisEntry {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "thesis_id",
        "room_id",
        "author_principal_id",
        "ticker",
        "topic",
        "stance",
        "stance_label",
        "reference_price_cents",
        "reference_price_display",
        "reference_price_currency",
        "reference_as_of",
        "thesis_summary",
        "invalidation_trigger",
        "target_review_at",
        "review_status",
        "review_status_label",
        "linked_brief_id",
        "linked_artifact_id",
        "revision",
        "created_at",
        "updated_at",
      ],
      ["reviewed_at", "outcome_note"],
    ) &&
    typeof value.thesis_id === "string" &&
    ID_PATTERN.test(value.thesis_id) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    typeof value.author_principal_id === "string" &&
    ID_PATTERN.test(value.author_principal_id) &&
    (value.ticker === null ||
      (typeof value.ticker === "string" && TICKER_PATTERN.test(value.ticker))) &&
    typeof value.topic === "string" &&
    value.topic.length >= 1 &&
    value.topic.length <= 160 &&
    typeof value.stance === "string" &&
    STANCES.has(value.stance) &&
    typeof value.stance_label === "string" &&
    STANCE_LABELS.has(value.stance_label) &&
    (value.reference_price_cents === null ||
      (typeof value.reference_price_cents === "number" &&
        Number.isInteger(value.reference_price_cents) &&
        value.reference_price_cents >= 0)) &&
    (value.reference_price_display === null ||
      (typeof value.reference_price_display === "string" &&
        value.reference_price_display.length <= 40)) &&
    (value.reference_price_currency === null ||
      (typeof value.reference_price_currency === "string" &&
        CURRENCY_PATTERN.test(value.reference_price_currency))) &&
    (value.reference_as_of === null ||
      (typeof value.reference_as_of === "string" && isUtcTimestamp(value.reference_as_of))) &&
    typeof value.thesis_summary === "string" &&
    value.thesis_summary.length >= 1 &&
    value.thesis_summary.length <= 2000 &&
    typeof value.invalidation_trigger === "string" &&
    value.invalidation_trigger.length >= 1 &&
    value.invalidation_trigger.length <= 600 &&
    typeof value.target_review_at === "string" &&
    isUtcTimestamp(value.target_review_at) &&
    typeof value.review_status === "string" &&
    REVIEW_STATUSES.has(value.review_status) &&
    typeof value.review_status_label === "string" &&
    value.review_status_label.length >= 1 &&
    value.review_status_label.length <= 64 &&
    (value.reviewed_at === undefined ||
      value.reviewed_at === null ||
      (typeof value.reviewed_at === "string" && isUtcTimestamp(value.reviewed_at))) &&
    (value.outcome_note === undefined ||
      value.outcome_note === null ||
      (typeof value.outcome_note === "string" && value.outcome_note.length <= 1000)) &&
    (value.linked_brief_id === null ||
      (typeof value.linked_brief_id === "string" && ID_PATTERN.test(value.linked_brief_id))) &&
    (value.linked_artifact_id === null ||
      (typeof value.linked_artifact_id === "string" &&
        ID_PATTERN.test(value.linked_artifact_id))) &&
    typeof value.revision === "number" &&
    Number.isInteger(value.revision) &&
    value.revision >= 1 &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

export function isThesisEntryListResponse(value: unknown): value is ThesisEntryListResponse {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["room_id", "items", "total", "due_count"], []) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    Array.isArray(value.items) &&
    value.items.length <= 500 &&
    value.items.every((item) => isThesisEntry(item) && item.room_id === value.room_id) &&
    typeof value.total === "number" &&
    Number.isInteger(value.total) &&
    value.total >= 0 &&
    typeof value.due_count === "number" &&
    Number.isInteger(value.due_count) &&
    value.due_count >= 0
  );
}

export function isThesisDeleteResult(value: unknown): value is ThesisDeleteResult {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["thesis_id", "room_id", "deleted"], []) &&
    typeof value.thesis_id === "string" &&
    ID_PATTERN.test(value.thesis_id) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    typeof value.deleted === "boolean"
  );
}

async function throwErrorResponse(response: Response, fallbackMessage: string): Promise<never> {
  if (hasMediaType(response.headers.get("content-type"), "application/problem+json")) {
    const text = await readBoundedResponseText(response, MAX_THESES_RESPONSE_BYTES);
    try {
      const raw = parseStrictJsonPayload(text, MAX_THESES_RESPONSE_BYTES, {
        integerKeys: new Set<string>(),
      }).parsed;
      if (isRecord(raw) && typeof raw.detail === "string" && raw.detail.length > 0) {
        const code = typeof raw.code === "string" ? raw.code : null;
        throw new ThesesApiError(response.status, raw.detail, code);
      }
    } catch (err) {
      if (err instanceof ThesesApiError) {
        throw err;
      }
    }
    throw await parseProblemResponse(
      new Response(text, { status: response.status, headers: response.headers }),
    );
  }
  throw new ThesesApiError(response.status, `${fallbackMessage} (HTTP ${response.status}).`);
}

async function parseJsonBody(response: Response): Promise<unknown> {
  if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
    throw new ApiPayloadError();
  }
  const text = await readBoundedResponseText(response, MAX_THESES_RESPONSE_BYTES);
  return parseStrictJsonPayload(text, MAX_THESES_RESPONSE_BYTES, {
    integerKeys: THESIS_INTEGER_KEYS,
  }).parsed;
}

export function createThesesClient(fetchImpl: FetchImplementation = fetch): ThesesApiClient {
  return {
    async list(roomId, query, signal) {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new ThesesApiError(400, "Choose a valid room to view the thesis journal.");
      }

      const params = new URLSearchParams();
      if (query?.ticker !== undefined && query.ticker.trim().length > 0) {
        params.set("ticker", query.ticker.trim().toUpperCase());
      }
      if (query?.stance !== undefined) {
        params.set("stance", query.stance);
      }
      if (query?.dueOnly === true) {
        params.set("due_only", "true");
      }

      const qs = params.toString();
      const url = `/api/v1/rooms/${encodeURIComponent(roomId)}/theses${qs ? `?${qs}` : ""}`;
      const response = await fetchImpl(url, {
        method: "GET",
        credentials: "same-origin",
        cache: "no-store",
        signal,
        headers: {
          Accept: "application/json, application/problem+json",
        },
      });

      if (!response.ok) {
        await throwErrorResponse(response, "Could not load thesis journal entries");
      }
      const parsed = await parseJsonBody(response);
      if (!isThesisEntryListResponse(parsed) || parsed.room_id !== roomId) {
        throw new ApiPayloadError();
      }
      return parsed;
    },

    async create(roomId, request, signal) {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new ThesesApiError(400, "Choose a valid room to record a thesis entry.");
      }
      const url = `/api/v1/rooms/${encodeURIComponent(roomId)}/theses`;
      const response = await fetchImpl(url, {
        method: "POST",
        credentials: "same-origin",
        cache: "no-store",
        signal,
        headers: {
          Accept: "application/json, application/problem+json",
          "Content-Type": "application/json",
        },
        body: JSON.stringify(request),
      });

      if (!response.ok) {
        await throwErrorResponse(response, "Could not create thesis entry");
      }
      const parsed = await parseJsonBody(response);
      if (!isThesisEntry(parsed) || parsed.room_id !== roomId) {
        throw new ApiPayloadError();
      }
      return parsed;
    },

    async update(roomId, thesisId, request, signal) {
      if (!ROOM_ID_PATTERN.test(roomId) || !ID_PATTERN.test(thesisId)) {
        throw new ThesesApiError(400, "Invalid room or thesis identifier.");
      }
      const url = `/api/v1/rooms/${encodeURIComponent(roomId)}/theses/${encodeURIComponent(thesisId)}`;
      const response = await fetchImpl(url, {
        method: "PATCH",
        credentials: "same-origin",
        cache: "no-store",
        signal,
        headers: {
          Accept: "application/json, application/problem+json",
          "Content-Type": "application/json",
        },
        body: JSON.stringify(request),
      });

      if (!response.ok) {
        await throwErrorResponse(response, "Could not update thesis entry");
      }
      const parsed = await parseJsonBody(response);
      if (!isThesisEntry(parsed) || parsed.room_id !== roomId || parsed.thesis_id !== thesisId) {
        throw new ApiPayloadError();
      }
      return parsed;
    },

    async remove(roomId, thesisId, signal) {
      if (!ROOM_ID_PATTERN.test(roomId) || !ID_PATTERN.test(thesisId)) {
        throw new ThesesApiError(400, "Invalid room or thesis identifier.");
      }
      const url = `/api/v1/rooms/${encodeURIComponent(roomId)}/theses/${encodeURIComponent(thesisId)}`;
      const response = await fetchImpl(url, {
        method: "DELETE",
        credentials: "same-origin",
        cache: "no-store",
        signal,
        headers: {
          Accept: "application/json, application/problem+json",
        },
      });

      if (!response.ok) {
        await throwErrorResponse(response, "Could not delete thesis entry");
      }
      const parsed = await parseJsonBody(response);
      if (
        !isThesisDeleteResult(parsed) ||
        parsed.room_id !== roomId ||
        parsed.thesis_id !== thesisId
      ) {
        throw new ApiPayloadError();
      }
      return parsed;
    },
  };
}
