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
import {
  PrivacyConflictProblemError,
  isPrivacyConflictProblemError,
  type PrivacyConflictCode,
  type PrivacyConflictProblem,
  type ServiceProviderKind,
} from "./servicesPrivacy";

export {
  isPrivacyConflictProblemError,
  type ApiClientOptions,
  type FetchImplementation,
  type Identifier,
  type PrivacyConflictCode,
  type PrivacyConflictProblem,
  type ServiceProviderKind,
  type Timestamp,
};

export type IdempotencyKey = ContractSchemas["IdempotencyKey"];
export type Sha256Hex = ContractSchemas["Sha256Hex"];
export type RoomKind = ContractSchemas["RoomKind"];
export type MemoryScope = ContractSchemas["MemoryScope"];
export type ResourceVisibility = ContractSchemas["ResourceVisibility"];
export type MemoryCaptureMethod = ContractSchemas["MemoryCaptureMethod"];
export type MemoryConfirmationStatus = ContractSchemas["MemoryConfirmationStatus"];
export type MemoryLifecycleStatus = ContractSchemas["MemoryLifecycleStatus"];
export type MemoryCitation = ContractSchemas["MemoryCitation"];
export type MemoryItem = ContractSchemas["MemoryItem"];
export type MemoryList = ContractSchemas["MemoryList"];
export type MemoryCreateRequest = ContractSchemas["MemoryCreateRequest"];
export type MemoryUpdateRequest = ContractSchemas["MemoryUpdateRequest"];
export type MemoryCorrectRequest = ContractSchemas["MemoryCorrectRequest"];
export type MemoryCorrectionResult = ContractSchemas["MemoryCorrectionResult"];
export type MemorySuggestionStatus = ContractSchemas["MemorySuggestionStatus"];
export type MemorySuggestionDecisionKind = ContractSchemas["MemorySuggestionDecisionKind"];
export type MemorySuggestion = ContractSchemas["MemorySuggestion"];
export type MemorySuggestionList = ContractSchemas["MemorySuggestionList"];
export type MemorySuggestionDecisionRequest = ContractSchemas["MemorySuggestionDecisionRequest"];
export type MemorySuggestionDecisionResult = ContractSchemas["MemorySuggestionDecisionResult"];
export type DeletionTargetKind = ContractSchemas["DeletionTargetKind"];
export type DeletionJobStatus = ContractSchemas["DeletionJobStatus"];
export type DeletionSurfaceKind = ContractSchemas["DeletionSurfaceKind"];
export type DeletionSurfaceStatus = ContractSchemas["DeletionSurfaceStatus"];
export type DeletionSurfaceProgress = ContractSchemas["DeletionSurfaceProgress"];
export type MemoryForgetResult = ContractSchemas["MemoryForgetResult"];
export type DeletionStatusRecord = ContractSchemas["DeletionStatusRecord"];
export type DeletionStatusList = ContractSchemas["DeletionStatusList"];
export type PrivacyExportFormat = ContractSchemas["PrivacyExportFormat"];
export type PrivacyExportRequest = ContractSchemas["PrivacyExportRequest"];
export type MemoryLineageEdge = ContractSchemas["MemoryLineageEdge"];
export type PrivacyExport = ContractSchemas["PrivacyExport"];
export type MemoryCaptureMode = ContractSchemas["MemoryCaptureMode"];
export type PromotionRetentionPolicy = ContractSchemas["PromotionRetentionPolicy"];
export type TemporaryRoomPrivacyRules = ContractSchemas["TemporaryRoomPrivacyRules"];
export type RoomPrivacyPolicy = ContractSchemas["RoomPrivacyPolicy"];
export type RoomPrivacyPolicyUpdateRequest = ContractSchemas["RoomPrivacyPolicyUpdateRequest"];
export type RoomPromoteRequest = ContractSchemas["RoomPromoteRequest"];
export type RoomRenewRequest = ContractSchemas["RoomRenewRequest"];
export type RoomDetail = ContractSchemas["RoomDetail"];

export interface MemoriesListQuery {
  readonly scope?: MemoryScope;
  readonly room_id?: Identifier;
  readonly bot_id?: Identifier;
  readonly confirmation_status?: MemoryConfirmationStatus;
  readonly include_excluded?: boolean;
  readonly include_superseded?: boolean;
  readonly q?: string;
  readonly limit?: number;
  readonly cursor?: string;
}

