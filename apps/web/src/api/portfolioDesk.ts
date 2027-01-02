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
  parseProblemText,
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
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;
const CURRENCY_PATTERN = /^[A-Z]{3}$/;
const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/;
const DATE_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const PORTFOLIO_CONFLICT_TYPE = "https://terminalq.local/problems/portfolio-conflict";
const PORTFOLIO_IMPORT_CONFLICT_TYPE =
  "https://terminalq.local/problems/portfolio-import-conflict";
const PORTFOLIO_CONFLICT_KEYS = ["type", "title", "status", "detail", "code", "instance"] as const;
const PORTFOLIO_CONFLICT_CODES: ReadonlySet<string> = new Set([
  "stale_revision",
  "conflicting_idempotency_key",
]);
const PORTFOLIO_IMPORT_CONFLICT_CODES: ReadonlySet<string> = new Set([
  "stale_revision",
  "conflicting_idempotency_key",
  "mode_conflict",
  "binding_revoked",
]);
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
const BOOK_CAP_STATUSES: ReadonlySet<string> = new Set([
  "over",
  "inside",
  "not_evaluated",
]);
const DRIFT_GROUPS: ReadonlySet<string> = new Set([
  "equity",
  "fixed_income",
  "cash",
]);
const POSITION_REQUIRED_KEYS = [
  "symbol",
  "name",
  "asset_class",
  "shares",
  "market_value_cents",
  "last_price_cents",
  "weight_tenths_pct",
  "weight_display",
  "cap_eligible",
  "cap_status",
] as const;
const POSITION_OPTIONAL_KEYS = ["cost_basis_cents", "sector"] as const;
const IMPORT_HOLDING_REQUIRED_KEYS = [
  "symbol",
  "name",
  "asset_class",
  "cap_eligible",
  "quantity",
  "market_value",
  "market_value_display",
  "weight_pct",
  "weight_display",
  "currency",
  "flags",
] as const;
const IMPORT_HOLDING_OPTIONAL_KEYS = [
  "cost_basis",
  "sector",
  "source_currency",
  "source_market_value",
  "fx_rate_applied",
  "fx_as_of",
] as const;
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
const IMPORT_OPTIONAL_KEYS = ["target_mix", "idempotency_replayed"] as const;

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

function isNullableFiniteNumberOrAbsent(value: unknown): boolean {
  return value === undefined || value === null || (typeof value === "number" && Number.isFinite(value));
}

function isNullableNonNegativeFiniteOrAbsent(value: unknown): boolean {
  return value === undefined || value === null || isFiniteNonNegative(value);
}

function isNullableStringOrAbsent(value: unknown): boolean {
  return value === undefined || value === null || typeof value === "string";
}

function isBookCapStatus(value: unknown): boolean {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(value, ["status", "text"], ["symbol", "weight_pct", "cap_pct", "over_pts"])
  ) {
    return false;
  }
  return (
    typeof value.status === "string" &&
    BOOK_CAP_STATUSES.has(value.status) &&
    typeof value.text === "string" &&
    isNullableStringOrAbsent(value.symbol) &&
    isNullableFiniteNumberOrAbsent(value.weight_pct) &&
    isNullableFiniteNumberOrAbsent(value.cap_pct) &&
    isNullableFiniteNumberOrAbsent(value.over_pts)
  );
}

function isTargetMixSummary(value: unknown): boolean {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["equity_pct", "fixed_income_pct", "cash_pct", "total_pct", "display"],
      ["single_name_cap_pct"],
    )
  ) {
    return false;
  }
  return (
    isFiniteNonNegative(value.equity_pct) &&
    isFiniteNonNegative(value.fixed_income_pct) &&
    isFiniteNonNegative(value.cash_pct) &&
    isFiniteNonNegative(value.total_pct) &&
    typeof value.display === "string" &&
    isNullableFiniteNumberOrAbsent(value.single_name_cap_pct)
  );
}

