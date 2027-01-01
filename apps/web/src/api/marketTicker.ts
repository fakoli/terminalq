import {
  ApiPayloadError,
  ApiResponseError,
  hasExactKeys,
  isRecord,
  isUtcTimestamp,
} from "./client";
import type { components } from "./schema";
import { parseStrictJsonPayload } from "../nightwire/api";

export type MarketTickerQuote = components["schemas"]["MarketTickerQuote"];
export type MarketTickerResponse = components["schemas"]["MarketTickerResponse"];

const MAX_TICKER_PAYLOAD_BYTES = 64 * 1024;
const TICKER_SYMBOL_RE = /^[A-Z0-9^][A-Z0-9.\-^=]{0,15}$/;
const TICKER_DIRECTIONS = new Set(["up", "down", "flat"]);
const TICKER_ORIGINS = new Set(["custom", "portfolio", "room", "default"]);
const TICKER_STATUSES = new Set(["ok", "stale", "unavailable"]);
const TICKER_MODES = new Set(["synthetic", "live"]);

const RESPONSE_KEYS = [
  "mode",
  "source_label",
  "delayed",
  "fetched_at",
  "room_aware_applied",
  "default_symbols",
  "quotes",
];

const QUOTE_REQUIRED_KEYS = [
  "symbol",
  "price_display",
  "change_pct_display",
  "direction",
  "origin",
  "status",
];

const QUOTE_ALLOWED_KEYS = new Set([
  ...QUOTE_REQUIRED_KEYS,
  "name",
  "currency",
  "observed_at",
]);

function isValidQuote(value: unknown): value is MarketTickerQuote {
  if (!isRecord(value)) return false;
  for (const key of QUOTE_REQUIRED_KEYS) {
    if (!(key in value)) return false;
  }
  for (const key of Object.keys(value)) {
    if (!QUOTE_ALLOWED_KEYS.has(key)) return false;
  }
  if (typeof value.symbol !== "string" || !TICKER_SYMBOL_RE.test(value.symbol)) return false;
  if (typeof value.price_display !== "string" || value.price_display.length === 0) return false;
  if (typeof value.change_pct_display !== "string" || value.change_pct_display.length === 0) {
    return false;
  }
  if (typeof value.direction !== "string" || !TICKER_DIRECTIONS.has(value.direction)) return false;
  if (typeof value.origin !== "string" || !TICKER_ORIGINS.has(value.origin)) return false;
  if (typeof value.status !== "string" || !TICKER_STATUSES.has(value.status)) return false;
  if ("name" in value && value.name !== undefined && typeof value.name !== "string") return false;
  if (
    "currency" in value &&
    value.currency !== undefined &&
    (typeof value.currency !== "string" || !/^[A-Za-z]{3}$/.test(value.currency))
  ) {
    return false;
  }
  if (
    "observed_at" in value &&
    value.observed_at !== undefined &&
    (typeof value.observed_at !== "string" || !isUtcTimestamp(value.observed_at))
  ) {
    return false;
  }
  return true;
}

export function parseMarketTickerResponse(raw: string): MarketTickerResponse {
  const { parsed } = parseStrictJsonPayload(raw, MAX_TICKER_PAYLOAD_BYTES, {
    integerKeys: new Set(),
  });
  if (
    !isRecord(parsed) ||
    !hasExactKeys(parsed, RESPONSE_KEYS) ||
    typeof parsed.mode !== "string" ||
    !TICKER_MODES.has(parsed.mode) ||
    typeof parsed.source_label !== "string" ||
    parsed.source_label.trim().length === 0 ||
    typeof parsed.delayed !== "boolean" ||
    typeof parsed.fetched_at !== "string" ||
    !isUtcTimestamp(parsed.fetched_at) ||
    typeof parsed.room_aware_applied !== "boolean" ||
    !Array.isArray(parsed.default_symbols) ||
    parsed.default_symbols.length > 16 ||
    !parsed.default_symbols.every((s) => typeof s === "string" && TICKER_SYMBOL_RE.test(s)) ||
    !Array.isArray(parsed.quotes) ||
    parsed.quotes.length > 16 ||
    !parsed.quotes.every(isValidQuote)
  ) {
    throw new ApiPayloadError();
  }
  return parsed as MarketTickerResponse;
}

export interface FetchMarketTickerOptions {
  readonly symbols?: readonly string[];
  readonly roomId?: string | null;
  readonly roomAware?: boolean;
  readonly signal?: AbortSignal;
}

export async function fetchMarketTicker({
  symbols,
  roomId,
  roomAware = true,
  signal,
}: FetchMarketTickerOptions): Promise<MarketTickerResponse> {
  const params = new URLSearchParams();
  if (symbols && symbols.length > 0) {
    params.set("symbols", symbols.join(","));
  }
  if (roomId) {
    params.set("room_id", roomId);
  }
  params.set("room_aware", roomAware ? "true" : "false");

  const response = await fetch(`/api/v1/market/ticker?${params.toString()}`, {
    method: "GET",
    credentials: "include",
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) {
    throw new ApiResponseError(response.status, "Market ticker request failed.");
  }
  const text = await response.text();
  return parseMarketTickerResponse(text);
}