export interface MemorySuggestionsListQuery {
  readonly status?: MemorySuggestionStatus;
  readonly room_id?: Identifier;
  readonly bot_id?: Identifier;
  readonly limit?: number;
  readonly cursor?: string;
}

export interface DeletionsListQuery {
  readonly status?: DeletionJobStatus;
  readonly target_kind?: DeletionTargetKind;
  readonly limit?: number;
  readonly cursor?: string;
}

export interface MemoryForgetOptions {
  readonly expected_revision?: number;
}

export interface MemoryPrivacyApiClient {
  listMemories(query?: MemoriesListQuery, signal?: AbortSignal): Promise<MemoryList>;
  createMemory(request: MemoryCreateRequest, signal?: AbortSignal): Promise<MemoryItem>;
  getMemory(memoryId: Identifier, signal?: AbortSignal): Promise<MemoryItem>;
  updateMemory(
    memoryId: Identifier,
    request: MemoryUpdateRequest,
    signal?: AbortSignal,
  ): Promise<MemoryItem>;
  correctMemory(
    memoryId: Identifier,
    request: MemoryCorrectRequest,
    signal?: AbortSignal,
  ): Promise<MemoryCorrectionResult>;
  forgetMemory(
    memoryId: Identifier,
    options?: MemoryForgetOptions,
    signal?: AbortSignal,
  ): Promise<MemoryForgetResult>;
  listSuggestions(
    query?: MemorySuggestionsListQuery,
    signal?: AbortSignal,
  ): Promise<MemorySuggestionList>;
  decideSuggestion(
    suggestionId: Identifier,
    request: MemorySuggestionDecisionRequest,
    signal?: AbortSignal,
  ): Promise<MemorySuggestionDecisionResult>;
  exportMemories(request: PrivacyExportRequest, signal?: AbortSignal): Promise<PrivacyExport>;
  listDeletions(query?: DeletionsListQuery, signal?: AbortSignal): Promise<DeletionStatusList>;
  getRoomPrivacyPolicy(roomId: Identifier, signal?: AbortSignal): Promise<RoomPrivacyPolicy>;
  updateRoomPrivacyPolicy(
    roomId: Identifier,
    request: RoomPrivacyPolicyUpdateRequest,
    signal?: AbortSignal,
  ): Promise<RoomPrivacyPolicy>;
  promoteRoom(
    roomId: Identifier,
    request: RoomPromoteRequest,
    signal?: AbortSignal,
  ): Promise<RoomDetail>;
  renewRoom(
    roomId: Identifier,
    request: RoomRenewRequest,
    signal?: AbortSignal,
  ): Promise<RoomDetail>;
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
const CURSOR_PATTERN = /^[A-Za-z0-9_.:=-]{1,128}$/;
const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/;
const MAX_PRIVACY_PAYLOAD_BYTES = 1_000_000;
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;

const MEMORY_SCOPES: ReadonlySet<string> = new Set<MemoryScope>([
  "user_private",
  "user_bot",
  "room_shared",
  "room_bot",
]);

const RESOURCE_VISIBILITIES: ReadonlySet<string> = new Set<ResourceVisibility>([
  "owner_private",
  "room_shared",
  "restricted",
  "deleted",
]);

const MEMORY_CAPTURE_METHODS: ReadonlySet<string> = new Set<MemoryCaptureMethod>([
  "explicit_user_save",
  "accepted_bot_suggestion",
  "user_correction",
  "bot_inferred",
]);

const MEMORY_CONFIRMATION_STATUSES: ReadonlySet<string> = new Set<MemoryConfirmationStatus>([
  "confirmed",
  "inferred",
]);

const MEMORY_LIFECYCLE_STATUSES: ReadonlySet<string> = new Set<MemoryLifecycleStatus>([
  "active",
  "superseded",
  "excluded",
  "forgetting",
  "forgotten",
]);

const MEMORY_SUGGESTION_STATUSES: ReadonlySet<string> = new Set<MemorySuggestionStatus>([
  "pending",
  "accepted",
  "dismissed",
  "expired",
]);

const DELETION_TARGET_KINDS: ReadonlySet<string> = new Set<DeletionTargetKind>([
  "saved_memory",
  "temporary_room",
  "service_binding",
  "derived_artifact",
]);

const DELETION_JOB_STATUSES: ReadonlySet<string> = new Set<DeletionJobStatus>([
  "queued",
  "in_progress",
  "completed",
  "failed",
]);

const DELETION_SURFACE_KINDS: ReadonlySet<string> = new Set<DeletionSurfaceKind>([
  "primary_store",
  "fts5_index",
  "embeddings",
  "summaries",
  "caches",
  "derived_artifacts",
  "replay_payloads",
]);

const DELETION_SURFACE_STATUSES: ReadonlySet<string> = new Set<DeletionSurfaceStatus>([
  "pending",
  "purged",
  "not_applicable",
  "failed",
]);

const PRIVACY_EXPORT_FORMATS: ReadonlySet<string> = new Set<PrivacyExportFormat>([
  "json",
  "json_with_markdown",
]);

const MEMORY_CAPTURE_MODES: ReadonlySet<string> = new Set<MemoryCaptureMode>([
  "disabled",
  "explicit_only",
  "suggest_only",
]);

const SERVICE_PROVIDER_KINDS: ReadonlySet<string> = new Set<ServiceProviderKind>([
  "portfolio",
  "watchlist",
  "market_data",
]);

const ROOM_KINDS: ReadonlySet<string> = new Set<RoomKind>(["persistent", "temporary"]);

const FORBIDDEN_CREDENTIAL_KEY_PATTERN =
  /(?:^|_)(?:secret|token|password|passwd|credential|credentials|api_key|apikey|access_key|private_key|cookie|bearer)(?:$|_)/i;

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
  return typeof value === "string" && value.length >= 1 && value.length <= max;
}

