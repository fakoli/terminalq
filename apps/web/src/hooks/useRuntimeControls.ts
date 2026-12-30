import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { cancellableBotTasks } from "../botTasks";

import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  PROBLEM_MEDIA_TYPE,
  UTF8_ENCODER,
  hasMediaType,
  isIdentifier,
  isRecord,
  isSafeIntegerAtLeast,
  isUtcTimestamp,
  parseProblemText,
  type ContractSchemas,
  type FetchImplementation,
  type Identifier,
  type Timestamp,
} from "../api/client";
import {
  parseDurableEventEnvelope,
  DEFAULT_POLLING_INTERVAL_MS,
  DEFAULT_RECONNECT_DELAYS_MS,
  MAX_SSE_FRAME_BYTES,
  parseHeartbeatFrame,
  parseResetFrame,
  subscribeBoundedSseStream,
} from "../api/sse";

export type { FetchImplementation, Identifier, Timestamp };

export type RuntimeSlug = ContractSchemas["RuntimeSlug"];
export type ToolVersion = ContractSchemas["ToolVersion"];
export type Sha256Hex = ContractSchemas["Sha256Hex"];
export type IdempotencyKey = ContractSchemas["IdempotencyKey"];
export type BotCapability = ContractSchemas["BotCapability"];
export type BotLifecycleStatus = ContractSchemas["BotLifecycleStatus"];
export type BotOutputType = ContractSchemas["BotOutputType"];
export type BotVersionRecord = ContractSchemas["BotVersionRecord"];
export type EffectiveBotPermissions = ContractSchemas["EffectiveBotPermissions"];
export type BotSummary = ContractSchemas["BotSummary"];
export type BotDetail = ContractSchemas["BotDetail"];
export type BotCreateRequest = ContractSchemas["BotCreateRequest"];
export type BotList = ContractSchemas["BotList"];
export type ProcessingDestinationKind = ContractSchemas["ProcessingDestinationKind"];
export type ProcessingDestination = ContractSchemas["ProcessingDestination"];
export type ProcessingPolicy = ContractSchemas["ProcessingPolicy"];
export type RuntimeBotRunStatus = ContractSchemas["RuntimeBotRunStatus"];
export type RuntimeCompletionOutcome = ContractSchemas["RuntimeCompletionOutcome"];
export type TurnBudgetSnapshot = ContractSchemas["TurnBudgetSnapshot"];
export type ContextTruncationReceipt = ContractSchemas["ContextTruncationReceipt"];
export type RuntimeBotRun = ContractSchemas["RuntimeBotRun"];
export type RuntimeBotRunList = ContractSchemas["RuntimeBotRunList"];
export type RuntimeBotRunDetail = ContractSchemas["RuntimeBotRunDetail"];
export type RoomCancelRequest = ContractSchemas["RoomCancelRequest"];
export type BotRunCancelResult = ContractSchemas["BotRunCancelResult"];
export type ToolCallStatus = ContractSchemas["ToolCallStatus"];
export type WorkerIsolationReceipt = ContractSchemas["WorkerIsolationReceipt"];
export type ToolCallCostSummary = ContractSchemas["ToolCallCostSummary"];
export type CalculationLineage = ContractSchemas["CalculationLineage"];
export type ToolCallReceipt = ContractSchemas["ToolCallReceipt"];
export type ApprovalStatus = ContractSchemas["ApprovalStatus"];
export type ApprovalDecisionKind = ContractSchemas["ApprovalDecisionKind"];
export type DisclosureAudienceKind = ContractSchemas["DisclosureAudienceKind"];
export type DisclosureAudience = ContractSchemas["DisclosureAudience"];
export type ApprovalBinding = ContractSchemas["ApprovalBinding"];
export type ApprovalDecisionRecord = ContractSchemas["ApprovalDecisionRecord"];
export type ApprovalRequestSummary = ContractSchemas["ApprovalRequestSummary"];
export type ApprovalList = ContractSchemas["ApprovalList"];
export type ApprovalDecisionRequest = ContractSchemas["ApprovalDecisionRequest"];
export type ApprovalDecisionResult = ContractSchemas["ApprovalDecisionResult"];
export type RuntimeConflictProblem = ContractSchemas["RuntimeConflictProblem"];

export type RuntimeConflictCode = NonNullable<RuntimeConflictProblem["code"]>;

export interface RuntimeBotRunStatusEventPayload {
  readonly run_id: Identifier;
  readonly turn_id: Identifier;
  readonly bot_id: Identifier;
  readonly bot_version: number;
  readonly status: RuntimeBotRunStatus;
  readonly revision: number;
  readonly execution_generation: number;
  readonly execution_mode: "synthetic" | "live";
  readonly has_uncertain_external_effect?: boolean;
  readonly contribution_id?: Identifier | null;
  readonly failure_code?: string | null;
}

export interface RuntimeToolCallStatusEventPayload {
  readonly tool_call_id: Identifier;
  readonly run_id: Identifier;
  readonly turn_id: Identifier;
  readonly bot_id: Identifier;
  readonly tool_id: RuntimeSlug;
  readonly tool_version: ToolVersion;
  readonly status: ToolCallStatus;
  readonly revision: number;
  readonly execution_generation: number;
  readonly execution_mode: "synthetic" | "live";
  readonly approval_id?: Identifier | null;
  readonly evidence_ids?: readonly Identifier[];
  readonly safe_input_summary?: string;
  readonly outcome_summary?: string | null;
}

export interface RuntimeApprovalRequestedEventPayload {
  readonly approval_id: Identifier;
  readonly run_id: Identifier;
  readonly tool_call_id: Identifier;
  readonly requester_bot_id: Identifier;
  readonly owner_principal_id: Identifier;
  readonly tool_id: RuntimeSlug;
  readonly tool_version: ToolVersion;
  readonly canonical_args_digest: Sha256Hex;
  readonly target_resource_id: Identifier;
  readonly disclosure_audience_kind: DisclosureAudienceKind;
  readonly destination_kind: ProcessingDestinationKind;
  readonly policy_revision: number;
  readonly max_uses: 1;
  readonly expires_at: Timestamp;
  readonly revision: number;
  readonly purpose?: string;
}

export interface RuntimeApprovalResolvedEventPayload {
  readonly approval_id: Identifier;
  readonly run_id: Identifier;
  readonly tool_call_id: Identifier;
  readonly status: Exclude<ApprovalStatus, "pending">;
  readonly revision: number;
  readonly policy_revision: number;
  readonly uses_consumed: number;
  readonly authorizer_principal_id?: Identifier | null;
  readonly decision?: ApprovalDecisionKind | null;
  readonly resolved_at?: Timestamp;
}

export interface RuntimeSseEnvelope<EventType extends string, Payload> {
  readonly event_id: string;
  readonly room_id: Identifier;
  readonly room_seq: number;
  readonly event_type: EventType;
  readonly entity_id: Identifier;
  readonly entity_revision: number;
  readonly occurred_at: Timestamp;
  readonly payload: Payload;
}

export type RuntimeSseEvent =
  | RuntimeSseEnvelope<"botrun.status", RuntimeBotRunStatusEventPayload>
  | RuntimeSseEnvelope<"toolcall.status", RuntimeToolCallStatusEventPayload>
  | RuntimeSseEnvelope<"approval.requested", RuntimeApprovalRequestedEventPayload>
  | RuntimeSseEnvelope<"approval.resolved", RuntimeApprovalResolvedEventPayload>;

export interface RuntimeStreamHandlers {
  readonly onOpen: () => void;
  readonly onEvent: (event: RuntimeSseEvent) => void;
  readonly onHeartbeat?: () => void;
  readonly onReset?: (reason: string) => void;
  readonly onClose?: () => void;
  readonly onError: (error: Error) => void;
}

export interface RuntimeStreamSubscription {
  close(): void;
}

export interface RuntimeStreamTransport {
  subscribe(
    roomId: Identifier,
    handlers: RuntimeStreamHandlers,
    options?: { readonly lastEventId?: number | null },
  ): RuntimeStreamSubscription;
}

export type RuntimeAuthorizationLossReason =
  | "unauthorized"
  | "forbidden"
  | "not_found"
  | "authorization_changed";

export type RuntimeStreamStatus =
  | "idle"
  | "connecting"
  | "open"
  | "polling"
  | "unauthorized"
  | "error";

export interface RuntimeSurfaceError {
  readonly status: number | null;
  readonly code: string;
  readonly detail: string;
}

