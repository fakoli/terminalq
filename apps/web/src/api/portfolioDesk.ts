import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  hasAllowedKeys,
  hasExactKeys,
  hasMediaType,
  isIdentifier,
  isRecord,
  isSafeIntegerAtLeast,
  isUtcTimestamp,
  parseProblemResponse,
  type ContractSchemas,
  type FetchImplementation,
  type ProblemFieldError,
} from "./client";
import { parseStrictJsonPayload, readBoundedResponseText } from "../nightwire/api";

export type PortfolioAssetClass = ContractSchemas["PortfolioAssetClass"];
export type PortfolioPositionInput = ContractSchemas["PortfolioPositionInput"];
export type PortfolioPositionEntry = ContractSchemas["PortfolioPositionEntry"];
export type PortfolioPositionsTargetMix = ContractSchemas["PortfolioPositionsTargetMix"];
export type PortfolioDriftRow = ContractSchemas["PortfolioDriftRow"];
export type PortfolioDriftSummary = ContractSchemas["PortfolioDriftSummary"];
export type PortfolioCapBreach = ContractSchemas["PortfolioCapBreach"];
export type PortfolioRoomBotReadGrant = ContractSchemas["PortfolioRoomBotReadGrant"];
export type PortfolioPositionsResponse = ContractSchemas["PortfolioPositionsResponse"];
export type PortfolioPositionsUpdateRequest = ContractSchemas["PortfolioPositionsUpdateRequest"];
export type PortfolioConflictProblem = ContractSchemas["PortfolioConflictProblem"];
export type PortfolioImportRecord = ContractSchemas["PortfolioImportRecord"];

export interface PortfolioCsvImportInput {
  readonly account_label: string;
  readonly as_of: string;
  readonly currency: string;
  readonly holdings_csv: string;
  readonly idempotency_key?: string;
}

export class PortfolioDeskApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly detail: string;
  readonly fieldErrors: readonly ProblemFieldError[];

  constructor(
    status: number,
    code: string,
    detail: string,
    fieldErrors: readonly ProblemFieldError[] = [],
  ) {
    super(detail || `Portfolio request failed (HTTP ${status})`);
    this.name = "PortfolioDeskApiError";
    this.status = status;
    this.code = code;
    this.detail = detail;
    this.fieldErrors = fieldErrors;
  }
}

export interface PortfolioDeskApiClient {
  getPositions(signal?: AbortSignal): Promise<PortfolioPositionsResponse>;
  updatePositions(
    request: PortfolioPositionsUpdateRequest,
    signal?: AbortSignal,
  ): Promise<PortfolioPositionsResponse>;
  importCsv(
    request: PortfolioCsvImportInput,
    signal?: AbortSignal,
  ): Promise<PortfolioImportRecord>;
}

const MAX_PORTFOLIO_RESPONSE_BYTES = 1024 * 1024;
const CURRENCY_PATTERN = /^[A-Z]{3}$/;
const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/;
const DATE_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const ASSET_CLASSES: ReadonlySet<string> = new Set<PortfolioAssetClass>([
  "single_name_equity",
  "equity_etf",
  "fixed_income_etf",
  "bond",
  "cash",
]);
const CAP_STATUSES: ReadonlySet<string> = new Set([
  "within_cap",
  "over_cap",
  "not_applicable",
]);
const DRIFT_GROUPS: ReadonlySet<string> = new Set([
  "equity",
  "fixed_income",
  "cash",
]);
const IMPORT_REQUIRED_KEYS = [
  "import_id",
  "owner_principal_id",
  "provider_binding_id",
  "vault_ref",
  "mode",
  "source_format",
  "account_label",
  "as_of",
  "currency",
  "revision",
  "content_sha256",
  "holding_count",
  "cap_eligible_count",
  "watchlist_count",
  "total_market_value",
  "total_market_value_display",
  "read_only",
  "auto_granted_bot_count",
  "cap_status",
  "holdings",
  "watchlist_symbols",
  "warnings",
  "imported_at",
] as const;
const IMPORT_ALLOWED_KEYS = [
  ...IMPORT_REQUIRED_KEYS,
  "target_mix",
  "idempotency_replayed",
] as const;