function isNullableCursor(value: unknown): boolean {
  return value === null || (typeof value === "string" && CURSOR_PATTERN.test(value));
}

function isNullableIdentifier(value: unknown): boolean {
  return value === null || isIdentifier(value);
}

function isOptionalNullableIdentifier(value: unknown): boolean {
  return value === undefined || value === null || isIdentifier(value);
}

function isNullableUtcTimestamp(value: unknown): boolean {
  return value === null || (typeof value === "string" && isUtcTimestamp(value));
}

function isOptionalNullableUtcTimestamp(value: unknown): boolean {
  return value === undefined || value === null || (typeof value === "string" && isUtcTimestamp(value));
}

function isUnitIntervalNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= 1;
}

function isSha256Hex(value: unknown): value is Sha256Hex {
  return typeof value === "string" && SHA256_HEX_PATTERN.test(value);
}

function isSafeIntegerInRange(value: unknown, min: number, max: number): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= min && value <= max;
}

function hasUniqueStrings(values: readonly string[]): boolean {
  return new Set(values).size === values.length;
}

function matchesScopeRoomBotInvariant(
  scope: MemoryScope,
  roomId: unknown,
  botId: unknown,
): boolean {
  switch (scope) {
    case "user_private":
      return roomId === null && botId === null;
    case "user_bot":
      return roomId === null && isIdentifier(botId);
    case "room_shared":
      return isIdentifier(roomId) && botId === null;
    case "room_bot":
      return isIdentifier(roomId) && isIdentifier(botId);
  }
}

export function isMemoryCitationShape(value: unknown): value is MemoryCitation {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["citation_id", "memory_id", "visibility", "version", "display_label", "recalled_at"],
      [
        "scope",
        "owner_principal_id",
        "subject",
        "excerpt",
        "origin_evidence_ref",
        "confirmation_status",
        "redacted_reason",
        "recorded_at",
      ],
    )
  ) {
    return false;
  }
  return (
    isIdentifier(value.citation_id) &&
    isIdentifier(value.memory_id) &&
    typeof value.visibility === "string" &&
    RESOURCE_VISIBILITIES.has(value.visibility) &&
    isSafeIntegerAtLeast(value.version, 1) &&
    (value.scope === undefined ||
      (typeof value.scope === "string" && MEMORY_SCOPES.has(value.scope))) &&
    isOptionalNullableIdentifier(value.owner_principal_id) &&
    (value.subject === undefined ||
      value.subject === null ||
      isNonEmptyBoundedString(value.subject, 200)) &&
    (value.excerpt === undefined ||
      value.excerpt === null ||
      (typeof value.excerpt === "string" && value.excerpt.length <= 500)) &&
    isOptionalNullableIdentifier(value.origin_evidence_ref) &&
    (value.confirmation_status === undefined ||
      (typeof value.confirmation_status === "string" &&
        MEMORY_CONFIRMATION_STATUSES.has(value.confirmation_status))) &&
    isNonEmptyBoundedString(value.display_label, 160) &&
    (value.redacted_reason === undefined ||
      value.redacted_reason === null ||
      isNonEmptyBoundedString(value.redacted_reason, 160)) &&
    isOptionalNullableUtcTimestamp(value.recorded_at) &&
    typeof value.recalled_at === "string" &&
    isUtcTimestamp(value.recalled_at)
  );
}

