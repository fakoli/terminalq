import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  IDENTIFIER_PATTERN,
  PROBLEM_MEDIA_TYPE,
  UTF8_ENCODER,
  hasAllowedKeys,
  hasExactKeys,
  hasJsonObjectWithoutDuplicateKeys,
  hasMediaType,
  isIdentifier,
  isRecord,
  isSafeIntegerAtLeast,
  isUtcTimestamp,
  parseProblemText,
  type ApiClientOptions,
  type ContractSchemas,
  type FetchImplementation,
  type Identifier,
  type Timestamp,
} from "./client";

export type { ApiClientOptions, FetchImplementation, Identifier, Timestamp };

export type IdempotencyKey = ContractSchemas["IdempotencyKey"];
export type Sha256Hex = ContractSchemas["Sha256Hex"];
export type VaultRef = ContractSchemas["VaultRef"];
export type VaultStatus = ContractSchemas["VaultStatus"];
export type ProcessingDestinationKind = ContractSchemas["ProcessingDestinationKind"];
export type ProcessingDestination = ContractSchemas["ProcessingDestination"];
export type ProcessingPolicy = ContractSchemas["ProcessingPolicy"];
export type ServiceProviderKind = ContractSchemas["ServiceProviderKind"];
export type ServiceScope = ContractSchemas["ServiceScope"];
export type ServiceConnectionStatus = ContractSchemas["ServiceConnectionStatus"];
export type ServiceActivityOutcome = ContractSchemas["ServiceActivityOutcome"];
export type ServiceActivityEntry = ContractSchemas["ServiceActivityEntry"];
export type ServiceBinding = ContractSchemas["ServiceBinding"];
export type ServiceBindingList = ContractSchemas["ServiceBindingList"];
export type ServiceConnectRequest = ContractSchemas["ServiceConnectRequest"];
export type ServiceUpdateRequest = ContractSchemas["ServiceUpdateRequest"];
export type ServiceRevokeRequest = ContractSchemas["ServiceRevokeRequest"];
export type ServiceRevokeResult = ContractSchemas["ServiceRevokeResult"];
export type DisclosureStatus = ContractSchemas["DisclosureStatus"];
export type DisclosureAudienceScope = ContractSchemas["DisclosureAudienceScope"];
export type DisclosureDecisionKind = ContractSchemas["DisclosureDecisionKind"];
export type DisclosureDecisionRecord = ContractSchemas["DisclosureDecisionRecord"];
export type DisclosureProposal = ContractSchemas["DisclosureProposal"];
export type DisclosureList = ContractSchemas["DisclosureList"];
export type DisclosureDecisionRequest = ContractSchemas["DisclosureDecisionRequest"];
export type DisclosureDecisionResult = ContractSchemas["DisclosureDecisionResult"];
export type PrivacyConflictProblem = ContractSchemas["PrivacyConflictProblem"];

export type PrivacyConflictCode = NonNullable<PrivacyConflictProblem["code"]>;

export interface ServicesListQuery {
  readonly provider?: ServiceProviderKind;
  readonly status?: ServiceConnectionStatus;
  readonly vault_status?: VaultStatus;
  readonly limit?: number;
  readonly cursor?: string;
}

export interface DisclosuresListQuery {
  readonly status?: DisclosureStatus;
  readonly room_id?: Identifier;
  readonly limit?: number;
  readonly cursor?: string;
}

export interface ServicesPrivacyApiClient {
  listServices(query?: ServicesListQuery, signal?: AbortSignal): Promise<ServiceBindingList>;
  connectService(request: ServiceConnectRequest, signal?: AbortSignal): Promise<ServiceBinding>;
  getService(bindingId: Identifier, signal?: AbortSignal): Promise<ServiceBinding>;
  updateService(
    bindingId: Identifier,
    request: ServiceUpdateRequest,
    signal?: AbortSignal,
  ): Promise<ServiceBinding>;
  revokeService(
    bindingId: Identifier,
    request: ServiceRevokeRequest,
    signal?: AbortSignal,
  ): Promise<ServiceRevokeResult>;
  listDisclosures(query?: DisclosuresListQuery, signal?: AbortSignal): Promise<DisclosureList>;
  decideDisclosure(
    disclosureId: Identifier,
    request: DisclosureDecisionRequest,
    signal?: AbortSignal,
  ): Promise<DisclosureDecisionResult>;
}