const PORTFOLIO_INTEGER_KEYS = new Set([
  "revision",
  "market_value_cents",
  "last_price_cents",
  "cost_basis_cents",
  "weight_tenths_pct",
  "single_name_cap_tenths_pct",
  "actual_tenths_pct",
  "target_tenths_pct",
  "drift_tenths_pct",
  "max_abs_drift_tenths_pct",
  "cap_tenths_pct",
  "over_tenths_pct",
  "total_market_value_cents",
  "holding_count",
  "cap_eligible_count",
  "watchlist_count",
  "auto_granted_bot_count",
]);

function isFiniteNonNegative(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

function isPositionEntry(value: unknown): value is PortfolioPositionEntry {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(value, [
      "symbol",
      "name",
      "asset_class",
      "shares",
      "market_value_cents",
      "last_price_cents",
      "cost_basis_cents",
      "sector",
      "weight_tenths_pct",
      "weight_display",
      "cap_eligible",
      "cap_status",
    ])
  ) {
    return false;
  }
  const hasNullableIntOrAbsent = (v: unknown) =>
    v === undefined || v === null || isSafeIntegerAtLeast(v, 0);
  const hasNullableStringOrAbsent = (v: unknown) =>
    v === undefined || v === null || typeof v === "string";
  return (
    typeof value.symbol === "string" &&
    value.symbol.length >= 1 &&
    value.symbol.length <= 16 &&
    typeof value.name === "string" &&
    value.name.length >= 1 &&
    value.name.length <= 160 &&
    typeof value.asset_class === "string" &&
    ASSET_CLASSES.has(value.asset_class) &&
    isFiniteNonNegative(value.shares) &&
    isSafeIntegerAtLeast(value.market_value_cents, 0) &&
    isSafeIntegerAtLeast(value.last_price_cents, 0) &&
    hasNullableIntOrAbsent(value.cost_basis_cents) &&
    hasNullableStringOrAbsent(value.sector) &&
    isSafeIntegerAtLeast(value.weight_tenths_pct, 0) &&
    value.weight_tenths_pct <= 1000 &&
    typeof value.weight_display === "string" &&
    typeof value.cap_eligible === "boolean" &&
    typeof value.cap_status === "string" &&
    CAP_STATUSES.has(value.cap_status)
  );
}

function isTargetMix(value: unknown): value is PortfolioPositionsTargetMix {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["equity_pct", "fixed_income_pct", "cash_pct"]) &&
    isFiniteNonNegative(value.equity_pct) &&
    isFiniteNonNegative(value.fixed_income_pct) &&
    isFiniteNonNegative(value.cash_pct)
  );
}

function isDriftRow(value: unknown): value is PortfolioDriftRow {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "asset_class_group",
      "actual_tenths_pct",
      "target_tenths_pct",
      "drift_tenths_pct",
      "display",
    ]) &&
    typeof value.asset_class_group === "string" &&
    DRIFT_GROUPS.has(value.asset_class_group) &&
    isSafeIntegerAtLeast(value.actual_tenths_pct, 0) &&
    value.actual_tenths_pct <= 1000 &&
    isSafeIntegerAtLeast(value.target_tenths_pct, 0) &&
    value.target_tenths_pct <= 1000 &&
    typeof value.drift_tenths_pct === "number" &&
    Number.isSafeInteger(value.drift_tenths_pct) &&
    Math.abs(value.drift_tenths_pct) <= 1000 &&
    typeof value.display === "string"
  );
}

function isDriftSummary(value: unknown): value is PortfolioDriftSummary {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["max_abs_drift_tenths_pct", "summary_display", "rows"]) &&
    isSafeIntegerAtLeast(value.max_abs_drift_tenths_pct, 0) &&
    typeof value.summary_display === "string" &&
    Array.isArray(value.rows) &&
    value.rows.every(isDriftRow)
  );
}