function isMemoryItemShape(value: unknown): value is MemoryItem {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "memory_id",
        "owner_principal_id",
        "subject",
        "content",
        "scope",
        "visibility",
        "author_principal_id",
        "origin_evidence_ref",
        "capture_method",
        "confidence",
        "confirmation_status",
        "status",
        "excluded_from_recall",
        "version",
        "revision",
        "policy_version",
        "supersedes_memory_id",
        "superseded_by_memory_id",
        "room_id",
        "bot_id",
        "expires_at",
        "created_at",
        "updated_at",
      ],
      ["recall_count"],
    )
  ) {
    return false;
  }
  if (typeof value.scope !== "string" || !MEMORY_SCOPES.has(value.scope)) {
    return false;
  }
  return (
    isIdentifier(value.memory_id) &&
    isIdentifier(value.owner_principal_id) &&
    isNonEmptyBoundedString(value.subject, 200) &&
    isNonEmptyBoundedString(value.content, 4000) &&
    typeof value.visibility === "string" &&
    RESOURCE_VISIBILITIES.has(value.visibility) &&
    isIdentifier(value.author_principal_id) &&
    isNullableIdentifier(value.origin_evidence_ref) &&
    typeof value.capture_method === "string" &&
    MEMORY_CAPTURE_METHODS.has(value.capture_method) &&
    isUnitIntervalNumber(value.confidence) &&
    typeof value.confirmation_status === "string" &&
    MEMORY_CONFIRMATION_STATUSES.has(value.confirmation_status) &&
    typeof value.status === "string" &&
    MEMORY_LIFECYCLE_STATUSES.has(value.status) &&
    typeof value.excluded_from_recall === "boolean" &&
    isSafeIntegerAtLeast(value.version, 1) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    isSafeIntegerAtLeast(value.policy_version, 1) &&
    isNullableIdentifier(value.supersedes_memory_id) &&
    isNullableIdentifier(value.superseded_by_memory_id) &&
    matchesScopeRoomBotInvariant(value.scope as MemoryScope, value.room_id, value.bot_id) &&
    (value.recall_count === undefined || isSafeIntegerAtLeast(value.recall_count, 0)) &&
    isNullableUtcTimestamp(value.expires_at) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isMemoryListShape(value: unknown): value is MemoryList {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["principal_id", "items", "policy_version", "next_cursor", "total"]) &&
    isIdentifier(value.principal_id) &&
    Array.isArray(value.items) &&
    value.items.every(isMemoryItemShape) &&
    isSafeIntegerAtLeast(value.policy_version, 1) &&
    isNullableCursor(value.next_cursor) &&
    isSafeIntegerAtLeast(value.total, 0)
  );
}

function isMemoryCorrectionResultShape(value: unknown): value is MemoryCorrectionResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["superseded_memory", "current_memory", "corrected_at"]) &&
    isMemoryItemShape(value.superseded_memory) &&
    isMemoryItemShape(value.current_memory) &&
    typeof value.corrected_at === "string" &&
    isUtcTimestamp(value.corrected_at)
  );
}