const PRIVACY_CONFLICT_TYPE = "https://terminalq.local/problems/privacy-conflict";
const PRIVACY_CONFLICT_TITLE = "Conflict";
const PRIVACY_CONFLICT_DETAIL =
  "The privacy operation could not be completed because of a conflict.";
const PRIVACY_CONFLICT_KEYS = ["type", "title", "status", "detail", "code", "instance"] as const;
const PRIVACY_CONFLICT_CODES: ReadonlySet<string> = new Set<PrivacyConflictCode>([
  "stale_revision",
  "approval_invalidated",
  "conflicting_idempotency_key",
  "policy_changed",
]);

const PROBLEM_INSTANCE_PATTERN = /^\/[A-Za-z0-9_./-]*$/;
const MAX_PROBLEM_INSTANCE_LENGTH = 240;
const VAULT_REF_PATTERN = /^vlt_[a-z0-9][a-z0-9_.-]*$/;
const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/;
const RUNTIME_SLUG_PATTERN = /^[a-z][a-z0-9_.-]{0,127}$/;
const CURRENCY_PATTERN = /^[A-Z]{3}$/;
const MAX_PRIVACY_PAYLOAD_BYTES = 1_000_000;
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;

const SERVICE_PROVIDER_KINDS: ReadonlySet<string> = new Set<ServiceProviderKind>([
  "portfolio",
  "watchlist",
  "market_data",
]);

const SERVICE_SCOPES: ReadonlySet<string> = new Set<ServiceScope>([
  "portfolio:read",
  "portfolio:positions:read",
  "portfolio:balances:read",
  "watchlist:read",
  "market_data:read",
]);

const SERVICE_STATUSES: ReadonlySet<string> = new Set<ServiceConnectionStatus>([
  "connected",
  "expired",
  "revoked",
  "unavailable",
]);

const VAULT_STATUSES: ReadonlySet<string> = new Set<VaultStatus>([
  "available",
  "unavailable",
  "revoked",
]);

const ACTIVITY_OUTCOMES: ReadonlySet<string> = new Set<ServiceActivityOutcome>([
  "allowed",
  "denied",
  "revoked",
  "unavailable",
]);

const DISCLOSURE_STATUSES: ReadonlySet<string> = new Set<DisclosureStatus>([
  "pending",
  "approved",
  "denied",
  "expired",
  "invalidated",
]);

const DISCLOSURE_AUDIENCE_SCOPES: ReadonlySet<string> = new Set<DisclosureAudienceScope>([
  "owner_only",
  "room_members",
  "room_all_participants",
]);

const DISCLOSURE_DECISION_KINDS: ReadonlySet<string> = new Set<DisclosureDecisionKind>([
  "approve_once",
  "deny",
]);

const FORBIDDEN_CREDENTIAL_KEY_PATTERN =
  /(?:^|_)(?:secret|token|password|passwd|credential|credentials|api_key|apikey|access_key|private_key|cookie|bearer)(?:$|_)/i;

export class PrivacyConflictProblemError extends ApiResponseError {
  readonly problem: Readonly<PrivacyConflictProblem>;
  readonly problemType: string;
  readonly title: string;
  readonly detail: string;
  readonly code: PrivacyConflictCode;
  readonly instance: string;
  readonly isConflict = true;

  constructor(problem: PrivacyConflictProblem, code: PrivacyConflictCode) {
    super(409, problem.detail);
    this.name = "PrivacyConflictProblemError";
    this.problem = Object.freeze({ ...problem, code });
    this.problemType = problem.type;
    this.title = problem.title;
    this.detail = problem.detail;
    this.code = code;
    this.instance = problem.instance;
  }
}

