import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  hasAllowedKeys,
  hasExactKeys,
  hasMediaType,
  isRecord,
  isSafeIntegerAtLeast,
  isUtcTimestamp,
  parseProblemResponse,
  type ContractSchemas,
  type FetchImplementation,
} from "./client";
import { parseStrictJsonPayload, readBoundedResponseText } from "../nightwire/api";

export type MarketCompareResponse = ContractSchemas["MarketCompareResponse"];
export type MarketCompareSeries = ContractSchemas["MarketCompareSeries"];
export type MarketCompareRiskMetric = ContractSchemas["MarketCompareRiskMetric"];
export type MarketCompareCorrelationCell = ContractSchemas["MarketCompareCorrelationCell"];
export type YieldCurveResponse = ContractSchemas["YieldCurveResponse"];
export type YieldCurveSnapshot = ContractSchemas["YieldCurveSnapshot"];
export type BreakevenTenorPoint = ContractSchemas["BreakevenTenorPoint"];
export type MacroPrintItem = ContractSchemas["MacroPrintItem"];
export type QuantSourceAttribution = ContractSchemas["QuantSourceAttribution"];
export type CompareRange = ContractSchemas["MarketPeriod"];

export class WorkbenchApiError extends Error {
  readonly status: number;
  readonly detail: string;

  constructor(status: number, detail: string) {
    super(detail || `Workbench request failed (HTTP ${status})`);
    this.name = "WorkbenchApiError";
    this.status = status;
    this.detail = detail;
  }
}

export interface VisualWorkbenchApiClient {
  compare(
    symbols: readonly string[],
    range: CompareRange,
    signal?: AbortSignal,
  ): Promise<MarketCompareResponse>;
  yieldCurve(asOf?: string, signal?: AbortSignal): Promise<YieldCurveResponse>;
}

const MAX_WORKBENCH_BYTES = 1024 * 1024;
const DATE_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const CURRENCY_PATTERN = /^[A-Z]{3}$/;
const SYMBOL_PATTERN = /^[A-Z0-9][A-Z0-9.-]{0,15}$/;
const PERIODS: ReadonlySet<string> = new Set(["1mo", "3mo", "6mo", "1y"]);
const MODES: ReadonlySet<string> = new Set(["synthetic", "live"]);
const QUANT_STATUSES: ReadonlySet<string> = new Set([
  "ok",
  "insufficient_data",
  "unavailable",
]);
const BREAKEVEN_STATUSES: ReadonlySet<string> = new Set(["ok", "unavailable"]);
const INTEGER_KEYS = new Set(["omitted_sessions_count", "observations", "maturity_months"]);

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isNullableFinite(value: unknown): boolean {
  return value === null || isFiniteNumber(value);
}

function isNullableStringOrAbsent(value: unknown): boolean {
  return value === undefined || value === null || typeof value === "string";
}

function isSourceAttribution(value: unknown): value is QuantSourceAttribution {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["provider_id", "license_class", "redistribution_allowed", "attribution_text", "observed_at"],
      ["source_url"],
    ) &&
    typeof value.provider_id === "string" &&
    value.provider_id.length > 0 &&
    typeof value.license_class === "string" &&
    value.license_class.length > 0 &&
    typeof value.redistribution_allowed === "boolean" &&
    typeof value.attribution_text === "string" &&
    value.attribution_text.length > 0 &&
    isNullableStringOrAbsent(value.source_url) &&
    typeof value.observed_at === "string" &&
    isUtcTimestamp(value.observed_at)
  );
}

function isComparePoint(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["date", "normalized_index", "close"]) &&
    typeof value.date === "string" &&
    DATE_PATTERN.test(value.date) &&
    isFiniteNumber(value.normalized_index) &&
    typeof value.close === "string" &&
    value.close.length > 0
  );
}

