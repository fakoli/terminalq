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

export type CatalystCategory = ContractSchemas["CatalystCategory"];
export type CatalystConfidence = ContractSchemas["CatalystConfidence"];
export type CatalystTickerOrigin = ContractSchemas["CatalystTickerOrigin"];
export type CatalystEvent = ContractSchemas["CatalystEvent"];
export type RoomCatalystsResponse = ContractSchemas["RoomCatalystsResponse"];

export interface RoomCatalystsQuery {
  readonly horizonDays?: number;
  readonly ticker?: string;
  readonly category?: CatalystCategory;
}

export class CatalystsApiError extends Error {
  readonly status: number;
  readonly detail: string;

  constructor(status: number, detail: string) {
    super(detail || `Catalysts request failed (HTTP ${status})`);
    this.name = "CatalystsApiError";
    this.status = status;
    this.detail = detail;
  }
}

export interface CatalystsApiClient {
  list(
    roomId: string,
    query?: RoomCatalystsQuery,
    signal?: AbortSignal,
  ): Promise<RoomCatalystsResponse>;
}

const MAX_CATALYSTS_RESPONSE_BYTES = 256 * 1024;
const ROOM_ID_PATTERN = /^room_[a-z0-9][a-z0-9_.-]*$/;
const ID_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const TICKER_PATTERN = /^[A-Z0-9][A-Z0-9.-]{0,15}$/;

const CATEGORIES: ReadonlySet<string> = new Set([
  "fomc",
  "bls_macro",
  "sec_filing_window",
  "earnings_byo",
  "custom_byo",
]);

const CONFIDENCES: ReadonlySet<string> = new Set([
  "official_schedule",
  "estimated_from_filing_history",
  "user_supplied",
]);

const TICKER_ORIGINS: ReadonlySet<string> = new Set([
  "macro_public",
  "room_watched",
  "portfolio_granted",
]);

const WORKFLOW_COMMANDS: ReadonlySet<string> = new Set([
  "brief",
  "compare",
  "earnings",
  "macro",
]);

const MODES: ReadonlySet<string> = new Set(["synthetic", "live"]);

const CATALYST_INTEGER_KEYS = new Set(["horizon_days", "total"]);

function isCatalystEvent(value: unknown): value is CatalystEvent {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "catalyst_id",
        "dedupe_key",
        "category",
        "title",
        "ticker",
        "ticker_origin",
        "scheduled_at",
        "window_start_at",
        "window_end_at",
        "confidence",
        "confidence_label",
        "source_provider_id",
        "license_class",
        "attribution_text",
        "source_url",
        "filing_cadence_basis",
        "recommended_workflow",
      ],
      [],
    ) &&
    typeof value.catalyst_id === "string" &&
    ID_PATTERN.test(value.catalyst_id) &&
    typeof value.dedupe_key === "string" &&
    value.dedupe_key.length > 0 &&
    value.dedupe_key.length <= 160 &&
    typeof value.category === "string" &&
    CATEGORIES.has(value.category) &&
    typeof value.title === "string" &&
    value.title.length > 0 &&
    value.title.length <= 200 &&
    (value.ticker === null ||
      (typeof value.ticker === "string" && TICKER_PATTERN.test(value.ticker))) &&
    typeof value.ticker_origin === "string" &&
    TICKER_ORIGINS.has(value.ticker_origin) &&
    typeof value.scheduled_at === "string" &&
    isUtcTimestamp(value.scheduled_at) &&
    (value.window_start_at === null ||
      (typeof value.window_start_at === "string" && isUtcTimestamp(value.window_start_at))) &&
    (value.window_end_at === null ||
      (typeof value.window_end_at === "string" && isUtcTimestamp(value.window_end_at))) &&
    typeof value.confidence === "string" &&
    CONFIDENCES.has(value.confidence) &&
    typeof value.confidence_label === "string" &&
    value.confidence_label.length > 0 &&
    value.confidence_label.length <= 120 &&
    typeof value.source_provider_id === "string" &&
    value.source_provider_id.length > 0 &&
    typeof value.license_class === "string" &&
    value.license_class.length > 0 &&
    typeof value.attribution_text === "string" &&
    value.attribution_text.length > 0 &&
    value.attribution_text.length <= 320 &&
    (value.source_url === null || typeof value.source_url === "string") &&
    (value.filing_cadence_basis === null ||
      (typeof value.filing_cadence_basis === "string" &&
        value.filing_cadence_basis.length <= 240)) &&
    (value.recommended_workflow === null ||
      (typeof value.recommended_workflow === "string" &&
        WORKFLOW_COMMANDS.has(value.recommended_workflow)))
  );
}