export function isPrivacyConflictProblemError(
  error: unknown,
): error is PrivacyConflictProblemError {
  return error instanceof PrivacyConflictProblemError;
}

function assertIdentifier(value: string, label: string): Identifier {
  if (!IDENTIFIER_PATTERN.test(value)) {
    throw new RangeError(`Invalid ${label}`);
  }
  return value;
}

function buildUrl(baseUrl: string, path: string, query?: URLSearchParams): string {
  const base = `${baseUrl.replace(/\/$/, "")}/${path.replace(/^\//, "")}`;
  if (!query) {
    return base;
  }
  const encoded = query.toString();
  return encoded.length > 0 ? `${base}?${encoded}` : base;
}

function isValidProblemInstance(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length >= 1 &&
    value.length <= MAX_PROBLEM_INSTANCE_LENGTH &&
    PROBLEM_INSTANCE_PATTERN.test(value) &&
    !value.split("/").includes("..")
  );
}

function containsForbiddenCredentialKey(value: unknown, depth: number = 0): boolean {
  if (depth > 16 || value === null || typeof value !== "object") {
    return false;
  }
  if (Array.isArray(value)) {
    return value.some((entry) => containsForbiddenCredentialKey(entry, depth + 1));
  }
  for (const [key, nested] of Object.entries(value as Record<string, unknown>)) {
    if (FORBIDDEN_CREDENTIAL_KEY_PATTERN.test(key)) {
      return true;
    }
    if (containsForbiddenCredentialKey(nested, depth + 1)) {
      return true;
    }
  }
  return false;
}

async function readBoundedText(
  response: Response,
  maxBytes: number = MAX_PRIVACY_PAYLOAD_BYTES,
): Promise<string> {
  if (response.body && typeof response.body.getReader === "function") {
    const reader = response.body.getReader();
    const decoder = new TextDecoder("utf-8", { fatal: false });
    let totalBytes = 0;
    let decoded = "";
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) {
          break;
        }
        if (value) {
          totalBytes += value.byteLength;
          if (totalBytes > maxBytes) {
            await reader.cancel().catch(() => {});
            throw new ApiPayloadError();
          }
          decoded += decoder.decode(value, { stream: true });
        }
      }
      decoded += decoder.decode();
      return decoded;
    } finally {
      reader.releaseLock();
    }
  }

  const text = await response.text();
  if (UTF8_ENCODER.encode(text).byteLength > maxBytes) {
    throw new ApiPayloadError();
  }
  return text;
}