function isMemorySuggestionShape(value: unknown): value is MemorySuggestion {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "suggestion_id",
        "owner_principal_id",
        "proposing_bot_id",
        "proposing_bot_display_name",
        "room_id",
        "source_run_id",
        "origin_evidence_ref",
        "proposed_subject",
        "proposed_content",
        "proposed_scope",
        "confidence",
        "status",
        "revision",
        "created_at",
        "updated_at",
      ],
      ["created_memory_id", "expires_at"],
    )
  ) {
    return false;
  }
  return (
    isIdentifier(value.suggestion_id) &&
    isIdentifier(value.owner_principal_id) &&
    isIdentifier(value.proposing_bot_id) &&
    isNonEmptyBoundedString(value.proposing_bot_display_name, 120) &&
    isNullableIdentifier(value.room_id) &&
    isIdentifier(value.source_run_id) &&
    isNullableIdentifier(value.origin_evidence_ref) &&
    isNonEmptyBoundedString(value.proposed_subject, 200) &&
    isNonEmptyBoundedString(value.proposed_content, 4000) &&
    typeof value.proposed_scope === "string" &&
    MEMORY_SCOPES.has(value.proposed_scope) &&
    isUnitIntervalNumber(value.confidence) &&
    typeof value.status === "string" &&
    MEMORY_SUGGESTION_STATUSES.has(value.status) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    isOptionalNullableIdentifier(value.created_memory_id) &&
    isOptionalNullableUtcTimestamp(value.expires_at) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isMemorySuggestionListShape(value: unknown): value is MemorySuggestionList {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["principal_id", "items", "pending_count", "next_cursor", "total"]) &&
    isIdentifier(value.principal_id) &&
    Array.isArray(value.items) &&
    value.items.every(isMemorySuggestionShape) &&
    isSafeIntegerAtLeast(value.pending_count, 0) &&
    isNullableCursor(value.next_cursor) &&
    isSafeIntegerAtLeast(value.total, 0)
  );
}

function isMemorySuggestionDecisionResultShape(
  value: unknown,
): value is MemorySuggestionDecisionResult {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(value, ["suggestion", "decided_at"], ["created_memory"])
  ) {
    return false;
  }
  return (
    isMemorySuggestionShape(value.suggestion) &&
    (value.created_memory === undefined || isMemoryItemShape(value.created_memory)) &&
    typeof value.decided_at === "string" &&
    isUtcTimestamp(value.decided_at)
  );
}

function isDeletionSurfaceProgressShape(value: unknown): value is DeletionSurfaceProgress {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["surface", "status", "updated_at"]) &&
    typeof value.surface === "string" &&
    DELETION_SURFACE_KINDS.has(value.surface) &&
    typeof value.status === "string" &&
    DELETION_SURFACE_STATUSES.has(value.status) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isMemoryForgetResultShape(value: unknown): value is MemoryForgetResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "memory_id",
      "deletion_id",
      "status",
      "immediately_unavailable",
      "conversation_history_unaffected",
      "backup_retention_days",
      "backup_retention_notice",
      "surfaces",
      "requested_at",
    ]) &&
    isIdentifier(value.memory_id) &&
    isIdentifier(value.deletion_id) &&
    typeof value.status === "string" &&
    DELETION_JOB_STATUSES.has(value.status) &&
    value.immediately_unavailable === true &&
    value.conversation_history_unaffected === true &&
    isSafeIntegerAtLeast(value.backup_retention_days, 1) &&
    isNonEmptyBoundedString(value.backup_retention_notice, 300) &&
    Array.isArray(value.surfaces) &&
    value.surfaces.length >= 1 &&
    value.surfaces.every(isDeletionSurfaceProgressShape) &&
    typeof value.requested_at === "string" &&
    isUtcTimestamp(value.requested_at)
  );
}

function isDeletionStatusRecordShape(value: unknown): value is DeletionStatusRecord {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "deletion_id",
      "owner_principal_id",
      "target_kind",
      "target_id_digest",
      "status",
      "immediately_unavailable",
      "conversation_history_unaffected",
      "surfaces",
      "purge_target_seconds",
      "backup_retention_days",
      "backup_retention_notice",
      "revision",
      "requested_at",
      "completed_at",
    ]) &&
    isIdentifier(value.deletion_id) &&
    isIdentifier(value.owner_principal_id) &&
    typeof value.target_kind === "string" &&
    DELETION_TARGET_KINDS.has(value.target_kind) &&
    isSha256Hex(value.target_id_digest) &&
    typeof value.status === "string" &&
    DELETION_JOB_STATUSES.has(value.status) &&
    value.immediately_unavailable === true &&
    typeof value.conversation_history_unaffected === "boolean" &&
    Array.isArray(value.surfaces) &&
    value.surfaces.length >= 1 &&
    value.surfaces.every(isDeletionSurfaceProgressShape) &&
    isSafeIntegerInRange(value.purge_target_seconds, 1, 3600) &&
    isSafeIntegerAtLeast(value.backup_retention_days, 1) &&
    isNonEmptyBoundedString(value.backup_retention_notice, 300) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    typeof value.requested_at === "string" &&
    isUtcTimestamp(value.requested_at) &&
    isNullableUtcTimestamp(value.completed_at)
  );
}