function isCompareSeries(value: unknown): value is MarketCompareSeries {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["symbol", "currency", "points", "return_pct", "return_display", "status"],
      ["name"],
    ) &&
    typeof value.symbol === "string" &&
    SYMBOL_PATTERN.test(value.symbol) &&
    isNullableStringOrAbsent(value.name) &&
    typeof value.currency === "string" &&
    CURRENCY_PATTERN.test(value.currency) &&
    Array.isArray(value.points) &&
    value.points.length <= 370 &&
    value.points.every(isComparePoint) &&
    isNullableFinite(value.return_pct) &&
    typeof value.return_display === "string" &&
    value.return_display.length > 0 &&
    typeof value.status === "string" &&
    QUANT_STATUSES.has(value.status)
  );
}

function isRiskMetric(value: unknown): value is MarketCompareRiskMetric {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["symbol", "annualized_volatility_pct", "max_drawdown_pct", "observations", "status"],
      [
        "annualized_volatility_display",
        "max_drawdown_display",
        "sharpe_ratio",
        "sortino_ratio",
        "beta_vs_benchmark",
      ],
    )
  ) {
    return false;
  }
  const volOk =
    value.annualized_volatility_pct === null ||
    (isFiniteNumber(value.annualized_volatility_pct) && value.annualized_volatility_pct >= 0);
  const mddOk =
    value.max_drawdown_pct === null ||
    (isFiniteNumber(value.max_drawdown_pct) && value.max_drawdown_pct <= 0);
  return (
    typeof value.symbol === "string" &&
    SYMBOL_PATTERN.test(value.symbol) &&
    volOk &&
    isNullableStringOrAbsent(value.annualized_volatility_display) &&
    mddOk &&
    isNullableStringOrAbsent(value.max_drawdown_display) &&
    (value.sharpe_ratio === undefined || isNullableFinite(value.sharpe_ratio)) &&
    (value.sortino_ratio === undefined || isNullableFinite(value.sortino_ratio)) &&
    (value.beta_vs_benchmark === undefined || isNullableFinite(value.beta_vs_benchmark)) &&
    isSafeIntegerAtLeast(value.observations, 0) &&
    typeof value.status === "string" &&
    QUANT_STATUSES.has(value.status)
  );
}

function isCorrelationCell(value: unknown): value is MarketCompareCorrelationCell {
  const corrOk =
    value !== null &&
    isRecord(value) &&
    (value.correlation === null ||
      (isFiniteNumber(value.correlation) && value.correlation >= -1 && value.correlation <= 1));
  return (
    corrOk &&
    hasAllowedKeys(
      value,
      ["row_symbol", "col_symbol", "correlation", "status"],
      ["correlation_display"],
    ) &&
    typeof value.row_symbol === "string" &&
    SYMBOL_PATTERN.test(value.row_symbol) &&
    typeof value.col_symbol === "string" &&
    SYMBOL_PATTERN.test(value.col_symbol) &&
    isNullableStringOrAbsent(value.correlation_display) &&
    typeof value.status === "string" &&
    QUANT_STATUSES.has(value.status)
  );
}