function parseJsonObjectStrict(rawPayload: string): Record<string, unknown> {
  if (!hasJsonObjectWithoutDuplicateKeys(rawPayload)) {
    throw new ApiPayloadError();
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  if (!isRecord(parsed)) {
    throw new ApiPayloadError();
  }
  return parsed;
}

async function parseErrorResponse(response: Response): Promise<Error> {
  const contentType = response.headers.get("content-type");
  if (!hasMediaType(contentType, PROBLEM_MEDIA_TYPE)) {
    return new ApiResponseError(response.status);
  }

  let rawPayload: string;
  try {
    rawPayload = await readBoundedText(response, MAX_PROBLEM_PAYLOAD_BYTES);
  } catch {
    return new ApiPayloadError();
  }

  if (response.status === 409) {
    let parsed: Record<string, unknown>;
    try {
      parsed = parseJsonObjectStrict(rawPayload);
    } catch {
      return new ApiPayloadError();
    }

    if (parsed.type === PRIVACY_CONFLICT_TYPE) {
      if (
        hasExactKeys(parsed, PRIVACY_CONFLICT_KEYS) &&
        parsed.title === PRIVACY_CONFLICT_TITLE &&
        parsed.status === 409 &&
        parsed.detail === PRIVACY_CONFLICT_DETAIL &&
        typeof parsed.code === "string" &&
        PRIVACY_CONFLICT_CODES.has(parsed.code) &&
        isValidProblemInstance(parsed.instance)
      ) {
        return new PrivacyConflictProblemError(
          parsed as unknown as PrivacyConflictProblem,
          parsed.code as PrivacyConflictCode,
        );
      }
      return new ApiPayloadError();
    }
  }

  try {
    const knownProblem = parseProblemText(rawPayload, response.status);
    return new ApiProblemError(knownProblem);
  } catch (error) {
    if (error instanceof ApiPayloadError) {
      return error;
    }
    return new ApiResponseError(response.status);
  }
}

function isNonEmptyBoundedString(value: unknown, max: number): value is string {
  return typeof value === "string" && value.trim().length > 0 && value.length <= max;
}

function isNullableString(value: unknown, max: number): value is string | null | undefined {
  return (
    value === undefined ||
    value === null ||
    (typeof value === "string" && value.length <= max)
  );
}

function isNullableUtcTimestamp(value: unknown): boolean {
  return value === undefined || value === null || (typeof value === "string" && isUtcTimestamp(value));
}

function isNullableIdentifier(value: unknown): boolean {
  return value === undefined || value === null || isIdentifier(value);
}

function isVaultRef(value: unknown): value is VaultRef {
  return typeof value === "string" && VAULT_REF_PATTERN.test(value);
}

function isSha256Hex(value: unknown): value is Sha256Hex {
  return typeof value === "string" && SHA256_HEX_PATTERN.test(value);
}

function hasUniqueStrings(values: readonly string[]): boolean {
  return new Set(values).size === values.length;
}

function isSpendingPolicyShape(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["max_spend_micros", "currency"]) &&
    isSafeIntegerAtLeast(value.max_spend_micros, 1) &&
    typeof value.currency === "string" &&
    CURRENCY_PATTERN.test(value.currency)
  );
}

function isProcessingDestinationShape(value: unknown): value is ProcessingDestination {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(value, ["kind"], ["endpoint_id", "destination_id", "provider_id"])
  ) {
    return false;
  }
  const hasNullOrAbsent = (field: unknown): boolean => field === undefined || field === null;
  if (value.kind === "local") {
    return (
      typeof value.endpoint_id === "string" &&
      RUNTIME_SLUG_PATTERN.test(value.endpoint_id) &&
      hasNullOrAbsent(value.destination_id) &&
      hasNullOrAbsent(value.provider_id)
    );
  }
  if (value.kind === "external") {
    return (
      isNonEmptyBoundedString(value.destination_id, 128) &&
      hasNullOrAbsent(value.endpoint_id) &&
      hasNullOrAbsent(value.provider_id)
    );
  }
  if (value.kind === "paid_api") {
    return (
      isNonEmptyBoundedString(value.provider_id, 128) &&
      isNonEmptyBoundedString(value.destination_id, 128) &&
      hasNullOrAbsent(value.endpoint_id)
    );
  }
  return false;
}

function isProcessingPolicyShape(value: unknown): value is ProcessingPolicy {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "default_destination",
        "allowed_local_endpoints",
        "selected_external_destinations",
        "paid_api_opt_in",
        "paid_api_disabled_in_v1",
      ],
      ["spending_policy"],
    )
  ) {
    return false;
  }
  const localEndpointsValid =
    Array.isArray(value.allowed_local_endpoints) &&
    value.allowed_local_endpoints.length >= 1 &&
    value.allowed_local_endpoints.every(
      (entry): entry is string => typeof entry === "string" && RUNTIME_SLUG_PATTERN.test(entry),
    ) &&
    hasUniqueStrings(value.allowed_local_endpoints);
  const externalDestinationsValid =
    Array.isArray(value.selected_external_destinations) &&
    value.selected_external_destinations.every((entry): entry is string =>
      isNonEmptyBoundedString(entry, 128),
    ) &&
    hasUniqueStrings(value.selected_external_destinations);
  const spendingPolicyValid =
    value.spending_policy === undefined || isSpendingPolicyShape(value.spending_policy);
  return (
    isProcessingDestinationShape(value.default_destination) &&
    localEndpointsValid &&
    externalDestinationsValid &&
    typeof value.paid_api_opt_in === "boolean" &&
    value.paid_api_disabled_in_v1 === true &&
    spendingPolicyValid
  );
}