export interface RuntimeConflictNotice {
  readonly code: string;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export interface DecideApprovalInput {
  readonly decision: ApprovalDecisionKind;
  readonly expected_policy_revision: number;
  readonly expected_canonical_args_digest: Sha256Hex;
  readonly note?: string | null;
  readonly idempotency_key?: IdempotencyKey;
}

export interface CancelRunInput {
  readonly reason?: string | null;
  readonly expected_revision?: number;
  readonly idempotency_key?: IdempotencyKey;
}

export interface UseRuntimeControlsOptions {
  readonly roomId: Identifier | null;
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly streamTransport?: RuntimeStreamTransport;
  readonly autoLoad?: boolean;
  readonly autoConnectStream?: boolean;
  readonly reconnectDelaysMs?: readonly number[];
  readonly pollingIntervalMs?: number | null;
  readonly maxFrameBytes?: number;
  readonly maxJitterRatio?: number;
  readonly random?: () => number;
  readonly onAuthorizationLost?: (reason: RuntimeAuthorizationLossReason) => void;
  readonly initialBots?: readonly BotSummary[];
  readonly initialRuns?: readonly RuntimeBotRun[];
  readonly initialReceipts?: readonly ToolCallReceipt[];
  readonly initialApprovals?: readonly ApprovalRequestSummary[];
}

export interface CreateLocalBotInput {
  readonly display_name: string;
  readonly role: string;
  readonly instructions: string;
  readonly model_id: string;
}

export interface UseRuntimeControlsResult {
  readonly bots: readonly BotSummary[];
  readonly runs: readonly RuntimeBotRun[];
  readonly receipts: readonly ToolCallReceipt[];
  readonly approvals: readonly ApprovalRequestSummary[];
  readonly pendingApprovalCount: number;
  readonly streamStatus: RuntimeStreamStatus;
  readonly loading: boolean;
  readonly refreshing: boolean;
  readonly busyApprovalIds: ReadonlySet<string>;
  readonly busyRunIds: ReadonlySet<string>;
  readonly error: RuntimeSurfaceError | null;
  readonly conflictByApprovalId: Readonly<Record<string, RuntimeConflictNotice>>;
  readonly conflictByRunId: Readonly<Record<string, RuntimeConflictNotice>>;
  readonly lastCancelResult: BotRunCancelResult | null;
  readonly announcement: string | null;
  readonly refresh: () => Promise<void>;
  readonly loadRunDetail: (runId: Identifier) => Promise<RuntimeBotRunDetail | null>;
  readonly refreshToolCall: (toolCallId: Identifier) => Promise<ToolCallReceipt | null>;
  readonly refreshApprovals: () => Promise<void>;
  readonly decideApproval: (
    approvalId: Identifier,
    request: DecideApprovalInput,
  ) => Promise<ApprovalDecisionResult | null>;
  readonly cancelRun: (
    runId: Identifier,
    request?: CancelRunInput,
  ) => Promise<BotRunCancelResult | null>;
  readonly createBot: (request: BotCreateRequest) => Promise<BotSummary>;
  readonly createLocalBot: (input: CreateLocalBotInput) => Promise<BotSummary>;
  readonly applyRuntimeEvent: (event: RuntimeSseEvent) => void;
  readonly clearError: () => void;
}

const DEFAULT_API_BASE_URL = "/api/v1";
const DEFAULT_MAX_JITTER_RATIO = 0.2;
const MAX_RUNTIME_PAYLOAD_BYTES = 1_000_000;
const NON_RUNTIME_ROOM_EVENT_TYPES: ReadonlySet<string> = new Set([
  "submission.filing",
  "contribution.created",
  "artifact.published",
  "mandate.updated",
  "room.updated",
  "room.archived",
  "room.expired",
  "member.joined",
  "member.removed",
  "invitation.updated",
  "message.created",
  "turn.updated",
  "bot.run.updated",
  "handoff.created",
  "pin.updated",
  "read.state.updated",
  "service.revoked",
  "disclosure.requested",
  "disclosure.resolved",
  "memory.updated",
  "deletion.progressed",
  "portfolio.imported",
]);
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;
const RUNTIME_CONFLICT_TYPE = "https://terminalq.local/problems/runtime-conflict";
const ROOM_CONFLICT_TYPE = "https://terminalq.local/problems/room-conflict";
const SHA256_HEX_PATTERN = /^[0-9a-f]{64}$/;
const RUNTIME_SLUG_PATTERN = /^[a-z][a-z0-9_.-]{0,127}$/;

const RUNTIME_CONFLICT_CODES: ReadonlySet<string> = new Set<RuntimeConflictCode>([
  "conflicting_idempotency_key",
  "stale_revision",
  "stale_policy_revision",
  "stale_execution_generation",
  "version_already_exists",
  "bot_disabled",
  "tool_disabled",
  "approval_not_pending",
  "approval_expired",
  "approval_cancelled",
  "approval_revoked",
  "allowance_exhausted",
  "binding_mismatch",
  "uncertain_external_effect",
  "budget_exceeded",
  "isolation_unavailable",
]);

const TOOL_CALL_STATUSES: ReadonlySet<string> = new Set<ToolCallStatus>([
  "requested",
  "awaiting_approval",
  "authorized",
  "running",
  "completed",
  "denied",
  "failed",
  "cancelled",
  "timed_out",
  "uncertain",
]);

const APPROVAL_STATUSES: ReadonlySet<string> = new Set<ApprovalStatus>([
  "pending",
  "approved",
  "denied",
  "cancelled",
  "expired",
  "consumed",
]);

const BOT_RUN_STATUSES: ReadonlySet<string> = new Set<RuntimeBotRunStatus>([
  "queued",
  "running",
  "awaiting_approval",
  "completed",
  "failed",
  "cancelled",
  "timed_out",
  "interrupted",
]);

class RuntimeConflictError extends ApiResponseError {
  readonly code: string;
  readonly detail: string;

  constructor(status: number, code: string, detail: string) {
    super(status, detail);
    this.name = "RuntimeConflictError";
    this.code = code;
    this.detail = detail;
  }
}

function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === "AbortError";
}

function authLossReasonFromError(error: unknown): RuntimeAuthorizationLossReason | null {
  if (!(error instanceof ApiResponseError)) {
    return null;
  }
  switch (error.status) {
    case 401:
      return "unauthorized";
    case 403:
      return "forbidden";
    case 404:
      return "not_found";
    default:
      return null;
  }
}

function normalizeBaseUrl(baseUrl: string | undefined): string {
  const trimmed = (baseUrl ?? DEFAULT_API_BASE_URL).trim();
  return trimmed.endsWith("/") ? trimmed.slice(0, -1) : trimmed;
}