function isDeletionStatusListShape(value: unknown): value is DeletionStatusList {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "principal_id",
      "items",
      "outstanding_count",
      "completed_count",
      "backup_retention_days",
      "backup_retention_notice",
      "next_cursor",
      "total",
    ]) &&
    isIdentifier(value.principal_id) &&
    Array.isArray(value.items) &&
    value.items.every(isDeletionStatusRecordShape) &&
    isSafeIntegerAtLeast(value.outstanding_count, 0) &&
    isSafeIntegerAtLeast(value.completed_count, 0) &&
    isSafeIntegerAtLeast(value.backup_retention_days, 1) &&
    isNonEmptyBoundedString(value.backup_retention_notice, 300) &&
    isNullableCursor(value.next_cursor) &&
    isSafeIntegerAtLeast(value.total, 0)
  );
}

function isMemoryLineageEdgeShape(value: unknown): value is MemoryLineageEdge {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "memory_id",
      "version",
      "supersedes_memory_id",
      "origin_evidence_ref",
      "recorded_at",
    ]) &&
    isIdentifier(value.memory_id) &&
    isSafeIntegerAtLeast(value.version, 1) &&
    isNullableIdentifier(value.supersedes_memory_id) &&
    isNullableIdentifier(value.origin_evidence_ref) &&
    typeof value.recorded_at === "string" &&
    isUtcTimestamp(value.recorded_at)
  );
}

function isPrivacyExportShape(value: unknown): value is PrivacyExport {
  if (
    !isRecord(value) ||
    !hasExactKeys(value, [
      "export_id",
      "schema_version",
      "owner_principal_id",
      "format",
      "exported_at",
      "memory_count",
      "items",
      "lineage",
      "markdown_companion",
      "excluded_forgotten_count",
      "vault_values_excluded",
    ])
  ) {
    return false;
  }
  if (typeof value.format !== "string" || !PRIVACY_EXPORT_FORMATS.has(value.format)) {
    return false;
  }
  const markdownValid =
    value.format === "json"
      ? value.markdown_companion === null
      : typeof value.markdown_companion === "string" && value.markdown_companion.length >= 1;
  return (
    isIdentifier(value.export_id) &&
    value.schema_version === "1.0" &&
    isIdentifier(value.owner_principal_id) &&
    typeof value.exported_at === "string" &&
    isUtcTimestamp(value.exported_at) &&
    isSafeIntegerAtLeast(value.memory_count, 0) &&
    Array.isArray(value.items) &&
    value.items.every(isMemoryItemShape) &&
    Array.isArray(value.lineage) &&
    value.lineage.every(isMemoryLineageEdgeShape) &&
    markdownValid &&
    isSafeIntegerAtLeast(value.excluded_forgotten_count, 0) &&
    value.vault_values_excluded === true
  );
}

function isTemporaryRoomPrivacyRulesShape(value: unknown): value is TemporaryRoomPrivacyRules {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "default_ttl_hours",
      "renewable",
      "excluded_from_backups",
      "purge_target_minutes",
      "tombstone_retained",
      "survival_notice",
    ]) &&
    isSafeIntegerInRange(value.default_ttl_hours, 1, 24) &&
    typeof value.renewable === "boolean" &&
    value.excluded_from_backups === true &&
    isSafeIntegerInRange(value.purge_target_minutes, 1, 60) &&
    value.tombstone_retained === true &&
    isNonEmptyBoundedString(value.survival_notice, 300)
  );
}