function isServiceActivityEntryShape(value: unknown): value is ServiceActivityEntry {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["activity_id", "binding_id", "outcome", "summary", "policy_version", "occurred_at"],
      ["actor_principal_id", "bot_id", "room_id", "run_id"],
    )
  ) {
    return false;
  }
  return (
    isIdentifier(value.activity_id) &&
    isIdentifier(value.binding_id) &&
    isNullableIdentifier(value.actor_principal_id) &&
    isNullableIdentifier(value.bot_id) &&
    isNullableIdentifier(value.room_id) &&
    isNullableIdentifier(value.run_id) &&
    typeof value.outcome === "string" &&
    ACTIVITY_OUTCOMES.has(value.outcome) &&
    isNonEmptyBoundedString(value.summary, 500) &&
    isSafeIntegerAtLeast(value.policy_version, 0) &&
    typeof value.occurred_at === "string" &&
    isUtcTimestamp(value.occurred_at)
  );
}

function isServiceBindingShape(value: unknown): value is ServiceBinding {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "binding_id",
        "owner_principal_id",
        "provider",
        "account_ref",
        "account_label",
        "granted_scopes",
        "read_only",
        "status",
        "vault_ref",
        "vault_status",
        "permitted_bot_ids",
        "permitted_room_ids",
        "processing_policy",
        "policy_version",
        "revision",
        "created_at",
        "updated_at",
      ],
      ["expires_at", "revoked_at", "recent_activity"],
    )
  ) {
    return false;
  }
  return (
    isIdentifier(value.binding_id) &&
    isIdentifier(value.owner_principal_id) &&
    typeof value.provider === "string" &&
    SERVICE_PROVIDER_KINDS.has(value.provider) &&
    isNonEmptyBoundedString(value.account_ref, 128) &&
    isNonEmptyBoundedString(value.account_label, 120) &&
    Array.isArray(value.granted_scopes) &&
    value.granted_scopes.every(
      (scope) => typeof scope === "string" && SERVICE_SCOPES.has(scope),
    ) &&
    value.read_only === true &&
    typeof value.status === "string" &&
    SERVICE_STATUSES.has(value.status) &&
    isVaultRef(value.vault_ref) &&
    typeof value.vault_status === "string" &&
    VAULT_STATUSES.has(value.vault_status) &&
    Array.isArray(value.permitted_bot_ids) &&
    value.permitted_bot_ids.every(isIdentifier) &&
    Array.isArray(value.permitted_room_ids) &&
    value.permitted_room_ids.every(isIdentifier) &&
    isProcessingPolicyShape(value.processing_policy) &&
    isNullableUtcTimestamp(value.expires_at) &&
    isNullableUtcTimestamp(value.revoked_at) &&
    (value.status !== "revoked" ||
      (value.vault_status === "revoked" &&
        typeof value.revoked_at === "string" &&
        isUtcTimestamp(value.revoked_at))) &&
    isSafeIntegerAtLeast(value.policy_version, 0) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    (value.recent_activity === undefined ||
      (Array.isArray(value.recent_activity) &&
        value.recent_activity.every(isServiceActivityEntryShape))) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isServiceBindingListShape(value: unknown): value is ServiceBindingList {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["principal_id", "items", "next_cursor", "total"]) &&
    isIdentifier(value.principal_id) &&
    Array.isArray(value.items) &&
    value.items.every(isServiceBindingShape) &&
    (value.next_cursor === null || typeof value.next_cursor === "string") &&
    isSafeIntegerAtLeast(value.total, 0)
  );
}