export function isRoomCatalystsResponse(value: unknown): value is RoomCatalystsResponse {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "room_id",
        "mode",
        "generated_at",
        "horizon_days",
        "portfolio_grant_active",
        "watched_tickers",
        "items",
        "total",
        "disclaimers",
      ],
      [],
    ) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    typeof value.mode === "string" &&
    MODES.has(value.mode) &&
    typeof value.generated_at === "string" &&
    isUtcTimestamp(value.generated_at) &&
    typeof value.horizon_days === "number" &&
    Number.isInteger(value.horizon_days) &&
    value.horizon_days >= 1 &&
    value.horizon_days <= 365 &&
    typeof value.portfolio_grant_active === "boolean" &&
    Array.isArray(value.watched_tickers) &&
    value.watched_tickers.length <= 50 &&
    value.watched_tickers.every((t) => typeof t === "string" && TICKER_PATTERN.test(t)) &&
    Array.isArray(value.items) &&
    value.items.length <= 200 &&
    value.items.every(isCatalystEvent) &&
    typeof value.total === "number" &&
    Number.isInteger(value.total) &&
    value.total >= 0 &&
    Array.isArray(value.disclaimers) &&
    value.disclaimers.length >= 1 &&
    value.disclaimers.length <= 8 &&
    value.disclaimers.every((d) => typeof d === "string" && d.length > 0 && d.length <= 320)
  );
}

export function createCatalystsClient(
  fetchImpl: FetchImplementation = fetch,
): CatalystsApiClient {
  return {
    async list(roomId, query, signal) {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new CatalystsApiError(400, "Choose a valid room to view upcoming catalysts.");
      }

      const params = new URLSearchParams();
      if (query?.horizonDays !== undefined) {
        params.set("horizon_days", String(query.horizonDays));
      }
      if (query?.ticker !== undefined && query.ticker.trim().length > 0) {
        params.set("ticker", query.ticker.trim().toUpperCase());
      }
      if (query?.category !== undefined) {
        params.set("category", query.category);
      }

      const qs = params.toString();
      const url = `/api/v1/rooms/${encodeURIComponent(roomId)}/catalysts${qs ? `?${qs}` : ""}`;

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
        if (hasMediaType(response.headers.get("content-type"), "application/problem+json")) {
          const text = await readBoundedResponseText(response, MAX_CATALYSTS_RESPONSE_BYTES);
          try {
            const raw = parseStrictJsonPayload(text, MAX_CATALYSTS_RESPONSE_BYTES, {
              integerKeys: new Set<string>(),
            }).parsed;
            if (isRecord(raw) && typeof raw.detail === "string" && raw.detail.length > 0) {
              throw new CatalystsApiError(response.status, raw.detail);
            }
          } catch (err) {
            if (err instanceof CatalystsApiError) throw err;
          }
          throw await parseProblemResponse(
            new Response(text, { status: response.status, headers: response.headers }),
          );
        }
        throw new CatalystsApiError(
          response.status,
          `Could not load upcoming catalysts (HTTP ${response.status}).`,
        );
      }

      if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
        throw new ApiPayloadError();
      }

      const text = await readBoundedResponseText(response, MAX_CATALYSTS_RESPONSE_BYTES);
      const parsed = parseStrictJsonPayload(text, MAX_CATALYSTS_RESPONSE_BYTES, {
        integerKeys: CATALYST_INTEGER_KEYS,
      }).parsed;

      if (!isRoomCatalystsResponse(parsed)) {
        throw new ApiPayloadError();
      }
      return parsed;
    },
  };
}