function createIdempotencyKey(prefix: string): IdempotencyKey {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return `${prefix}_${globalThis.crypto.randomUUID().replaceAll("-", "")}`;
  }
  return `${prefix}_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
}

function describeApprovalConflict(code: string, fallbackDetail?: string): string {
  switch (code) {
    case "approval_expired":
      return "This single-use approval expired before a decision was recorded. Refresh approval state to confirm its final status.";
    case "approval_cancelled":
      return "This approval request was cancelled because its run or turn stopped. Refresh approval state to view the updated status.";
    case "approval_revoked":
      return "Underlying service or permission access was revoked, invalidating this approval. Refresh approval state before retrying.";
    case "approval_not_pending":
      return "This approval request is no longer pending and was already decided or closed elsewhere. Refresh approval state to see the recorded decision.";
    case "allowance_exhausted":
      return "This single-use approval has already been consumed (max 1 use). Refresh approval state to view its final state.";
    case "binding_mismatch":
      return "The approval binding or canonical arguments digest no longer matches the current request. Refresh approval state to inspect the exact parameters.";
    case "stale_policy_revision":
      return "Room or runtime policy changed while this approval was open. Refresh approval state to review the updated policy revision.";
    case "conflicting_idempotency_key":
      return "A different decision was already submitted with this idempotency key. Refresh approval state to inspect the recorded outcome.";
    case "stale_revision":
      return "Approval state changed concurrently. Refresh approval state before taking action.";
    default:
      return (
        fallbackDetail ||
        "This approval could not be decided due to a conflict. Refresh approval state to review the latest status."
      );
  }
}

function describeRunCancelConflict(code: string, fallbackDetail?: string): string {
  switch (code) {
    case "stale_revision":
    case "stale_execution_generation":
      return "Run state changed while cancelling. Refresh runtime state to see the latest status.";
    case "conflicting_idempotency_key":
      return "A different cancellation request was already recorded for this key. Refresh runtime state.";
    default:
      return (
        fallbackDetail ||
        "This run could not be cancelled due to a state conflict. Refresh runtime state."
      );
  }
}

function toSurfaceError(error: unknown): RuntimeSurfaceError {
  if (error instanceof RuntimeConflictError) {
    return {
      status: error.status,
      code: error.code,
      detail: error.detail,
    };
  }
  if (error instanceof ApiProblemError) {
    return {
      status: error.status,
      code: error.code,
      detail: error.detail,
    };
  }
  if (error instanceof ApiPayloadError) {
    return {
      status: null,
      code: "invalid_payload",
      detail: error.message,
    };
  }
  if (error instanceof ApiResponseError) {
    return {
      status: error.status,
      code: `http_${error.status}`,
      detail: error.message,
    };
  }
  return {
    status: null,
    code: "request_failed",
    detail: "Unable to complete the runtime request.",
  };
}

function parseBoundedJsonText(rawPayload: string, maxBytes: number): unknown {
  if (UTF8_ENCODER.encode(rawPayload).byteLength > maxBytes) {
    throw new ApiPayloadError();
  }
  try {
    return JSON.parse(rawPayload) as unknown;
  } catch {
    throw new ApiPayloadError();
  }
}

async function readBoundedText(response: Response, maxBytes: number): Promise<string> {
  if (response.body && typeof response.body.getReader === "function") {
    const reader = response.body.getReader();
    const decoder = new TextDecoder("utf-8", { fatal: true });
    let totalBytes = 0;
    let output = "";
    try {
      while (true) {
        const chunk = await reader.read();
        if (chunk.done) {
          break;
        }
        totalBytes += chunk.value.byteLength;
        if (totalBytes > maxBytes) {
          await reader.cancel();
          throw new ApiPayloadError();
        }
        output += decoder.decode(chunk.value, { stream: true });
      }
      output += decoder.decode();
      return output;
    } catch (error) {
      if (error instanceof ApiPayloadError) {
        throw error;
      }
      throw error;
    }
  }
  const text = await response.text();
  if (UTF8_ENCODER.encode(text).byteLength > maxBytes) {
    throw new ApiPayloadError();
  }
  return text;
}

async function parseErrorResponse(response: Response): Promise<never> {
  const contentType = response.headers?.get?.("content-type") ?? null;
  let rawText = "";
  try {
    rawText = await readBoundedText(response, MAX_PROBLEM_PAYLOAD_BYTES);
  } catch {
    throw new ApiResponseError(response.status, `TerminalQ API request failed (${response.status})`);
  }

  if (response.status === 409 && rawText.trim().length > 0) {
    try {
      const parsed = JSON.parse(rawText) as unknown;
      if (
        isRecord(parsed) &&
        (parsed.type === RUNTIME_CONFLICT_TYPE || parsed.type === ROOM_CONFLICT_TYPE) &&
        typeof parsed.code === "string" &&
        typeof parsed.detail === "string"
      ) {
        const safeCode =
          parsed.type === RUNTIME_CONFLICT_TYPE && RUNTIME_CONFLICT_CODES.has(parsed.code)
            ? parsed.code
            : parsed.code;
        throw new RuntimeConflictError(409, safeCode, parsed.detail);
      }
    } catch (error) {
      if (error instanceof RuntimeConflictError) {
        throw error;
      }
    }
  }

  if (hasMediaType(contentType, PROBLEM_MEDIA_TYPE) && rawText.trim().length > 0) {
    try {
      const problem = parseProblemText(rawText, response.status);
      throw new ApiProblemError(problem);
    } catch (error) {
      if (error instanceof ApiProblemError) {
        throw error;
      }
    }
  }

  throw new ApiResponseError(response.status, `TerminalQ API request failed (${response.status})`);
}

function isSafeReceipt(value: unknown): value is ToolCallReceipt {
  if (!isRecord(value)) {
    return false;
  }
  if (
    !isIdentifier(value.tool_call_id) ||
    !isIdentifier(value.run_id) ||
    !isIdentifier(value.turn_id) ||
    !isIdentifier(value.room_id) ||
    !isIdentifier(value.bot_id) ||
    !isSafeIntegerAtLeast(value.bot_version, 1) ||
    typeof value.tool_id !== "string" ||
    !RUNTIME_SLUG_PATTERN.test(value.tool_id) ||
    typeof value.tool_version !== "string" ||
    value.tool_version.length === 0 ||
    typeof value.status !== "string" ||
    !TOOL_CALL_STATUSES.has(value.status) ||
    !isSafeIntegerAtLeast(value.revision, 1) ||
    !isSafeIntegerAtLeast(value.execution_generation, 1) ||
    (value.execution_mode !== "synthetic" && value.execution_mode !== "live") ||
    typeof value.canonical_args_digest !== "string" ||
    !SHA256_HEX_PATTERN.test(value.canonical_args_digest) ||
    typeof value.safe_input_summary !== "string" ||
    !Array.isArray(value.evidence_ids) ||
    !isRecord(value.isolation) ||
    !isRecord(value.cost) ||
    typeof value.post_revocation_redacted !== "boolean" ||
    !Array.isArray(value.warnings) ||
    typeof value.requested_at !== "string" ||
    !isUtcTimestamp(value.requested_at)
  ) {
    return false;
  }
  return true;
}

function sanitizeReceipt(receipt: ToolCallReceipt): ToolCallReceipt {
  // Explicitly project only allowlisted contract fields so untrusted extra keys
  // (raw process streams, credentials, hidden instructions, private reasoning) are never retained.
  return {
    tool_call_id: receipt.tool_call_id,
    run_id: receipt.run_id,
    turn_id: receipt.turn_id,
    room_id: receipt.room_id,
    bot_id: receipt.bot_id,
    bot_version: receipt.bot_version,
    tool_id: receipt.tool_id,
    tool_version: receipt.tool_version,
    status: receipt.status,
    revision: receipt.revision,
    execution_generation: receipt.execution_generation,
    execution_mode: receipt.execution_mode,
    canonical_args_digest: receipt.canonical_args_digest,
    safe_input_summary: receipt.safe_input_summary,
    outcome_summary: receipt.outcome_summary ?? null,
    approval_id: receipt.approval_id ?? null,
    approval_status: receipt.approval_status ?? null,
    evidence_ids: Array.from(new Set(receipt.evidence_ids)),
    calculation_lineage: receipt.calculation_lineage
      ? {
          calculation_id: receipt.calculation_lineage.calculation_id,
          calculation_name: receipt.calculation_lineage.calculation_name,
          calculation_version: receipt.calculation_lineage.calculation_version,
          input_evidence_ids: Array.from(new Set(receipt.calculation_lineage.input_evidence_ids)),
          formula_summary: receipt.calculation_lineage.formula_summary,
          inputs_digest: receipt.calculation_lineage.inputs_digest,
          computed_at: receipt.calculation_lineage.computed_at,
        }
      : undefined,
    isolation: {
      backend: receipt.isolation.backend,
      network_egress: receipt.isolation.network_egress,
      read_only_root_fs: receipt.isolation.read_only_root_fs,
      limit_exceeded: receipt.isolation.limit_exceeded ?? null,
      vault_ref: receipt.isolation.vault_ref ?? null,
    },
    cost: {
      tokens_used: receipt.cost.tokens_used,
      duration_ms: receipt.cost.duration_ms,
      estimated_cost_micros: receipt.cost.estimated_cost_micros,
      currency: receipt.cost.currency,
      quota_bucket: receipt.cost.quota_bucket ?? null,
    },
    post_revocation_redacted: receipt.post_revocation_redacted,
    warnings: [...receipt.warnings],
    requested_at: receipt.requested_at,
    started_at: receipt.started_at ?? null,
    completed_at: receipt.completed_at ?? null,
  };
}

function isSafeApproval(value: unknown): value is ApprovalRequestSummary {
  if (!isRecord(value)) {
    return false;
  }
  if (
    !isIdentifier(value.approval_id) ||
    !isIdentifier(value.room_id) ||
    !isIdentifier(value.turn_id) ||
    !isIdentifier(value.run_id) ||
    !isIdentifier(value.tool_call_id) ||
    !isIdentifier(value.requester_bot_id) ||
    !isSafeIntegerAtLeast(value.requester_bot_version, 1) ||
    typeof value.requester_display_name !== "string" ||
    !isIdentifier(value.owner_principal_id) ||
    typeof value.purpose !== "string" ||
    typeof value.action_summary !== "string" ||
    typeof value.affected_resource_summary !== "string" ||
    typeof value.safe_input_summary !== "string" ||
    !isRecord(value.binding) ||
    typeof value.status !== "string" ||
    !APPROVAL_STATUSES.has(value.status) ||
    !isSafeIntegerAtLeast(value.revision, 1) ||
    !isSafeIntegerAtLeast(value.uses_consumed, 0)
  ) {
    return false;
  }
  return (
    isIdentifier(value.binding.binding_ref) &&
    typeof value.binding.tool_id === "string" &&
    typeof value.binding.tool_version === "string" &&
    typeof value.binding.canonical_args_digest === "string" &&
    SHA256_HEX_PATTERN.test(value.binding.canonical_args_digest) &&
    isIdentifier(value.binding.target_resource_id) &&
    isIdentifier(value.binding.acting_principal_id) &&
    isRecord(value.binding.disclosure_audience) &&
    isRecord(value.binding.destination) &&
    isSafeIntegerAtLeast(value.binding.policy_revision, 0) &&
    value.binding.max_uses === 1 &&
    typeof value.binding.expires_at === "string" &&
    isUtcTimestamp(value.binding.expires_at)
  );
}

function isSafeBotSummary(value: unknown): value is BotSummary {
  if (!isRecord(value)) {
    return false;
  }
  return (
    isIdentifier(value.bot_id) &&
    isIdentifier(value.principal_id) &&
    (value.status === "active" || value.status === "disabled") &&
    isSafeIntegerAtLeast(value.current_version, 1) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    isRecord(value.definition) &&
    typeof value.definition.display_name === "string" &&
    Array.isArray(value.definition.declared_capabilities)
  );
}

function isSafeRuntimeBotRun(value: unknown): value is RuntimeBotRun {
  if (!isRecord(value)) {
    return false;
  }
  return (
    isIdentifier(value.run_id) &&
    isIdentifier(value.turn_id) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.bot_id) &&
    isSafeIntegerAtLeast(value.bot_version, 1) &&
    typeof value.status === "string" &&
    BOT_RUN_STATUSES.has(value.status) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    isSafeIntegerAtLeast(value.execution_generation, 1)
  );
}

function mergeByIdMonotonic<T>(
  current: readonly T[],
  incoming: T,
  getId: (item: T) => string,
  getRevision: (item: T) => number,
): readonly T[] {
  const id = getId(incoming);
  const index = current.findIndex((item) => getId(item) === id);
  if (index < 0) {
    return [incoming, ...current];
  }
  const existing = current[index];
  if (existing && getRevision(incoming) < getRevision(existing)) {
    return current;
  }
  const next = [...current];
  next[index] = incoming;
  return next;
}

function mergeListMonotonic<T>(
  current: readonly T[],
  incoming: readonly T[],
  getId: (item: T) => string,
  getRevision: (item: T) => number,
): readonly T[] {
  const byId = new Map<string, T>();
  for (const item of current) {
    byId.set(getId(item), item);
  }
  const result: T[] = [];
  const seen = new Set<string>();
  for (const item of incoming) {
    const id = getId(item);
    if (seen.has(id)) {
      continue;
    }
    seen.add(id);
    const existing = byId.get(id);
    if (existing && getRevision(item) < getRevision(existing)) {
      result.push(existing);
    } else {
      result.push(item);
    }
  }
  return result;
}

function createPlaceholderReceiptFromEvent(
  event: RuntimeSseEnvelope<"toolcall.status", RuntimeToolCallStatusEventPayload>,
): ToolCallReceipt {
  const { payload } = event;
  return {
    tool_call_id: payload.tool_call_id,
    run_id: payload.run_id,
    turn_id: payload.turn_id,
    room_id: event.room_id,
    bot_id: payload.bot_id,
    bot_version: 1,
    tool_id: payload.tool_id,
    tool_version: payload.tool_version,
    status: payload.status,
    revision: payload.revision,
    execution_generation: payload.execution_generation,
    execution_mode: payload.execution_mode,
    canonical_args_digest: "0".repeat(64),
    safe_input_summary: payload.safe_input_summary ?? "Tool invocation in progress.",
    outcome_summary: payload.outcome_summary ?? null,
    approval_id: payload.approval_id ?? null,
    approval_status: payload.status === "awaiting_approval" ? "pending" : null,
    evidence_ids: payload.evidence_ids ? Array.from(new Set(payload.evidence_ids)) : [],
    isolation: {
      backend: payload.execution_mode === "synthetic" ? "synthetic" : "docker",
      network_egress: "none",
      read_only_root_fs: true,
      limit_exceeded: null,
      vault_ref: null,
    },
    cost: {
      tokens_used: 0,
      duration_ms: 0,
      estimated_cost_micros: 0,
      currency: "USD",
      quota_bucket: null,
    },
    post_revocation_redacted: false,
    warnings: [],
    requested_at: event.occurred_at,
    started_at: payload.status === "running" ? event.occurred_at : null,
    completed_at:
      payload.status === "completed" ||
      payload.status === "denied" ||
      payload.status === "failed" ||
      payload.status === "cancelled" ||
      payload.status === "timed_out"
        ? event.occurred_at
        : null,
  };
}

const RESOLVED_APPROVAL_STATUSES: ReadonlySet<string> = new Set([
  "approved",
  "denied",
  "cancelled",
  "expired",
  "consumed",
]);

function isOptionalIdentifierOrNull(value: unknown): boolean {
  return value === undefined || value === null || isIdentifier(value);
}

function isValidRuntimeEventPayload(eventName: string, payload: Record<string, unknown>): boolean {
  if (eventName === "botrun.status") {
    return (
      isIdentifier(payload.run_id) &&
      isIdentifier(payload.turn_id) &&
      isIdentifier(payload.bot_id) &&
      isSafeIntegerAtLeast(payload.bot_version, 1) &&
      typeof payload.status === "string" &&
      BOT_RUN_STATUSES.has(payload.status) &&
      isSafeIntegerAtLeast(payload.revision, 1) &&
      isSafeIntegerAtLeast(payload.execution_generation, 1) &&
      (payload.execution_mode === "synthetic" || payload.execution_mode === "live") &&
      (payload.has_uncertain_external_effect === undefined ||
        typeof payload.has_uncertain_external_effect === "boolean") &&
      isOptionalIdentifierOrNull(payload.contribution_id) &&
      (payload.failure_code === undefined ||
        payload.failure_code === null ||
        typeof payload.failure_code === "string")
    );
  }
  if (eventName === "toolcall.status") {
    return (
      isIdentifier(payload.tool_call_id) &&
      isIdentifier(payload.run_id) &&
      isIdentifier(payload.turn_id) &&
      isIdentifier(payload.bot_id) &&
      typeof payload.tool_id === "string" &&
      RUNTIME_SLUG_PATTERN.test(payload.tool_id) &&
      typeof payload.tool_version === "string" &&
      payload.tool_version.length > 0 &&
      typeof payload.status === "string" &&
      TOOL_CALL_STATUSES.has(payload.status) &&
      isSafeIntegerAtLeast(payload.revision, 1) &&
      isSafeIntegerAtLeast(payload.execution_generation, 1) &&
      (payload.execution_mode === "synthetic" || payload.execution_mode === "live") &&
      isOptionalIdentifierOrNull(payload.approval_id) &&
      (payload.evidence_ids === undefined ||
        (Array.isArray(payload.evidence_ids) && payload.evidence_ids.every(isIdentifier))) &&
      (payload.safe_input_summary === undefined ||
        typeof payload.safe_input_summary === "string") &&
      (payload.outcome_summary === undefined ||
        payload.outcome_summary === null ||
        typeof payload.outcome_summary === "string")
    );
  }
  if (eventName === "approval.requested") {
    return (
      isIdentifier(payload.approval_id) &&
      isIdentifier(payload.run_id) &&
      isIdentifier(payload.tool_call_id) &&
      isIdentifier(payload.requester_bot_id) &&
      isIdentifier(payload.owner_principal_id) &&
      typeof payload.tool_id === "string" &&
      RUNTIME_SLUG_PATTERN.test(payload.tool_id) &&
      typeof payload.tool_version === "string" &&
      payload.tool_version.length > 0 &&
      typeof payload.canonical_args_digest === "string" &&
      SHA256_HEX_PATTERN.test(payload.canonical_args_digest) &&
      isIdentifier(payload.target_resource_id) &&
      (payload.disclosure_audience_kind === "private_owner" ||
        payload.disclosure_audience_kind === "room") &&
      (payload.destination_kind === "local" ||
        payload.destination_kind === "external" ||
        payload.destination_kind === "paid_api") &&
      isSafeIntegerAtLeast(payload.policy_revision, 0) &&
      payload.max_uses === 1 &&
      typeof payload.expires_at === "string" &&
      isUtcTimestamp(payload.expires_at) &&
      isSafeIntegerAtLeast(payload.revision, 1) &&
      (payload.purpose === undefined || typeof payload.purpose === "string")
    );
  }
  if (eventName === "approval.resolved") {
    return (
      isIdentifier(payload.approval_id) &&
      isIdentifier(payload.run_id) &&
      isIdentifier(payload.tool_call_id) &&
      typeof payload.status === "string" &&
      RESOLVED_APPROVAL_STATUSES.has(payload.status) &&
      isSafeIntegerAtLeast(payload.revision, 1) &&
      isSafeIntegerAtLeast(payload.policy_revision, 0) &&
      isSafeIntegerAtLeast(payload.uses_consumed, 0) &&
      payload.uses_consumed <= 1 &&
      isOptionalIdentifierOrNull(payload.authorizer_principal_id) &&
      (payload.decision === undefined ||
        payload.decision === null ||
        payload.decision === "approve" ||
        payload.decision === "deny") &&
      (payload.resolved_at === undefined ||
        (typeof payload.resolved_at === "string" && isUtcTimestamp(payload.resolved_at)))
    );
  }
  return false;
}

function parseRuntimeSseEventFrame(
  expectedRoomId: Identifier,
  eventName: string,
  idField: string | null,
  data: string,
): RuntimeSseEvent | null {
  // General rooms share one durable stream. Check the envelope before
  // leaving other subscribers' notifications to their owning surface.
  const parsed = parseDurableEventEnvelope(expectedRoomId, eventName, idField, data);
  if (NON_RUNTIME_ROOM_EVENT_TYPES.has(eventName)) {
    return null;
  }
  if (
    (eventName !== "botrun.status" &&
      eventName !== "toolcall.status" &&
      eventName !== "approval.requested" &&
      eventName !== "approval.resolved") ||
    !isValidRuntimeEventPayload(eventName, parsed.payload)
  ) {
    throw new ApiPayloadError();
  }
  return parsed as unknown as RuntimeSseEvent;
}

function createFetchRuntimeStreamTransport(
  baseUrl: string,
  fetchImpl: FetchImplementation,
  maxFrameBytes: number = MAX_SSE_FRAME_BYTES,
): RuntimeStreamTransport {
  if (!Number.isSafeInteger(maxFrameBytes) || maxFrameBytes <= 0) {
    throw new RangeError("Invalid maxFrameBytes bound");
  }
  return {
    subscribe(roomId, handlers, options) {
      return subscribeBoundedSseStream(
        roomId,
        {
          onOpen: handlers.onOpen,
          onFrame(rawFrame, closeStream) {
            if (rawFrame.event === "heartbeat") {
              parseHeartbeatFrame(roomId, rawFrame.id, rawFrame.data);
              handlers.onHeartbeat?.();
              return false;
            }
            if (rawFrame.event === "reset") {
              const parsedReset = parseResetFrame(roomId, rawFrame.id, rawFrame.data);
              closeStream();
              handlers.onReset?.(parsedReset.reset.reason);
              return true;
            }
            const parsed = parseRuntimeSseEventFrame(
              roomId,
              rawFrame.event,
              rawFrame.id,
              rawFrame.data,
            );
            if (parsed) handlers.onEvent(parsed);
            return false;
          },
          onClose: handlers.onClose,
          onError: handlers.onError,
        },
        {
          baseUrl,
          fetchImplementation: fetchImpl,
          maxFrameBytes,
          lastEventId: options?.lastEventId,
        },
      );
    },
  };
}

export function useRuntimeControls(
  options: UseRuntimeControlsOptions,
): UseRuntimeControlsResult {
  const {
    roomId,
    baseUrl,
    fetchImplementation,
    streamTransport,
    autoLoad = true,
    autoConnectStream = false,
    reconnectDelaysMs = DEFAULT_RECONNECT_DELAYS_MS,
    pollingIntervalMs = DEFAULT_POLLING_INTERVAL_MS,
    maxFrameBytes = MAX_SSE_FRAME_BYTES,
    maxJitterRatio = DEFAULT_MAX_JITTER_RATIO,
    random = Math.random,
    onAuthorizationLost,
    initialBots = [],
    initialRuns = [],
    initialReceipts = [],
    initialApprovals = [],
  } = options;

  const normalizedBaseUrl = useMemo(() => normalizeBaseUrl(baseUrl), [baseUrl]);
  const resolvedFetch = useCallback<FetchImplementation>(
    (input, init) => {
      const impl = fetchImplementation ?? globalThis.fetch.bind(globalThis);
      return impl(input, init);
    },
    [fetchImplementation],
  );

  const [bots, setBots] = useState<readonly BotSummary[]>(() => [...initialBots]);
  const [runs, setRuns] = useState<readonly RuntimeBotRun[]>(() =>
    roomId ? initialRuns.filter((run) => run.room_id === roomId) : [],
  );
  const [receipts, setReceipts] = useState<readonly ToolCallReceipt[]>(() =>
    roomId
      ? initialReceipts.filter((receipt) => receipt.room_id === roomId).map(sanitizeReceipt)
      : [],
  );
  const [approvals, setApprovals] = useState<readonly ApprovalRequestSummary[]>(() =>
    roomId ? initialApprovals.filter((approval) => approval.room_id === roomId) : [],
  );
  const [streamStatus, setStreamStatus] = useState<RuntimeStreamStatus>(
    roomId && autoConnectStream ? "connecting" : "idle",
  );
  const [loading, setLoading] = useState<boolean>(false);
  const [refreshing, setRefreshing] = useState<boolean>(false);
  const [busyApprovalIds, setBusyApprovalIds] = useState<ReadonlySet<string>>(() => new Set());
  const [busyRunIds, setBusyRunIds] = useState<ReadonlySet<string>>(() => new Set());
  const [error, setError] = useState<RuntimeSurfaceError | null>(null);
  const [conflictByApprovalId, setConflictByApprovalId] = useState<
    Readonly<Record<string, RuntimeConflictNotice>>
  >({});
  const [conflictByRunId, setConflictByRunId] = useState<
    Readonly<Record<string, RuntimeConflictNotice>>
  >({});
  const [lastCancelResult, setLastCancelResult] = useState<BotRunCancelResult | null>(null);
  const [announcement, setAnnouncement] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const activeRoomRef = useRef<Identifier | null>(roomId);
  const loadAbortRef = useRef<AbortController | null>(null);
  const stateEpochRef = useRef(0);
  const seenEventIdsRef = useRef<Set<string>>(new Set());
  const lastRoomSeqRef = useRef<number | null>(null);
  const prevRoomIdRef = useRef<Identifier | null>(roomId);
  const hasLoadedRef = useRef<boolean>(false);
  const stopActiveStreamRef = useRef<(() => void) | null>(null);
  const onAuthorizationLostRef = useRef(onAuthorizationLost);
  onAuthorizationLostRef.current = onAuthorizationLost;
  const randomRef = useRef(random);
  randomRef.current = random;

  if (!Number.isSafeInteger(maxFrameBytes) || maxFrameBytes <= 0) {
    throw new RangeError("Invalid maxFrameBytes bound");
  }

  const reconnectDelaysKey = reconnectDelaysMs.join(",");
  const effectivePollingIntervalMs =
    pollingIntervalMs !== null && Number.isFinite(pollingIntervalMs) && pollingIntervalMs > 0
      ? pollingIntervalMs
      : null;
  const effectiveMaxJitterRatio =
    Number.isFinite(maxJitterRatio) && maxJitterRatio >= 0 ? maxJitterRatio : DEFAULT_MAX_JITTER_RATIO;

  const clearRuntimeState = useCallback(() => {
    stateEpochRef.current += 1;
    loadAbortRef.current?.abort();
    loadAbortRef.current = null;
    seenEventIdsRef.current.clear();
    lastRoomSeqRef.current = null;
    hasLoadedRef.current = false;
    setBots([]);
    setRuns([]);
    setReceipts([]);
    setApprovals([]);
    setBusyApprovalIds(new Set());
    setBusyRunIds(new Set());
    setConflictByApprovalId({});
    setConflictByRunId({});
    setLastCancelResult(null);
    setAnnouncement(null);
  }, []);

  const handleAuthLoss = useCallback(
    (reason: RuntimeAuthorizationLossReason, surfaceError: RuntimeSurfaceError) => {
      stopActiveStreamRef.current?.();
      clearRuntimeState();
      setStreamStatus("unauthorized");
      setError(surfaceError);
      setLoading(false);
      setRefreshing(false);
      onAuthorizationLostRef.current?.(reason);
    },
    [clearRuntimeState],
  );

  const handleRequestError = useCallback(
    (err: unknown): boolean => {
      const authReason = authLossReasonFromError(err);
      if (authReason !== null) {
        handleAuthLoss(authReason, toSurfaceError(err));
        return true;
      }
      setError(toSurfaceError(err));
      return false;
    },
    [handleAuthLoss],
  );

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      stopActiveStreamRef.current?.();
      loadAbortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    activeRoomRef.current = roomId;
    if (prevRoomIdRef.current !== roomId) {
      prevRoomIdRef.current = roomId;
      stopActiveStreamRef.current?.();
      clearRuntimeState();
      setError(null);
    }
  }, [roomId, clearRuntimeState]);

  const requestJson = useCallback(
    async <T,>(
      path: string,
      init: RequestInit,
      validate: (value: unknown) => value is T,
    ): Promise<T> => {
      const response = await resolvedFetch(`${normalizedBaseUrl}${path}`, {
        credentials: "same-origin",
        cache: "no-store",
        ...init,
        headers: {
          Accept: "application/json",
          ...(init.body !== undefined ? { "Content-Type": "application/json" } : {}),
          ...(init.headers ?? {}),
        },
      });
      if (!response.ok) {
        return parseErrorResponse(response);
      }
      const rawText = await readBoundedText(response, MAX_RUNTIME_PAYLOAD_BYTES);
      const parsed = parseBoundedJsonText(rawText, MAX_RUNTIME_PAYLOAD_BYTES);
      if (!validate(parsed)) {
        throw new ApiPayloadError();
      }
      return parsed;
    },
    [normalizedBaseUrl, resolvedFetch],
  );

  const fetchToolCall = useCallback(
    async (targetRoomId: Identifier, toolCallId: Identifier, signal?: AbortSignal) => {
      const receipt = await requestJson<ToolCallReceipt>(
        `/rooms/${encodeURIComponent(targetRoomId)}/tool-calls/${encodeURIComponent(toolCallId)}`,
        { method: "GET", signal },
        isSafeReceipt,
      );
      return sanitizeReceipt(receipt);
    },
    [requestJson],
  );

  const refreshToolCall = useCallback(
    async (toolCallId: Identifier): Promise<ToolCallReceipt | null> => {
      const targetRoomId = activeRoomRef.current;
      if (!targetRoomId) {
        return null;
      }
      const stateEpoch = stateEpochRef.current;
      try {
        const receipt = await fetchToolCall(targetRoomId, toolCallId);
        if (
          !mountedRef.current ||
          activeRoomRef.current !== targetRoomId ||
          stateEpochRef.current !== stateEpoch
        ) {
          return null;
        }
        setReceipts((current) =>
          mergeByIdMonotonic(
            current,
            receipt,
            (item) => item.tool_call_id,
            (item) => item.revision,
          ),
        );
        return receipt;
      } catch (err) {
        if (
          !isAbortError(err) &&
          mountedRef.current &&
          activeRoomRef.current === targetRoomId &&
          stateEpochRef.current === stateEpoch
        ) {
          handleRequestError(err);
        }
        return null;
      }
    },
    [fetchToolCall, handleRequestError],
  );

  const refreshApprovals = useCallback(async (): Promise<void> => {
    const targetRoomId = activeRoomRef.current;
    if (!targetRoomId) {
      return;
    }
    const stateEpoch = stateEpochRef.current;
    try {
      const list = await requestJson<ApprovalList>(
        `/me/approvals?room_id=${encodeURIComponent(targetRoomId)}`,
        { method: "GET" },
        (value): value is ApprovalList =>
          isRecord(value) &&
          isIdentifier(value.principal_id) &&
          Array.isArray(value.items) &&
          value.items.every(isSafeApproval),
      );
      if (
        !mountedRef.current ||
        activeRoomRef.current !== targetRoomId ||
        stateEpochRef.current !== stateEpoch
      ) {
        return;
      }
      setApprovals((current) =>
        mergeListMonotonic(
          current,
          list.items,
          (item) => item.approval_id,
          (item) => item.revision,
        ),
      );
      setConflictByApprovalId({});
      setError(null);
    } catch (err) {
      if (
        !isAbortError(err) &&
        mountedRef.current &&
        activeRoomRef.current === targetRoomId &&
        stateEpochRef.current === stateEpoch
      ) {
        handleRequestError(err);
      }
    }
  }, [requestJson, handleRequestError]);

  const loadRunDetail = useCallback(
    async (runId: Identifier): Promise<RuntimeBotRunDetail | null> => {
      const targetRoomId = activeRoomRef.current;
      if (!targetRoomId) {
        return null;
      }
      const stateEpoch = stateEpochRef.current;
      try {
        const detail = await requestJson<RuntimeBotRunDetail>(
          `/rooms/${encodeURIComponent(targetRoomId)}/runs/${encodeURIComponent(runId)}`,
          { method: "GET" },
          (value): value is RuntimeBotRunDetail =>
            isRecord(value) &&
            isSafeRuntimeBotRun(value.run) &&
            Array.isArray(value.tool_receipts) &&
            value.tool_receipts.every(isSafeReceipt) &&
            Array.isArray(value.approvals) &&
            value.approvals.every(isSafeApproval),
        );
        if (
          !mountedRef.current ||
          activeRoomRef.current !== targetRoomId ||
          stateEpochRef.current !== stateEpoch
        ) {
          return null;
        }
        setRuns((current) =>
          mergeByIdMonotonic(
            current,
            detail.run,
            (item) => item.run_id,
            (item) => item.revision,
          ),
        );
        const sanitizedReceipts = detail.tool_receipts.map(sanitizeReceipt);
        setReceipts((current) => {
          let next = current;
          for (const receipt of sanitizedReceipts) {
            next = mergeByIdMonotonic(
              next,
              receipt,
              (item) => item.tool_call_id,
              (item) => item.revision,
            );
          }
          return next;
        });
        setApprovals((current) => {
          let next = current;
          for (const approval of detail.approvals) {
            next = mergeByIdMonotonic(
              next,
              approval,
              (item) => item.approval_id,
              (item) => item.revision,
            );
          }
          return next;
        });
        return { ...detail, tool_receipts: sanitizedReceipts };
      } catch (err) {
        if (
          !isAbortError(err) &&
          mountedRef.current &&
          activeRoomRef.current === targetRoomId &&
          stateEpochRef.current === stateEpoch
        ) {
          handleRequestError(err);
        }
        return null;
      }
    },
    [requestJson, handleRequestError],
  );

  const refreshInternal = useCallback(async (): Promise<"ok" | "auth_lost" | "error" | "aborted"> => {
    const targetRoomId = activeRoomRef.current;
    if (!targetRoomId) {
      return "aborted";
    }
    const stateEpoch = stateEpochRef.current;
    loadAbortRef.current?.abort();
    const controller = new AbortController();
    loadAbortRef.current = controller;

    setRefreshing(true);
    if (!hasLoadedRef.current) {
      setLoading(true);
    }

    try {
      const [botList, runList, approvalList] = await Promise.all([
        requestJson<BotList>(
          `/bots?room_id=${encodeURIComponent(targetRoomId)}`,
          { method: "GET", signal: controller.signal },
          (value): value is BotList =>
            isRecord(value) && Array.isArray(value.items) && value.items.every(isSafeBotSummary),
        ),
        requestJson<RuntimeBotRunList>(
          `/rooms/${encodeURIComponent(targetRoomId)}/runs`,
          { method: "GET", signal: controller.signal },
          (value): value is RuntimeBotRunList =>
            isRecord(value) &&
            isIdentifier(value.room_id) &&
            Array.isArray(value.items) &&
            value.items.every(isSafeRuntimeBotRun),
        ),
        requestJson<ApprovalList>(
          `/me/approvals?room_id=${encodeURIComponent(targetRoomId)}`,
          { method: "GET", signal: controller.signal },
          (value): value is ApprovalList =>
            isRecord(value) &&
            isIdentifier(value.principal_id) &&
            Array.isArray(value.items) &&
            value.items.every(isSafeApproval),
        ),
      ]);

      if (
        !mountedRef.current ||
        activeRoomRef.current !== targetRoomId ||
        loadAbortRef.current !== controller ||
        stateEpochRef.current !== stateEpoch
      ) {
        return "aborted";
      }

      if (
        isRecord(runList.watermark) &&
        isSafeIntegerAtLeast(runList.watermark.event_seq, 0) &&
        (lastRoomSeqRef.current === null || runList.watermark.event_seq > lastRoomSeqRef.current)
      ) {
        lastRoomSeqRef.current = runList.watermark.event_seq;
      }

      setBots((current) =>
        mergeListMonotonic(
          current,
          botList.items,
          (item) => item.bot_id,
          (item) => item.revision,
        ),
      );
      setRuns((current) =>
        mergeListMonotonic(
          current,
          runList.items,
          (item) => item.run_id,
          (item) => item.revision,
        ),
      );
      setApprovals((current) =>
        mergeListMonotonic(
          current,
          approvalList.items,
          (item) => item.approval_id,
          (item) => item.revision,
        ),
      );
      hasLoadedRef.current = true;
      setConflictByApprovalId({});
      setConflictByRunId({});
      setError(null);
      return "ok";
    } catch (err) {
      if (
        isAbortError(err) ||
        !mountedRef.current ||
        activeRoomRef.current !== targetRoomId ||
        loadAbortRef.current !== controller ||
        stateEpochRef.current !== stateEpoch
      ) {
        return "aborted";
      }
      if (handleRequestError(err)) {
        return "auth_lost";
      }
      return "error";
    } finally {
      if (
        mountedRef.current &&
        activeRoomRef.current === targetRoomId &&
        loadAbortRef.current === controller &&
        stateEpochRef.current === stateEpoch
      ) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [requestJson, handleRequestError]);

  const refresh = useCallback(async (): Promise<void> => {
    await refreshInternal();
  }, [refreshInternal]);

  useEffect(() => {
    if (autoLoad && roomId) {
      void refresh();
    }
  }, [autoLoad, roomId, refresh]);

  const decideApproval = useCallback(
    async (
      approvalId: Identifier,
      request: DecideApprovalInput,
    ): Promise<ApprovalDecisionResult | null> => {
      const targetRoomId = activeRoomRef.current;
      if (!targetRoomId) {
        return null;
      }
      const stateEpoch = stateEpochRef.current;
      setBusyApprovalIds((current) => new Set(current).add(approvalId));
      setError(null);

      const payload: ApprovalDecisionRequest = {
        decision: request.decision,
        expected_policy_revision: request.expected_policy_revision,
        expected_canonical_args_digest: request.expected_canonical_args_digest,
        note: request.note ?? null,
        idempotency_key: request.idempotency_key ?? createIdempotencyKey("apr_dec"),
      };

      try {
        const result = await requestJson<ApprovalDecisionResult>(
          `/me/approvals/${encodeURIComponent(approvalId)}/decision`,
          {
            method: "POST",
            body: JSON.stringify(payload),
          },
          (value): value is ApprovalDecisionResult =>
            isRecord(value) &&
            isSafeApproval(value.approval) &&
            typeof value.idempotent_replay === "boolean",
        );

        if (
          !mountedRef.current ||
          activeRoomRef.current !== targetRoomId ||
          stateEpochRef.current !== stateEpoch
        ) {
          return null;
        }

        setApprovals((current) =>
          mergeByIdMonotonic(
            current,
            result.approval,
            (item) => item.approval_id,
            (item) => item.revision,
          ),
        );
        setReceipts((current) =>
          current.map((receipt) =>
            receipt.tool_call_id === result.approval.tool_call_id
              ? {
                  ...receipt,
                  approval_id: result.approval.approval_id,
                  approval_status: result.approval.status,
                }
              : receipt,
          ),
        );
        setConflictByApprovalId((current) => {
          if (!(approvalId in current)) {
            return current;
          }
          const next = { ...current };
          delete next[approvalId];
          return next;
        });
        setAnnouncement(
          request.decision === "approve"
            ? `Approved single-use tool request ${approvalId}.`
            : `Denied tool request ${approvalId}.`,
        );
        return result;
      } catch (err) {
        if (
          !isAbortError(err) &&
          mountedRef.current &&
          activeRoomRef.current === targetRoomId &&
          stateEpochRef.current === stateEpoch
        ) {
          if (err instanceof RuntimeConflictError) {
            const detail = describeApprovalConflict(err.code, err.detail);
            setConflictByApprovalId((current) => ({
              ...current,
              [approvalId]: {
                code: err.code,
                detail,
                requiresRefresh: true,
              },
            }));
            setAnnouncement(detail);
          } else {
            handleRequestError(err);
          }
        }
        return null;
      } finally {
        if (
          mountedRef.current &&
          activeRoomRef.current === targetRoomId &&
          stateEpochRef.current === stateEpoch
        ) {
          setBusyApprovalIds((current) => {
            const next = new Set(current);
            next.delete(approvalId);
            return next;
          });
        }
      }
    },
    [requestJson, handleRequestError],
  );

  const cancelRun = useCallback(
    async (
      runId: Identifier,
      request: CancelRunInput = {},
    ): Promise<BotRunCancelResult | null> => {
      const targetRoomId = activeRoomRef.current;
      if (!targetRoomId) {
        return null;
      }
      const stateEpoch = stateEpochRef.current;
      setBusyRunIds((current) => new Set(current).add(runId));
      setAnnouncement(null);
      setError(null);

      // Capture the clicked task's position before live updates change the list.
      const target = runs.find(run => run.run_id === runId && run.room_id === targetRoomId);
      const botName = bots.find(bot => bot.bot_id === target?.bot_id)?.definition.display_name;
      const tasks = target ? cancellableBotTasks(runs, target.bot_id) : [];
      const index = tasks.findIndex(task => task.run_id === runId);
      const taskLabel = tasks.length > 1 && index >= 0 ? `, task ${index + 1}` : "";

      const payload: RoomCancelRequest = {
        reason: request.reason ?? "Cancelled by room participant",
        ...(request.expected_revision !== undefined
          ? { expected_revision: request.expected_revision }
          : {}),
        idempotency_key: request.idempotency_key ?? createIdempotencyKey("run_cnl"),
      };

      try {
        const result = await requestJson<BotRunCancelResult>(
          `/rooms/${encodeURIComponent(targetRoomId)}/runs/${encodeURIComponent(runId)}/cancel`,
          {
            method: "POST",
            body: JSON.stringify(payload),
          },
          (value): value is BotRunCancelResult =>
            isRecord(value) &&
            isRecord(value.turn) &&
            Array.isArray(value.cancelled_run_ids) &&
            Array.isArray(value.unaffected_run_ids) &&
            isSafeIntegerAtLeast(value.invalidated_generation, 1) &&
            isSafeIntegerAtLeast(value.room_revision, 1),
        );

        if (
          !mountedRef.current ||
          activeRoomRef.current !== targetRoomId ||
          stateEpochRef.current !== stateEpoch
        ) {
          return null;
        }

        const cancelledSet = new Set(result.cancelled_run_ids);
        setRuns((current) =>
          current.map((run) =>
            cancelledSet.has(run.run_id)
              ? {
                  ...run,
                  status: "cancelled",
                  completion_outcome: "cancelled",
                  revision: run.revision + 1,
                }
              : run,
          ),
        );
        setConflictByRunId((current) => {
          if (!(runId in current)) {
            return current;
          }
          const next = { ...current };
          delete next[runId];
          return next;
        });
        setLastCancelResult(result);
        const stopped = result.cancelled_run_ids.length;
        const resultText = `${stopped} ${stopped === 1 ? "task" : "tasks"} stopped.`;
        setAnnouncement(botName ? `${botName}${taskLabel}. ${resultText}` : resultText);
        return result;
      } catch (err) {
        if (
          !isAbortError(err) &&
          mountedRef.current &&
          activeRoomRef.current === targetRoomId &&
          stateEpochRef.current === stateEpoch
        ) {
          if (err instanceof RuntimeConflictError) {
            const detail = describeRunCancelConflict(err.code, err.detail);
            setConflictByRunId((current) => ({
              ...current,
              [runId]: {
                code: err.code,
                detail,
                requiresRefresh: true,
              },
            }));
            setAnnouncement(detail);
          } else {
            handleRequestError(err);
          }
        }
        return null;
      } finally {
        if (
          mountedRef.current &&
          activeRoomRef.current === targetRoomId &&
          stateEpochRef.current === stateEpoch
        ) {
          setBusyRunIds((current) => {
            const next = new Set(current);
            next.delete(runId);
            return next;
          });
        }
      }
    },
    [requestJson, handleRequestError, runs, bots],
  );

  const applyRuntimeEvent = useCallback(
    (event: RuntimeSseEvent): void => {
      const targetRoomId = activeRoomRef.current;
      if (!targetRoomId || event.room_id !== targetRoomId) {
        return;
      }
      if (seenEventIdsRef.current.has(event.event_id)) {
        return;
      }
      seenEventIdsRef.current.add(event.event_id);
      if (lastRoomSeqRef.current === null || event.room_seq > lastRoomSeqRef.current) {
        lastRoomSeqRef.current = event.room_seq;
      }

      if (event.event_type === "toolcall.status") {
        const { payload } = event;
        setReceipts((current) => {
          const existingIndex = current.findIndex(
            (item) => item.tool_call_id === payload.tool_call_id,
          );
          if (existingIndex < 0) {
            return [createPlaceholderReceiptFromEvent(event), ...current];
          }
          const existing = current[existingIndex];
          if (!existing || payload.revision < existing.revision) {
            return current;
          }
          const updated: ToolCallReceipt = {
            ...existing,
            status: payload.status,
            revision: payload.revision,
            execution_generation: payload.execution_generation,
            execution_mode: payload.execution_mode,
            approval_id: payload.approval_id !== undefined ? payload.approval_id : existing.approval_id,
            evidence_ids: payload.evidence_ids
              ? Array.from(new Set([...existing.evidence_ids, ...payload.evidence_ids]))
              : existing.evidence_ids,
            safe_input_summary: payload.safe_input_summary ?? existing.safe_input_summary,
            outcome_summary:
              payload.outcome_summary !== undefined
                ? payload.outcome_summary
                : existing.outcome_summary,
            started_at:
              existing.started_at ?? (payload.status === "running" ? event.occurred_at : null),
            completed_at:
              existing.completed_at ??
              (payload.status === "completed" ||
              payload.status === "denied" ||
              payload.status === "failed" ||
              payload.status === "cancelled" ||
              payload.status === "timed_out"
                ? event.occurred_at
                : null),
          };
          const next = [...current];
          next[existingIndex] = sanitizeReceipt(updated);
          return next;
        });
        return;
      }

      if (event.event_type === "botrun.status") {
        const { payload } = event;
        setRuns((current) => {
          const existingIndex = current.findIndex((item) => item.run_id === payload.run_id);
          if (existingIndex < 0) {
            return current;
          }
          const existing = current[existingIndex];
          if (!existing || payload.revision < existing.revision) {
            return current;
          }
          const next = [...current];
          next[existingIndex] = {
            ...existing,
            status: payload.status,
            revision: payload.revision,
            execution_generation: payload.execution_generation,
            execution_mode: payload.execution_mode,
            has_uncertain_external_effect:
              payload.has_uncertain_external_effect ?? existing.has_uncertain_external_effect,
            contribution_id:
              payload.contribution_id !== undefined
                ? payload.contribution_id
                : existing.contribution_id,
            failure_code:
              payload.failure_code !== undefined ? payload.failure_code : existing.failure_code,
            updated_at: event.occurred_at,
          };
          return next;
        });
        return;
      }

      if (event.event_type === "approval.requested") {
        const { payload } = event;
        setApprovals((current) => {
          const existingIndex = current.findIndex(
            (item) => item.approval_id === payload.approval_id,
          );
          if (existingIndex >= 0) {
            const existing = current[existingIndex];
            if (existing && payload.revision <= existing.revision) {
              return current;
            }
          }
          const incoming: ApprovalRequestSummary = {
            approval_id: payload.approval_id,
            room_id: event.room_id,
            turn_id: event.entity_id,
            run_id: payload.run_id,
            tool_call_id: payload.tool_call_id,
            requester_bot_id: payload.requester_bot_id,
            requester_bot_version: 1,
            requester_display_name: payload.requester_bot_id,
            owner_principal_id: payload.owner_principal_id,
            purpose: payload.purpose ?? "Tool invocation approval requested",
            action_summary: `${payload.tool_id} (${payload.tool_version})`,
            affected_resource_summary: payload.target_resource_id,
            safe_input_summary: `Arguments digest ${payload.canonical_args_digest.slice(0, 12)}…`,
            binding: {
              binding_ref: `bnd_${payload.approval_id}`,
              tool_id: payload.tool_id,
              tool_version: payload.tool_version,
              canonical_args_digest: payload.canonical_args_digest,
              target_resource_id: payload.target_resource_id,
              acting_principal_id: payload.owner_principal_id,
              disclosure_audience: {
                kind: payload.disclosure_audience_kind,
                principal_id:
                  payload.disclosure_audience_kind === "private_owner"
                    ? payload.owner_principal_id
                    : null,
                room_id: payload.disclosure_audience_kind === "room" ? event.room_id : null,
              },
              destination: {
                kind: payload.destination_kind,
              },
              policy_revision: payload.policy_revision,
              max_uses: 1,
              expires_at: payload.expires_at,
            },
            status: "pending",
            revision: payload.revision,
            uses_consumed: 0,
            created_at: event.occurred_at,
            updated_at: event.occurred_at,
          };
          return mergeByIdMonotonic(
            current,
            incoming,
            (item) => item.approval_id,
            (item) => item.revision,
          );
        });
        return;
      }

      if (event.event_type === "approval.resolved") {
        const { payload } = event;
        setApprovals((current) => {
          const existingIndex = current.findIndex(
            (item) => item.approval_id === payload.approval_id,
          );
          if (existingIndex < 0) {
            return current;
          }
          const existing = current[existingIndex];
          if (!existing || payload.revision < existing.revision) {
            return current;
          }
          const next = [...current];
          next[existingIndex] = {
            ...existing,
            status: payload.status,
            revision: payload.revision,
            uses_consumed: payload.uses_consumed,
            decision:
              payload.decision && payload.authorizer_principal_id
                ? {
                    authorizer_principal_id: payload.authorizer_principal_id,
                    decision: payload.decision,
                    policy_revision: payload.policy_revision,
                    decided_at: payload.resolved_at ?? event.occurred_at,
                  }
                : existing.decision,
            updated_at: payload.resolved_at ?? event.occurred_at,
          };
          return next;
        });
        setReceipts((current) =>
          current.map((receipt) =>
            receipt.tool_call_id === payload.tool_call_id
              ? {
                  ...receipt,
                  approval_id: payload.approval_id,
                  approval_status: payload.status,
                }
              : receipt,
          ),
        );
      }
    },
    [],
  );

  useEffect(() => {
    if (!roomId || !autoConnectStream) {
      setStreamStatus("idle");
      return;
    }

    const activeRoomId = roomId;
    const normalizedReconnectDelays =
      reconnectDelaysKey.length === 0
        ? []
        : reconnectDelaysKey
            .split(",")
            .map((entry) => Number(entry))
            .filter((entry) => Number.isFinite(entry) && entry >= 0);

    let cancelled = false;
    let stoppedByAuth = false;
    let activeSubscription: RuntimeStreamSubscription | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let pollTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectAttempt = 0;

    const transport =
      streamTransport ??
      createFetchRuntimeStreamTransport(normalizedBaseUrl, resolvedFetch, maxFrameBytes);

    function clearTimers(): void {
      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      if (pollTimer !== null) {
        clearTimeout(pollTimer);
        pollTimer = null;
      }
    }

    function closeSubscription(): void {
      const subscription = activeSubscription;
      activeSubscription = null;
      if (subscription) {
        subscription.close();
      }
    }

    function stopStreamLoop(): void {
      stoppedByAuth = true;
      clearTimers();
      closeSubscription();
    }

    stopActiveStreamRef.current = stopStreamLoop;

    function computeBackoffDelayMs(attempt: number): number {
      const baseDelay = normalizedReconnectDelays[attempt] ?? 0;
      if (baseDelay <= 0 || effectiveMaxJitterRatio <= 0) {
        return baseDelay;
      }
      const rawRandom = randomRef.current();
      const clampedRandom = Number.isFinite(rawRandom) ? Math.max(0, Math.min(1, rawRandom)) : 0;
      return Math.round(baseDelay * (1 + clampedRandom * effectiveMaxJitterRatio));
    }

    function schedulePollingFallback(): void {
      if (cancelled || stoppedByAuth || !mountedRef.current || activeRoomRef.current !== activeRoomId) {
        return;
      }
      clearTimers();
      closeSubscription();
      if (effectivePollingIntervalMs === null) {
        setStreamStatus("error");
        return;
      }
      setStreamStatus("polling");
      pollTimer = setTimeout(() => {
        pollTimer = null;
        if (
          cancelled ||
          stoppedByAuth ||
          !mountedRef.current ||
          activeRoomRef.current !== activeRoomId
        ) {
          return;
        }
        void refreshInternal().then((outcome) => {
          if (
            cancelled ||
            stoppedByAuth ||
            !mountedRef.current ||
            activeRoomRef.current !== activeRoomId ||
            outcome === "auth_lost"
          ) {
            return;
          }
          schedulePollingFallback();
        });
      }, effectivePollingIntervalMs);
    }

    function scheduleBoundedReconnect(): void {
      if (cancelled || stoppedByAuth || !mountedRef.current || activeRoomRef.current !== activeRoomId) {
        return;
      }
      clearTimers();
      closeSubscription();
      if (reconnectAttempt >= normalizedReconnectDelays.length) {
        schedulePollingFallback();
        return;
      }
      const delayMs = computeBackoffDelayMs(reconnectAttempt);
      reconnectAttempt += 1;
      setStreamStatus("connecting");
      reconnectTimer = setTimeout(() => {
        reconnectTimer = null;
        if (
          !cancelled &&
          !stoppedByAuth &&
          mountedRef.current &&
          activeRoomRef.current === activeRoomId
        ) {
          openStream();
        }
      }, delayMs);
    }

    function openStream(): void {
      if (cancelled || stoppedByAuth || !mountedRef.current || activeRoomRef.current !== activeRoomId) {
        return;
      }
      closeSubscription();
      setStreamStatus("connecting");

      let resetHandled = false;
      activeSubscription = transport.subscribe(
        activeRoomId,
        {
          onOpen() {
            if (!cancelled && !stoppedByAuth && mountedRef.current && activeRoomRef.current === activeRoomId) {
              setStreamStatus("open");
            }
          },
          onHeartbeat() {
            if (!cancelled && !stoppedByAuth) {
              reconnectAttempt = 0;
            }
          },
          onEvent(event) {
            if (!cancelled && !stoppedByAuth) {
              reconnectAttempt = 0;
              applyRuntimeEvent(event);
            }
          },
          onReset(reason) {
            if (
              cancelled ||
              stoppedByAuth ||
              !mountedRef.current ||
              activeRoomRef.current !== activeRoomId
            ) {
              return;
            }
            resetHandled = true;
            closeSubscription();
            clearTimers();
            if (reason === "authorization_changed") {
              handleAuthLoss("authorization_changed", {
                status: 403,
                code: "authorization_changed",
                detail: "Room authorization changed; runtime state cleared.",
              });
              return;
            }
            setStreamStatus("connecting");
            void refreshInternal().then((outcome) => {
              if (
                cancelled ||
                stoppedByAuth ||
                !mountedRef.current ||
                activeRoomRef.current !== activeRoomId ||
                outcome === "auth_lost"
              ) {
                return;
              }
              scheduleBoundedReconnect();
            });
          },
          onClose() {
            if (cancelled || stoppedByAuth || resetHandled) {
              return;
            }
            scheduleBoundedReconnect();
          },
          onError(streamError) {
            if (
              cancelled ||
              stoppedByAuth ||
              !mountedRef.current ||
              activeRoomRef.current !== activeRoomId
            ) {
              return;
            }
            closeSubscription();
            const authReason = authLossReasonFromError(streamError);
            if (authReason !== null) {
              handleAuthLoss(authReason, toSurfaceError(streamError));
              return;
            }
            if (streamError instanceof ApiPayloadError) {
              clearTimers();
              setStreamStatus("error");
              setError(toSurfaceError(streamError));
              return;
            }
            setError(toSurfaceError(streamError));
            scheduleBoundedReconnect();
          },
        },
        { lastEventId: lastRoomSeqRef.current },
      );
    }

    openStream();

    return () => {
      cancelled = true;
      if (stopActiveStreamRef.current === stopStreamLoop) {
        stopActiveStreamRef.current = null;
      }
      clearTimers();
      closeSubscription();
    };
  }, [
    roomId,
    autoConnectStream,
    streamTransport,
    normalizedBaseUrl,
    resolvedFetch,
    maxFrameBytes,
    reconnectDelaysKey,
    effectivePollingIntervalMs,
    effectiveMaxJitterRatio,
    applyRuntimeEvent,
    refreshInternal,
    handleAuthLoss,
  ]);

  const pendingApprovalCount = useMemo(
    () => approvals.filter((item) => item.status === "pending").length,
    [approvals],
  );

  const createBot = useCallback(
    async (request: BotCreateRequest): Promise<BotSummary> => {
      const detail = await requestJson<BotDetail>(
        "/bots",
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        },
        (value): value is BotDetail => isRecord(value) && isSafeBotSummary(value.bot),
      );
      if (mountedRef.current) {
        setBots((current) => {
          const existing = current.some((item) => item.bot_id === detail.bot.bot_id);
          return existing
            ? current.map((item) => (item.bot_id === detail.bot.bot_id ? detail.bot : item))
            : [...current, detail.bot];
        });
        setError(null);
      }
      return detail.bot;
    },
    [requestJson],
  );

  const createLocalBot = useCallback(
    async (input: CreateLocalBotInput): Promise<BotSummary> => {
      const nonce = `${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
      const templateBot = bots[0];
      const harnessId = templateBot?.definition.harness_id ?? "local_anvil";
      const providerAlias = templateBot?.definition.model_selection.provider_alias ?? "local_anvil";
      const localEndpointId =
        templateBot?.definition.processing_policy.default_destination.endpoint_id ?? "local_anvil";
      const summaryText =
        input.instructions.length > 160
          ? `${input.instructions.slice(0, 157)}…`
          : input.instructions;
      return createBot({
        display_name: input.display_name,
        role: input.role,
        instructions: input.instructions,
        instructions_summary: summaryText,
        harness_id: harnessId,
        model_selection: {
          provider_alias: providerAlias,
          model_id: input.model_id,
        },
        declared_capabilities: [
          "read_room_context",
          "read_documents",
          "inspect_portfolio",
          "deterministic_calculation",
          "publish_contribution",
        ],
        required_tools: ["document_retrieve", "portfolio_inspect", "deterministic_calculate"],
        supported_output_types: ["contribution", "evidence_summary", "calculation_report"],
        processing_policy: {
          default_destination: { kind: "local", endpoint_id: localEndpointId },
          allowed_local_endpoints: [localEndpointId],
          selected_external_destinations: [],
          paid_api_opt_in: false,
          paid_api_disabled_in_v1: true,
        },
        idempotency_key: `create_bot_${nonce}`,
      });
    },
    [bots, createBot],
  );

  const clearError = useCallback(() => {
    setError(null);
  }, []);

  return {
    bots,
    runs,
    receipts,
    approvals,
    pendingApprovalCount,
    streamStatus,
    loading,
    refreshing,
    busyApprovalIds,
    busyRunIds,
    error,
    conflictByApprovalId,
    conflictByRunId,
    lastCancelResult,
    announcement,
    refresh,
    loadRunDetail,
    refreshToolCall,
    refreshApprovals,
    decideApproval,
    cancelRun,
    createBot,
    createLocalBot,
    applyRuntimeEvent,
    clearError,
  };
}