function isServiceRevokeResultShape(value: unknown): value is ServiceRevokeResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "binding",
      "revocation_epoch",
      "policy_version",
      "invalidated_disclosure_count",
      "invalidated_cache_entries",
      "revoked_at",
    ]) &&
    isServiceBindingShape(value.binding) &&
    isSafeIntegerAtLeast(value.revocation_epoch, 0) &&
    isSafeIntegerAtLeast(value.policy_version, 0) &&
    isSafeIntegerAtLeast(value.invalidated_disclosure_count, 0) &&
    isSafeIntegerAtLeast(value.invalidated_cache_entries, 0) &&
    typeof value.revoked_at === "string" &&
    isUtcTimestamp(value.revoked_at)
  );
}

function isDisclosureDecisionRecordShape(value: unknown): value is DisclosureDecisionRecord {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["decider_principal_id", "decision", "policy_version", "non_recallable_acknowledged", "decided_at"],
      ["note"],
    )
  ) {
    return false;
  }
  return (
    isIdentifier(value.decider_principal_id) &&
    typeof value.decision === "string" &&
    DISCLOSURE_DECISION_KINDS.has(value.decision) &&
    isSafeIntegerAtLeast(value.policy_version, 1) &&
    typeof value.non_recallable_acknowledged === "boolean" &&
    isNullableString(value.note, 240) &&
    typeof value.decided_at === "string" &&
    isUtcTimestamp(value.decided_at)
  );
}

function isDisclosureProposalShape(value: unknown): value is DisclosureProposal {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "disclosure_id",
        "owner_principal_id",
        "requester_bot_id",
        "requester_display_name",
        "initiating_principal_id",
        "source_run_id",
        "destination_room_id",
        "audience_scope",
        "proposed_summary",
        "content_sha256",
        "non_recallable_notice",
        "processing_destination",
        "policy_version",
        "status",
        "revision",
        "expires_at",
        "created_at",
        "updated_at",
      ],
      ["source_binding_id", "decision", "published_contribution_id", "invalidation_reason"],
    )
  ) {
    return false;
  }
  return (
    isIdentifier(value.disclosure_id) &&
    isIdentifier(value.owner_principal_id) &&
    isIdentifier(value.requester_bot_id) &&
    isNonEmptyBoundedString(value.requester_display_name, 120) &&
    isIdentifier(value.initiating_principal_id) &&
    isNullableIdentifier(value.source_binding_id) &&
    isIdentifier(value.source_run_id) &&
    isIdentifier(value.destination_room_id) &&
    typeof value.audience_scope === "string" &&
    DISCLOSURE_AUDIENCE_SCOPES.has(value.audience_scope) &&
    isNonEmptyBoundedString(value.proposed_summary, 4000) &&
    isSha256Hex(value.content_sha256) &&
    isNonEmptyBoundedString(value.non_recallable_notice, 300) &&
    isProcessingDestinationShape(value.processing_destination) &&
    isSafeIntegerAtLeast(value.policy_version, 1) &&
    typeof value.status === "string" &&
    DISCLOSURE_STATUSES.has(value.status) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    typeof value.expires_at === "string" &&
    isUtcTimestamp(value.expires_at) &&
    (value.decision === undefined || isDisclosureDecisionRecordShape(value.decision)) &&
    isNullableIdentifier(value.published_contribution_id) &&
    isNullableString(value.invalidation_reason, 200) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isDisclosureListShape(value: unknown): value is DisclosureList {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["principal_id", "items", "pending_count", "next_cursor", "total"]) &&
    isIdentifier(value.principal_id) &&
    Array.isArray(value.items) &&
    value.items.every(isDisclosureProposalShape) &&
    isSafeIntegerAtLeast(value.pending_count, 0) &&
    (value.next_cursor === null || typeof value.next_cursor === "string") &&
    isSafeIntegerAtLeast(value.total, 0)
  );
}

function isDisclosureDecisionResultShape(value: unknown): value is DisclosureDecisionResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["disclosure", "published_contribution_id", "decided_at"]) &&
    isDisclosureProposalShape(value.disclosure) &&
    isNullableIdentifier(value.published_contribution_id) &&
    typeof value.decided_at === "string" &&
    isUtcTimestamp(value.decided_at)
  );
}