function isRoomPrivacyPolicyShape(value: unknown): value is RoomPrivacyPolicy {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "room_id",
        "room_kind",
        "policy_version",
        "memory_capture_mode",
        "memory_recall_enabled",
        "allow_service_invocations",
        "allowed_service_providers",
        "default_disclosure_requires_approval",
        "local_only_processing",
        "paid_ai_disabled_in_v1",
        "updated_by_principal_id",
        "updated_at",
      ],
      ["temporary_room_rules"],
    )
  ) {
    return false;
  }
  if (typeof value.room_kind !== "string" || !ROOM_KINDS.has(value.room_kind)) {
    return false;
  }
  const temporaryRulesValid =
    value.room_kind === "temporary"
      ? isTemporaryRoomPrivacyRulesShape(value.temporary_room_rules)
      : value.temporary_room_rules === undefined ||
        isTemporaryRoomPrivacyRulesShape(value.temporary_room_rules);

  const providersValid =
    Array.isArray(value.allowed_service_providers) &&
    value.allowed_service_providers.every(
      (provider): provider is string =>
        typeof provider === "string" && SERVICE_PROVIDER_KINDS.has(provider),
    ) &&
    hasUniqueStrings(value.allowed_service_providers);

  return (
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.policy_version, 1) &&
    typeof value.memory_capture_mode === "string" &&
    MEMORY_CAPTURE_MODES.has(value.memory_capture_mode) &&
    typeof value.memory_recall_enabled === "boolean" &&
    typeof value.allow_service_invocations === "boolean" &&
    providersValid &&
    value.default_disclosure_requires_approval === true &&
    typeof value.local_only_processing === "boolean" &&
    value.paid_ai_disabled_in_v1 === true &&
    temporaryRulesValid &&
    isIdentifier(value.updated_by_principal_id) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isRoomDetailShape(value: unknown): value is RoomDetail {
  if (
    !isRecord(value) ||
    !hasExactKeys(value, ["room", "policy", "members", "watermark", "unread", "updated_at"])
  ) {
    return false;
  }
  if (!isRecord(value.room) || !isRecord(value.policy)) {
    return false;
  }
  return (
    isIdentifier(value.room.room_id) &&
    typeof value.room.title === "string" &&
    value.room.title.length >= 1 &&
    isSafeIntegerAtLeast(value.room.revision, 0) &&
    typeof value.policy.room_kind === "string" &&
    ROOM_KINDS.has(value.policy.room_kind) &&
    isOptionalNullableUtcTimestamp(value.policy.expires_at) &&
    Array.isArray(value.members) &&
    isRecord(value.watermark) &&
    isRecord(value.unread) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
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

export function createMemoryPrivacyClient(
  options: ApiClientOptions = {},
): MemoryPrivacyApiClient {
  const baseUrl = options.baseUrl ?? "/api/v1";
  const fetchImpl = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);

  return {
    listMemories(query?: MemoriesListQuery, signal?: AbortSignal): Promise<MemoryList> {
      const params = new URLSearchParams();
      if (query?.scope) {
        params.set("scope", query.scope);
      }
      if (query?.room_id) {
        params.set("room_id", assertIdentifier(query.room_id, "room identifier"));
      }
      if (query?.bot_id) {
        params.set("bot_id", assertIdentifier(query.bot_id, "bot identifier"));
      }
      if (query?.confirmation_status) {
        params.set("confirmation_status", query.confirmation_status);
      }
      if (query?.include_excluded !== undefined) {
        params.set("include_excluded", String(query.include_excluded));
      }
      if (query?.include_superseded !== undefined) {
        params.set("include_superseded", String(query.include_superseded));
      }
      if (query?.q && query.q.trim().length > 0) {
        params.set("q", query.q.trim());
      }
      if (query?.limit !== undefined) {
        params.set("limit", String(query.limit));
      }
      if (query?.cursor) {
        params.set("cursor", query.cursor);
      }
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/memories", params),
        { method: "GET", signal },
        200,
        isMemoryListShape,
      );
    },

    createMemory(request: MemoryCreateRequest, signal?: AbortSignal): Promise<MemoryItem> {
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/memories"),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        201,
        isMemoryItemShape,
      );
    },

    getMemory(memoryId: Identifier, signal?: AbortSignal): Promise<MemoryItem> {
      const safeId = assertIdentifier(memoryId, "memory identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/memories/${safeId}`),
        { method: "GET", signal },
        200,
        isMemoryItemShape,
      );
    },

    updateMemory(
      memoryId: Identifier,
      request: MemoryUpdateRequest,
      signal?: AbortSignal,
    ): Promise<MemoryItem> {
      const safeId = assertIdentifier(memoryId, "memory identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/memories/${safeId}`),
        {
          method: "PATCH",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isMemoryItemShape,
      );
    },

    correctMemory(
      memoryId: Identifier,
      request: MemoryCorrectRequest,
      signal?: AbortSignal,
    ): Promise<MemoryCorrectionResult> {
      const safeId = assertIdentifier(memoryId, "memory identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/memories/${safeId}/correct`),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        201,
        isMemoryCorrectionResultShape,
      );
    },

    forgetMemory(
      memoryId: Identifier,
      options?: MemoryForgetOptions,
      signal?: AbortSignal,
    ): Promise<MemoryForgetResult> {
      const safeId = assertIdentifier(memoryId, "memory identifier");
      const params = new URLSearchParams();
      if (options?.expected_revision !== undefined) {
        params.set("expected_revision", String(options.expected_revision));
      }
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/memories/${safeId}`, params),
        { method: "DELETE", signal },
        200,
        isMemoryForgetResultShape,
      );
    },

    listSuggestions(
      query?: MemorySuggestionsListQuery,
      signal?: AbortSignal,
    ): Promise<MemorySuggestionList> {
      const params = new URLSearchParams();
      if (query?.status) {
        params.set("status", query.status);
      }
      if (query?.room_id) {
        params.set("room_id", assertIdentifier(query.room_id, "room identifier"));
      }
      if (query?.bot_id) {
        params.set("bot_id", assertIdentifier(query.bot_id, "bot identifier"));
      }
      if (query?.limit !== undefined) {
        params.set("limit", String(query.limit));
      }
      if (query?.cursor) {
        params.set("cursor", query.cursor);
      }
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/memories/suggestions", params),
        { method: "GET", signal },
        200,
        isMemorySuggestionListShape,
      );
    },

    decideSuggestion(
      suggestionId: Identifier,
      request: MemorySuggestionDecisionRequest,
      signal?: AbortSignal,
    ): Promise<MemorySuggestionDecisionResult> {
      const safeId = assertIdentifier(suggestionId, "memory suggestion identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/memories/suggestions/${safeId}/decide`),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isMemorySuggestionDecisionResultShape,
      );
    },

    exportMemories(request: PrivacyExportRequest, signal?: AbortSignal): Promise<PrivacyExport> {
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/me/exports"),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isPrivacyExportShape,
      );
    },

    listDeletions(query?: DeletionsListQuery, signal?: AbortSignal): Promise<DeletionStatusList> {
      const params = new URLSearchParams();
      if (query?.status) {
        params.set("status", query.status);
      }
      if (query?.target_kind) {
        params.set("target_kind", query.target_kind);
      }
      if (query?.limit !== undefined) {
        params.set("limit", String(query.limit));
      }
      if (query?.cursor) {
        params.set("cursor", query.cursor);
      }
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, "/me/deletions", params),
        { method: "GET", signal },
        200,
        isDeletionStatusListShape,
      );
    },

    getRoomPrivacyPolicy(roomId: Identifier, signal?: AbortSignal): Promise<RoomPrivacyPolicy> {
      const safeId = assertIdentifier(roomId, "room identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/rooms/${safeId}/privacy-policy`),
        { method: "GET", signal },
        200,
        isRoomPrivacyPolicyShape,
      );
    },

    updateRoomPrivacyPolicy(
      roomId: Identifier,
      request: RoomPrivacyPolicyUpdateRequest,
      signal?: AbortSignal,
    ): Promise<RoomPrivacyPolicy> {
      const safeId = assertIdentifier(roomId, "room identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/rooms/${safeId}/privacy-policy`),
        {
          method: "PUT",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isRoomPrivacyPolicyShape,
      );
    },

    promoteRoom(
      roomId: Identifier,
      request: RoomPromoteRequest,
      signal?: AbortSignal,
    ): Promise<RoomDetail> {
      const safeId = assertIdentifier(roomId, "room identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/rooms/${safeId}/promote`),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isRoomDetailShape,
      );
    },

    renewRoom(
      roomId: Identifier,
      request: RoomRenewRequest,
      signal?: AbortSignal,
    ): Promise<RoomDetail> {
      const safeId = assertIdentifier(roomId, "room identifier");
      return requestJson(
        fetchImpl,
        buildUrl(baseUrl, `/rooms/${safeId}/renew`),
        {
          method: "POST",
          signal,
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        200,
        isRoomDetailShape,
      );
    },
  };
}