function isCapBreach(value: unknown): value is PortfolioCapBreach {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "symbol",
      "weight_tenths_pct",
      "cap_tenths_pct",
      "over_tenths_pct",
      "display",
    ]) &&
    typeof value.symbol === "string" &&
    isSafeIntegerAtLeast(value.weight_tenths_pct, 0) &&
    isSafeIntegerAtLeast(value.cap_tenths_pct, 10) &&
    isSafeIntegerAtLeast(value.over_tenths_pct, 0) &&
    typeof value.display === "string"
  );
}

function isRoomBotReadGrant(value: unknown): value is PortfolioRoomBotReadGrant {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["room_id", "bot_read_allowed", "disclosure_approval_required"]) &&
    isIdentifier(value.room_id) &&
    typeof value.bot_read_allowed === "boolean" &&
    typeof value.disclosure_approval_required === "boolean"
  );
}

function isPositionsResponse(value: unknown): value is PortfolioPositionsResponse {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "revision",
      "base_currency",
      "positions",
      "target_mix",
      "single_name_cap_tenths_pct",
      "drift",
      "breaches",
      "total_market_value_cents",
      "total_market_value_display",
      "room_bot_read_grants",
      "disclaimer",
      "updated_at",
    ]) &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    typeof value.base_currency === "string" &&
    CURRENCY_PATTERN.test(value.base_currency) &&
    Array.isArray(value.positions) &&
    value.positions.every(isPositionEntry) &&
    isTargetMix(value.target_mix) &&
    isSafeIntegerAtLeast(value.single_name_cap_tenths_pct, 10) &&
    value.single_name_cap_tenths_pct <= 1000 &&
    isDriftSummary(value.drift) &&
    Array.isArray(value.breaches) &&
    value.breaches.every(isCapBreach) &&
    isSafeIntegerAtLeast(value.total_market_value_cents, 0) &&
    typeof value.total_market_value_display === "string" &&
    Array.isArray(value.room_bot_read_grants) &&
    value.room_bot_read_grants.every(isRoomBotReadGrant) &&
    typeof value.disclaimer === "string" &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isImportRecord(value: unknown): value is PortfolioImportRecord {
  if (!isRecord(value) || !hasAllowedKeys(value, IMPORT_ALLOWED_KEYS)) {
    return false;
  }
  for (const key of IMPORT_REQUIRED_KEYS) {
    if (!(key in value)) return false;
  }
  return (
    isIdentifier(value.import_id) &&
    isIdentifier(value.owner_principal_id) &&
    isIdentifier(value.provider_binding_id) &&
    typeof value.vault_ref === "string" &&
    value.mode === "live" &&
    (value.source_format === "csv" || value.source_format === "json") &&
    typeof value.account_label === "string" &&
    typeof value.as_of === "string" &&
    DATE_PATTERN.test(value.as_of) &&
    typeof value.currency === "string" &&
    CURRENCY_PATTERN.test(value.currency) &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    typeof value.content_sha256 === "string" &&
    SHA256_HEX_PATTERN.test(value.content_sha256) &&
    isSafeIntegerAtLeast(value.holding_count, 0) &&
    isSafeIntegerAtLeast(value.cap_eligible_count, 0) &&
    isSafeIntegerAtLeast(value.watchlist_count, 0) &&
    isFiniteNonNegative(value.total_market_value) &&
    typeof value.total_market_value_display === "string" &&
    value.read_only === true &&
    value.auto_granted_bot_count === 0 &&
    Array.isArray(value.holdings) &&
    Array.isArray(value.watchlist_symbols) &&
    value.watchlist_symbols.every((s) => typeof s === "string") &&
    Array.isArray(value.warnings) &&
    value.warnings.every((w) => typeof w === "string") &&
    typeof value.imported_at === "string" &&
    isUtcTimestamp(value.imported_at) &&
    (value.idempotency_replayed === undefined || typeof value.idempotency_replayed === "boolean")
  );
}