async function requestJson<T>(
  fetchImpl: FetchImplementation,
  url: string,
  init: RequestInit,
  expectedStatus: number,
  validator: (value: unknown) => value is T,
): Promise<T> {
  const response = await fetchImpl(url, {
    credentials: "same-origin",
    cache: "no-store",
    ...init,
    headers: {
      Accept: `application/json, ${PROBLEM_MEDIA_TYPE}`,
      ...(init.headers ?? {}),
    },
  });

  if (response.status !== expectedStatus) {
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    throw new ApiPayloadError();
  }

  if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
    throw new ApiPayloadError();
  }

  const rawPayload = await readBoundedText(response, MAX_PRIVACY_PAYLOAD_BYTES);
  const parsed = parseJsonObjectStrict(rawPayload);
  if (containsForbiddenCredentialKey(parsed)) {
    throw new ApiPayloadError();
  }
  if (!validator(parsed)) {
    throw new ApiPayloadError();
  }
  return parsed;
}

export function createServicesPrivacyClient(
  options: ApiClientOptions = {},
): ServicesPrivacyApiClient {
  const baseUrl = options.baseUrl ?? "/api/v1";
  const fetchImpl = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);

  return {
    listServices(query?: ServicesListQuery, signal?: AbortSignal): Promise<ServiceBindingList> {
      const params = new URLSearchParams();
      if (query?.provider) {
        params.set("provider", query.provider);
      }
      if (query?.status) {
        params.set("status", query.status);
      }
      if (query?.vault_status) {
        params.set("vault_status", query.vault_status);
      }
      if (query?.limit !== undefined) {
        params.set("limit", String(query.limit));
      }
      if (query?.cursor) {
        params.set("cursor", query.cursor);
      }
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/me/services", params),
        { method: "GET", signal },
        200,
        isServiceBindingListShape,
      );
    },

    connectService(
      request: ServiceConnectRequest,
      signal?: AbortSignal,
    ): Promise<ServiceBinding> {
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/me/services"),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        201,
        isServiceBindingShape,
      );
    },

    getService(bindingId: Identifier, signal?: AbortSignal): Promise<ServiceBinding> {
      const safeId = assertIdentifier(bindingId, "service binding identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/me/services/${safeId}`),
        { method: "GET", signal },
        200,
        isServiceBindingShape,
      );
    },

    updateService(
      bindingId: Identifier,
      request: ServiceUpdateRequest,
      signal?: AbortSignal,
    ): Promise<ServiceBinding> {
      const safeId = assertIdentifier(bindingId, "service binding identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/me/services/${safeId}`),
        {
          method: "PATCH",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isServiceBindingShape,
      );
    },

    revokeService(
      bindingId: Identifier,
      request: ServiceRevokeRequest,
      signal?: AbortSignal,
    ): Promise<ServiceRevokeResult> {
      const safeId = assertIdentifier(bindingId, "service binding identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/me/services/${safeId}/revoke`),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isServiceRevokeResultShape,
      );
    },

    listDisclosures(query?: DisclosuresListQuery, signal?: AbortSignal): Promise<DisclosureList> {
      const params = new URLSearchParams();
      if (query?.status) {
        params.set("status", query.status);
      }
      if (query?.room_id) {
        params.set("room_id", assertIdentifier(query.room_id, "room identifier"));
      }
      if (query?.limit !== undefined) {
        params.set("limit", String(query.limit));
      }
      if (query?.cursor) {
        params.set("cursor", query.cursor);
      }
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/me/disclosures", params),
        { method: "GET", signal },
        200,
        isDisclosureListShape,
      );
    },

    decideDisclosure(
      disclosureId: Identifier,
      request: DisclosureDecisionRequest,
      signal?: AbortSignal,
    ): Promise<DisclosureDecisionResult> {
      const safeId = assertIdentifier(disclosureId, "disclosure identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/me/disclosures/${safeId}/decide`),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isDisclosureDecisionResultShape,
      );
    },
  };
}