function isImportedHolding(value: unknown): boolean {
  if (!isRecord(value) || !hasAllowedKeys(value, IMPORT_HOLDING_REQUIRED_KEYS, IMPORT_HOLDING_OPTIONAL_KEYS)) {
    return false;
  }
  return (
    typeof value.symbol === "string" &&
    value.symbol.length >= 1 &&
    value.symbol.length <= 16 &&
    typeof value.name === "string" &&
    value.name.length >= 1 &&
    typeof value.asset_class === "string" &&
    ASSET_CLASSES.has(value.asset_class) &&
    typeof value.cap_eligible === "boolean" &&
    isFiniteNonNegative(value.quantity) &&
    isFiniteNonNegative(value.market_value) &&
    typeof value.market_value_display === "string" &&
    isFiniteNonNegative(value.weight_pct) &&
    value.weight_pct <= 100 &&
    typeof value.weight_display === "string" &&
    typeof value.currency === "string" &&
    CURRENCY_PATTERN.test(value.currency) &&
    Array.isArray(value.flags) &&
    value.flags.every((f) => typeof f === "string") &&
    isNullableNonNegativeFiniteOrAbsent(value.cost_basis) &&
    isNullableStringOrAbsent(value.sector) &&
    (value.source_currency === undefined ||
      value.source_currency === null ||
      (typeof value.source_currency === "string" && CURRENCY_PATTERN.test(value.source_currency))) &&
    isNullableNonNegativeFiniteOrAbsent(value.source_market_value) &&
    isNullableNonNegativeFiniteOrAbsent(value.fx_rate_applied) &&
    (value.fx_as_of === undefined ||
      value.fx_as_of === null ||
      (typeof value.fx_as_of === "string" && DATE_PATTERN.test(value.fx_as_of)))
  );
}

function isPositionEntry(value: unknown): value is PortfolioPositionEntry {
  if (!isRecord(value) || !hasAllowedKeys(value, POSITION_REQUIRED_KEYS, POSITION_OPTIONAL_KEYS)) {
    return false;
  }
  const hasNullableIntOrAbsent = (v: unknown) =>
    v === undefined || v === null || isSafeIntegerAtLeast(v, 0);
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
    isNullableStringOrAbsent(value.sector) &&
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
  if (!isRecord(value) || !hasAllowedKeys(value, IMPORT_REQUIRED_KEYS, IMPORT_OPTIONAL_KEYS)) {
    return false;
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
    isBookCapStatus(value.cap_status) &&
    Array.isArray(value.holdings) &&
    value.holdings.every(isImportedHolding) &&
    (value.target_mix === undefined || isTargetMixSummary(value.target_mix)) &&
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

function parsePortfolioConflict(
  status: number,
  rawText: string,
): PortfolioDeskApiError | null {
  if (status !== 409) return null;
  try {
    const { parsed } = parseStrictJsonPayload(rawText, MAX_PROBLEM_PAYLOAD_BYTES, {
      integerKeys: new Set(["status"]),
    });
    if (!isRecord(parsed) || !hasExactKeys(parsed, PORTFOLIO_CONFLICT_KEYS)) return null;
    if (parsed.status !== 409 || typeof parsed.detail !== "string" || typeof parsed.code !== "string") {
      return null;
    }
    const isPortfolioConflict =
      parsed.type === PORTFOLIO_CONFLICT_TYPE && PORTFOLIO_CONFLICT_CODES.has(parsed.code);
    const isImportConflict =
      parsed.type === PORTFOLIO_IMPORT_CONFLICT_TYPE &&
      PORTFOLIO_IMPORT_CONFLICT_CODES.has(parsed.code);
    if (!isPortfolioConflict && !isImportConflict) return null;
    return new PortfolioDeskApiError(409, parsed.code, parsed.detail);
  } catch {
    return null;
  }
}

async function toPortfolioApiError(response: Response): Promise<PortfolioDeskApiError> {
  if (!hasMediaType(response.headers.get("content-type"), "application/problem+json")) {
    return new PortfolioDeskApiError(
      response.status,
      "request_failed",
      `Portfolio request failed (HTTP ${response.status}).`,
    );
  }

  let rawText: string;
  try {
    rawText = await readBoundedResponseText(response, MAX_PROBLEM_PAYLOAD_BYTES);
  } catch {
    return new PortfolioDeskApiError(
      response.status,
      "request_failed",
      `Portfolio request failed (HTTP ${response.status}).`,
    );
  }

  const conflict = parsePortfolioConflict(response.status, rawText);
  if (conflict) return conflict;

  try {
    const problem = parseProblemText(rawText, response.status);
    if (isRecord(problem)) {
      const code = typeof problem.code === "string" ? problem.code : "request_failed";
      const detail =
        typeof problem.detail === "string" && problem.detail.trim().length > 0
          ? problem.detail
          : `Portfolio request failed (HTTP ${response.status}).`;
      const fieldErrors = "errors" in problem ? extractFieldErrors(problem.errors) : [];
      return new PortfolioDeskApiError(response.status, code, detail, fieldErrors);
    }
  } catch (err) {
    if (err instanceof ApiProblemError && isRecord(err.problem)) {
      const code = typeof err.problem.code === "string" ? err.problem.code : "request_failed";
      const detail =
        typeof err.problem.detail === "string" && err.problem.detail.trim().length > 0
          ? err.problem.detail
          : err.message;
      return new PortfolioDeskApiError(
        err.status,
        code,
        detail,
        extractFieldErrors(err.problem.errors),
      );
    }
    if (err instanceof ApiResponseError) {
      return new PortfolioDeskApiError(err.status, "request_failed", err.message);
    }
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