function isMarketCompareResponse(value: unknown): value is MarketCompareResponse {
  if (
    !isRecord(value) ||
    !hasExactKeys(value, [
      "mode",
      "symbols",
      "range",
      "base_index",
      "aligned_sessions",
      "omitted_sessions_count",
      "series",
      "risk_summary",
      "formula_id",
      "currency",
      "price_return_disclaimer",
      "source_attributions",
      "as_of",
    ])
  ) {
    return false;
  }
  const rs = value.risk_summary;
  const riskValid =
    isRecord(rs) &&
    hasAllowedKeys(rs, ["status", "metrics", "correlation_matrix"], [
      "benchmark_symbol",
      "risk_free_rate_pct",
    ]) &&
    typeof rs.status === "string" &&
    QUANT_STATUSES.has(rs.status) &&
    isNullableStringOrAbsent(rs.benchmark_symbol) &&
    (rs.risk_free_rate_pct === undefined || isNullableFinite(rs.risk_free_rate_pct)) &&
    Array.isArray(rs.metrics) &&
    rs.metrics.length <= 5 &&
    rs.metrics.every(isRiskMetric) &&
    Array.isArray(rs.correlation_matrix) &&
    rs.correlation_matrix.every(isCorrelationCell);

  return (
    typeof value.mode === "string" &&
    MODES.has(value.mode) &&
    Array.isArray(value.symbols) &&
    value.symbols.length >= 2 &&
    value.symbols.length <= 5 &&
    value.symbols.every((s) => typeof s === "string" && SYMBOL_PATTERN.test(s)) &&
    typeof value.range === "string" &&
    PERIODS.has(value.range) &&
    value.base_index === 100 &&
    Array.isArray(value.aligned_sessions) &&
    value.aligned_sessions.length <= 370 &&
    value.aligned_sessions.every((d) => typeof d === "string" && DATE_PATTERN.test(d)) &&
    isSafeIntegerAtLeast(value.omitted_sessions_count, 0) &&
    Array.isArray(value.series) &&
    value.series.length >= 2 &&
    value.series.length <= 5 &&
    value.series.every(isCompareSeries) &&
    riskValid &&
    typeof value.formula_id === "string" &&
    value.formula_id.length > 0 &&
    typeof value.currency === "string" &&
    CURRENCY_PATTERN.test(value.currency) &&
    typeof value.price_return_disclaimer === "string" &&
    value.price_return_disclaimer.length > 0 &&
    Array.isArray(value.source_attributions) &&
    value.source_attributions.length >= 1 &&
    value.source_attributions.every(isSourceAttribution) &&
    typeof value.as_of === "string" &&
    isUtcTimestamp(value.as_of)
  );
}

function isYieldTenor(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "tenor_label",
      "maturity_months",
      "yield_pct",
      "yield_display",
      "status",
    ]) &&
    typeof value.tenor_label === "string" &&
    value.tenor_label.length > 0 &&
    isSafeIntegerAtLeast(value.maturity_months, 1) &&
    value.maturity_months <= 600 &&
    isNullableFinite(value.yield_pct) &&
    typeof value.yield_display === "string" &&
    value.yield_display.length > 0 &&
    typeof value.status === "string" &&
    BREAKEVEN_STATUSES.has(value.status)
  );
}

function isYieldSnapshot(value: unknown): value is YieldCurveSnapshot {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["label", "as_of_date", "tenors"]) &&
    typeof value.label === "string" &&
    value.label.length > 0 &&
    (value.as_of_date === null ||
      (typeof value.as_of_date === "string" && DATE_PATTERN.test(value.as_of_date))) &&
    Array.isArray(value.tenors) &&
    value.tenors.length <= 20 &&
    value.tenors.every(isYieldTenor)
  );
}

function isBreakevenPoint(value: unknown): value is BreakevenTenorPoint {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "tenor_label",
      "maturity_months",
      "nominal_pct",
      "tips_real_pct",
      "breakeven_pct",
      "breakeven_display",
      "status",
    ]) &&
    typeof value.tenor_label === "string" &&
    value.tenor_label.length > 0 &&
    isSafeIntegerAtLeast(value.maturity_months, 1) &&
    value.maturity_months <= 600 &&
    isNullableFinite(value.nominal_pct) &&
    isNullableFinite(value.tips_real_pct) &&
    isNullableFinite(value.breakeven_pct) &&
    typeof value.breakeven_display === "string" &&
    value.breakeven_display.length > 0 &&
    typeof value.status === "string" &&
    BREAKEVEN_STATUSES.has(value.status)
  );
}

function isMacroPrint(value: unknown): value is MacroPrintItem {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["series_id", "label", "value_display", "period_label", "released_at", "source_name", "status"],
      ["delta_display"],
    ) &&
    typeof value.series_id === "string" &&
    value.series_id.length > 0 &&
    typeof value.label === "string" &&
    value.label.length > 0 &&
    typeof value.value_display === "string" &&
    value.value_display.length > 0 &&
    isNullableStringOrAbsent(value.delta_display) &&
    typeof value.period_label === "string" &&
    value.period_label.length > 0 &&
    typeof value.released_at === "string" &&
    isUtcTimestamp(value.released_at) &&
    typeof value.source_name === "string" &&
    value.source_name.length > 0 &&
    typeof value.status === "string" &&
    QUANT_STATUSES.has(value.status)
  );
}