function extractFieldErrors(value: unknown): ProblemFieldError[] {
  if (!Array.isArray(value)) return [];
  const parsed: ProblemFieldError[] = [];
  for (const item of value) {
    if (
      isRecord(item) &&
      typeof item.field === "string" &&
      typeof item.code === "string" &&
      typeof item.message === "string"
    ) {
      parsed.push({ field: item.field, code: item.code, message: item.message });
    }
  }
  return parsed;
}

async function toPortfolioApiError(response: Response): Promise<PortfolioDeskApiError> {
  try {
    const err = await parseProblemResponse(response);
    if (err instanceof ApiProblemError) {
      const problem = err.problem;
      if (problem && isRecord(problem)) {
        const code = typeof problem.code === "string" ? problem.code : "request_failed";
        const detail =
          typeof problem.detail === "string" && problem.detail.trim().length > 0
            ? problem.detail
            : err.message;
        const fieldErrors = extractFieldErrors(problem.errors);
        return new PortfolioDeskApiError(err.status, code, detail, fieldErrors);
      }
      return new PortfolioDeskApiError(err.status, "request_failed", err.message);
    }
    if (err instanceof ApiResponseError) {
      return new PortfolioDeskApiError(err.status, "request_failed", err.message);
    }
  } catch {
    // Fall through to generic status error below.
  }
  return new PortfolioDeskApiError(
    response.status,
    "request_failed",
    `Portfolio request failed (HTTP ${response.status}).`,
  );
}

export function createPortfolioDeskApi(fetchImplementation?: FetchImplementation): PortfolioDeskApiClient {
  const fetchFn: FetchImplementation =
    fetchImplementation ??
    ((input, init) =>
      fetch(input, {
        ...init,
        credentials: "same-origin",
        redirect: "error",
        cache: "no-store",
      }));

  async function requestJson(
    path: string,
    method: "GET" | "PUT" | "POST",
    body?: unknown,
    signal?: AbortSignal,
  ): Promise<unknown> {
    const response = await fetchFn(path, {
      method,
      signal,
      headers: {
        Accept: "application/json, application/problem+json",
        ...(body === undefined ? {} : { "Content-Type": "application/json" }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    if (!response.ok) {
      throw await toPortfolioApiError(response);
    }
    if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
      throw new ApiPayloadError();
    }
    const text = await readBoundedResponseText(response, MAX_PORTFOLIO_RESPONSE_BYTES);
    return parseStrictJsonPayload(text, MAX_PORTFOLIO_RESPONSE_BYTES, {
      integerKeys: PORTFOLIO_INTEGER_KEYS,
    }).parsed;
  }

  return {
    async getPositions(signal?: AbortSignal): Promise<PortfolioPositionsResponse> {
      const parsed = await requestJson("/api/v1/portfolio/positions", "GET", undefined, signal);
      if (!isPositionsResponse(parsed)) throw new ApiPayloadError();
      return parsed;
    },

    async updatePositions(
      request: PortfolioPositionsUpdateRequest,
      signal?: AbortSignal,
    ): Promise<PortfolioPositionsResponse> {
      const parsed = await requestJson("/api/v1/portfolio/positions", "PUT", request, signal);
      if (!isPositionsResponse(parsed)) throw new ApiPayloadError();
      return parsed;
    },

    async importCsv(
      request: PortfolioCsvImportInput,
      signal?: AbortSignal,
    ): Promise<PortfolioImportRecord> {
      const payload = {
        source_format: "csv" as const,
        account_label: request.account_label,
        as_of: request.as_of,
        currency: request.currency,
        holdings_csv: request.holdings_csv,
        ...(request.idempotency_key ? { idempotency_key: request.idempotency_key } : {}),
      };
      const parsed = await requestJson("/api/v1/portfolio/imports", "POST", payload, signal);
      if (!isImportRecord(parsed)) throw new ApiPayloadError();
      return parsed;
    },
  };
}
