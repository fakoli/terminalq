import { ApiPayloadError, hasExactKeys, isRecord, isSafeIntegerAtLeast, isUtcTimestamp } from "./client";
import type { components } from "./schema";
import { parseStrictJsonPayload } from "../nightwire/api";

export type MarketHistory = components["schemas"]["MarketHistory"];
export type ChartRequest = components["schemas"]["MarketHistoryRequest"];
type Bar = components["schemas"]["MarketBar"];
const coordinates = ["open_y", "high_y", "low_y", "close_y", "volume_height"];
const priceKeys = ["open", "high", "low", "close"];
const integerKeys = new Set(["slot", ...coordinates]);
const barKeys = ["date", "volume", "direction", ...priceKeys, ...integerKeys];
const historyKeys = ["symbol", "range", "source", "fetched_at", "currency", "bars", "scale", "note"];

function isPrice(value: unknown): boolean {
  return typeof value === "string" && /^[0-9]{1,12}\.[0-9]{2,8}$/.test(value);
}

function isBar(value: unknown): value is Bar {
  return isRecord(value) && hasExactKeys(value, barKeys) &&
    isSafeIntegerAtLeast(value.slot, 0) && value.slot < 370 &&
    typeof value.date === "string" && isUtcTimestamp(`${value.date}T00:00:00Z`) &&
    typeof value.volume === "string" && /^(?:[0-9]{1,3}(?:,[0-9]{3}){0,6}|Unavailable)$/.test(value.volume) &&
    (value.direction === "up" || value.direction === "down" || value.direction === "flat") &&
    priceKeys.every(key => isPrice(value[key])) &&
    coordinates.every(key => isSafeIntegerAtLeast(value[key], 0) && value[key] <= 10000);
}

function matches(value: unknown, request: ChartRequest): value is MarketHistory {
  return isRecord(value) && hasExactKeys(value, historyKeys) &&
    value.symbol === request.symbol && value.range === request.range && value.source === "Yahoo Finance" &&
    typeof value.currency === "string" && /^[a-zA-Z]{3}$/.test(value.currency) &&
    typeof value.fetched_at === "string" && isUtcTimestamp(value.fetched_at) &&
    typeof value.note === "string" && value.note.trim().length > 0 && value.note.length <= 240 &&
    Array.isArray(value.scale) && value.scale.length === 3 && value.scale.every(isPrice) &&
    Array.isArray(value.bars) && value.bars.length >= 1 && value.bars.length <= 370 &&
    value.bars.every(isBar) &&
    value.bars.every((bar, i, bars) => !i || (bar.date > bars[i - 1].date && bar.slot > bars[i - 1].slot));
}

export function parseMarketHistory(raw: string, request: ChartRequest): MarketHistory {
  const { parsed } = parseStrictJsonPayload(raw, 256 * 1024, { integerKeys });
  if (!matches(parsed, request)) throw new ApiPayloadError();
  return parsed;
}