function isYieldCurveResponse(value: unknown): value is YieldCurveResponse {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "mode",
      "as_of",
      "nominal_today",
      "nominal_1m_ago",
      "nominal_1y_ago",
      "tips_real",
      "breakeven_inflation",
      "recent_macro_prints",
      "formula_id",
      "source_attributions",
    ]) &&
    typeof value.mode === "string" &&
    MODES.has(value.mode) &&
    typeof value.as_of === "string" &&
    isUtcTimestamp(value.as_of) &&
    isYieldSnapshot(value.nominal_today) &&
    isYieldSnapshot(value.nominal_1m_ago) &&
    isYieldSnapshot(value.nominal_1y_ago) &&
    isYieldSnapshot(value.tips_real) &&
    Array.isArray(value.breakeven_inflation) &&
    value.breakeven_inflation.length <= 20 &&
    value.breakeven_inflation.every(isBreakevenPoint) &&
    Array.isArray(value.recent_macro_prints) &&
    value.recent_macro_prints.length <= 20 &&
    value.recent_macro_prints.every(isMacroPrint) &&
    typeof value.formula_id === "string" &&
    value.formula_id.length > 0 &&
    Array.isArray(value.source_attributions) &&
    value.source_attributions.length >= 1 &&
    value.source_attributions.every(isSourceAttribution)
  );
}

async function toWorkbenchError(response: Response): Promise<WorkbenchApiError> {
  try {
    const err = await parseProblemResponse(response);
    if (err instanceof ApiProblemError && isRecord(err.problem)) {
      const detail =
        typeof err.problem.detail === "string" && err.problem.detail.trim().length > 0
          ? err.problem.detail
          : err.message;
      return new WorkbenchApiError(err.status, detail);
    }
    if (err instanceof ApiResponseError) {
      return new WorkbenchApiError(err.status, err.message);
    }
  } catch {
    // Fall through to generic status message.
  }
  return new WorkbenchApiError(
    response.status,
    `Request failed (HTTP ${response.status}).`,
  );
}

export function createVisualWorkbenchApi(
  fetchImplementation?: FetchImplementation,
): VisualWorkbenchApiClient {
  const fetchFn: FetchImplementation =
    fetchImplementation ??
    ((input, init) =>
      fetch(input, {
        ...init,
        credentials: "same-origin",
        redirect: "error",
        cache: "no-store",
      }));

  async function getJson(url: string, signal?: AbortSignal): Promise<unknown> {
    const response = await fetchFn(url, {
      method: "GET",
      signal,
      headers: { Accept: "application/json, application/problem+json" },
    });
    if (!response.ok) {
      throw await toWorkbenchError(response);
    }
    if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
      throw new ApiPayloadError();
    }
    const text = await readBoundedResponseText(response, MAX_WORKBENCH_BYTES);
    return parseStrictJsonPayload(text, MAX_WORKBENCH_BYTES, {
      integerKeys: INTEGER_KEYS,
    }).parsed;
  }

  return {
    async compare(
      symbols: readonly string[],
      range: CompareRange,
      signal?: AbortSignal,
    ): Promise<MarketCompareResponse> {
      const params = new URLSearchParams({
        symbols: symbols.join(","),
        range,
      });
      const parsed = await getJson(`/api/v1/market/compare?${params.toString()}`, signal);
      if (!isMarketCompareResponse(parsed)) throw new ApiPayloadError();
      return parsed;
    },

    async yieldCurve(asOf?: string, signal?: AbortSignal): Promise<YieldCurveResponse> {
      const params = new URLSearchParams();
      if (asOf && asOf.trim().length > 0) {
        params.set("as_of", asOf.trim());
      }
      const query = params.toString();
      const parsed = await getJson(
        query ? `/api/v1/macro/yield-curve?${query}` : "/api/v1/macro/yield-curve",
        signal,
      );
      if (!isYieldCurveResponse(parsed)) throw new ApiPayloadError();
      return parsed;
    },
  };
}
