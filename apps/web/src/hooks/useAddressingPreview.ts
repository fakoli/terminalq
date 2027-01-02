import { useAccountApi } from "./useNativeSession";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import {
  useSlashCommandMenu,
  type SlashCommandOption,
  type SlashCommandValidation,
} from "./useSlashCommandMenu";
import { useVoiceDictation, type VoiceDictationState } from "./useVoiceDictation";

export type { SlashCommandOption, SlashCommandValidation, VoiceDictationState };

import {
  analyzeMentionDraft,
  applyMentionSelection,
  buildAskSubmitPayload,
  buildMentionAutocompleteOptions,
  composeStarterDraft,
  filterMentionAutocompleteOptions,
  findActiveMentionQuery,
  formatParticipantMentionHandle,
  type ActiveMentionQuery,
  type AskZoneSubmitPayload,
  type MentionAutocompleteOption,
  type MentionDraftAnalysis,
  type WireAddressingSelection,
  type WireMessagePreviewRequest,
  type WireMessagePreviewResult,
  type WireParentMessageSummary,
  type WireParticipant,
  type WireResolvedRecipient,
  type WireStarterPrompt,
  messageProse,
} from "../nightwire/mentions";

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
  type ContractSchemas,
  type FetchImplementation,
  type Identifier,
  type PrincipalSummary,
} from "../api/client";
import {
  RoomConflictProblemError,
  isRoomConflictProblemError,
  type AddressingMode,
  type AddressingSelection,
  type RoomConflictCode,
  type RoomConflictProblem,
} from "../api/rooms";

export type {
  AddressingMode,
  AddressingSelection,
  FetchImplementation,
  Identifier,
  PrincipalSummary,
  RoomConflictCode,
  RoomConflictProblem,
};

export type ResolvedRecipient = ContractSchemas["ResolvedRecipient"];
export type ParentMessageSummary = ContractSchemas["ParentMessageSummary"];
export type RoomMessagePreviewRequest = ContractSchemas["RoomMessagePreviewRequest"];
export type RoomMessagePreviewResult = ContractSchemas["RoomMessagePreviewResult"];
export type RoomMessageCreateRequest = ContractSchemas["RoomMessageCreateRequest"];
export type RoomMessageCreateResult = ContractSchemas["RoomMessageCreateResult"];
export type RoomMessageList = ContractSchemas["RoomMessageList"];
export type TurnStatus = ContractSchemas["TurnStatus"];
export type BotRunStatus = ContractSchemas["BotRunStatus"];
export type MissingContribution = ContractSchemas["MissingContribution"];
export type BotRun = ContractSchemas["BotRun"];
export type HandoffSummary = ContractSchemas["HandoffSummary"];
export type TurnBudgetUsage = ContractSchemas["TurnBudgetUsage"];
export type RoomTurn = ContractSchemas["RoomTurn"];
export type RoomTurnList = ContractSchemas["RoomTurnList"];
export type RoomCancelRequest = ContractSchemas["RoomCancelRequest"];
export type BotRunCancelResult = ContractSchemas["BotRunCancelResult"];
export type RoomHandoffCreateRequest = ContractSchemas["RoomHandoffCreateRequest"];
export type RoomHandoffResult = ContractSchemas["RoomHandoffResult"];
export type RoomContribution = ContractSchemas["Contribution"];

export type PreviewInvalidationReason =
  | "roster_changed"
  | "policy_changed"
  | "roster_and_policy_changed"
  | "ambiguous_mention";

export interface AddressingPreviewMessageTransport {
  previewMessage(
    roomId: Identifier,
    request: RoomMessagePreviewRequest,
    signal?: AbortSignal,
  ): Promise<RoomMessagePreviewResult>;
  createMessage(
    roomId: Identifier,
    request: RoomMessageCreateRequest,
    signal?: AbortSignal,
  ): Promise<RoomMessageCreateResult>;
}

export interface AddressingPreviewTransport extends AddressingPreviewMessageTransport {
  cancelTurn(
    roomId: Identifier,
    turnId: Identifier,
    request: RoomCancelRequest,
    signal?: AbortSignal,
  ): Promise<RoomTurn>;
  cancelBranch(
    roomId: Identifier,
    runId: Identifier,
    request: RoomCancelRequest,
    signal?: AbortSignal,
  ): Promise<BotRunCancelResult>;
}

export interface UseAddressingPreviewOptions {
  readonly roomId: Identifier | null;
  readonly body: string;
  readonly parentContributionId?: Identifier | null;
  readonly addressing: AddressingSelection;
  readonly rosterRevision: number;
  readonly policyRevision: number;
  /**
   * Presentation-only wire filter echoed for server audit; never changes audience,
   * responders, or execution and never invalidates a valid preview.
   */
  readonly activeDisplayFilterPrincipalIds?: readonly Identifier[];
  readonly starterId?: string | null;
  readonly enabled?: boolean;
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly transport?: AddressingPreviewMessageTransport &
    Partial<Pick<AddressingPreviewTransport, "cancelTurn" | "cancelBranch">>;
}

export interface AddressingPreviewState {
  readonly preview: RoomMessagePreviewResult | null;
  readonly loading: boolean;
  readonly sending: boolean;
  readonly cancellingTurnId: Identifier | null;
  readonly cancellingRunIds: ReadonlySet<Identifier>;
  readonly error: string | null;
  readonly isStale: boolean;
  readonly hasAmbiguousMentions: boolean;
  readonly invalidationReason: PreviewInvalidationReason | null;
  readonly confirmationRequired: boolean;
  readonly broadcastConfirmed: boolean;
  readonly canSend: boolean;
  readonly refreshPreview: () => Promise<RoomMessagePreviewResult | null>;
  readonly confirmPreview: () => void;
  readonly setBroadcastConfirmed: (confirmed: boolean) => void;
  readonly sendMessage: () => Promise<RoomMessageCreateResult | null>;
  readonly cancelTurn: (
    turnId: Identifier,
    options?: { readonly reason?: string | null; readonly expectedRevision?: number },
  ) => Promise<RoomTurn | null>;
  readonly cancelBranch: (
    runId: Identifier,
    options?: { readonly reason?: string | null; readonly expectedRevision?: number },
  ) => Promise<BotRunCancelResult | null>;
}

const ROOM_CONFLICT_CODES: ReadonlySet<string> = new Set<RoomConflictCode>([
  "conflicting_idempotency_key",
  "stale_revision",
  "stale_roster_revision",
  "stale_policy_revision",
  "invitation_unavailable",
  "cycle_rejected",
  "budget_exceeded",
  "room_read_only",
  "room_expired",
]);

const ROOM_CONFLICT_TYPE = "https://terminalq.local/problems/room-conflict";
const ROOM_CONFLICT_TITLE = "Conflict";
const ROOM_CONFLICT_DETAIL = "The room operation could not be completed because of a conflict.";
const ROOM_CONFLICT_BASE_KEYS = ["type", "title", "status", "detail", "code", "instance"] as const;
const PROBLEM_INSTANCE_PATTERN = /^\/[A-Za-z0-9_./-]*$/;
const MAX_PROBLEM_INSTANCE_LENGTH = 240;
const MAX_PAYLOAD_BYTES = 1_000_000;
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;

function assertIdentifier(value: string, label: string): Identifier {
  if (!IDENTIFIER_PATTERN.test(value)) {
    throw new RangeError(`Invalid ${label}`);
  }
  return value;
}

function buildUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, "")}/${path.replace(/^\//, "")}`;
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

function isNullableUtcTimestamp(value: unknown): boolean {
  return value === undefined || value === null || (typeof value === "string" && isUtcTimestamp(value));
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((entry) => typeof entry === "string");
}

function isIdentifierArray(value: unknown): value is Identifier[] {
  return Array.isArray(value) && value.every(isIdentifier);
}

function isPrincipalSummaryShape(value: unknown): value is PrincipalSummary {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["principal_id", "kind", "display_name"], ["handle"]) &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    value.display_name.trim().length > 0 &&
    (value.handle === undefined || typeof value.handle === "string")
  );
}

function isWatermarkShape(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["event_seq", "captured_at"]) &&
    isSafeIntegerAtLeast(value.event_seq, 0) &&
    typeof value.captured_at === "string" &&
    isUtcTimestamp(value.captured_at)
  );
}

function isAddressingModeValue(value: unknown): value is AddressingMode {
  return value === "default_policy" || value === "explicit_selection" || value === "broadcast";
}

function isResolvedRecipientShape(value: unknown): value is ResolvedRecipient {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["principal_id", "kind", "display_name", "room_role", "reason", "eligible_to_respond"],
      ["handle", "excluded_reason"],
    ) &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    value.display_name.trim().length > 0 &&
    (value.handle === undefined || typeof value.handle === "string") &&
    (value.room_role === "owner" || value.room_role === "member" || value.room_role === "viewer") &&
    (value.reason === "selected" ||
      value.reason === "mention" ||
      value.reason === "coordinator_policy" ||
      value.reason === "broadcast" ||
      value.reason === "room_member") &&
    typeof value.eligible_to_respond === "boolean" &&
    (value.excluded_reason === undefined ||
      value.excluded_reason === null ||
      typeof value.excluded_reason === "string")
  );
}

function isParentMessageSummaryShape(value: unknown): value is ParentMessageSummary {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["contribution_id", "root_contribution_id", "restricted_by_history_boundary"],
      ["author", "excerpt"],
    ) &&
    isIdentifier(value.contribution_id) &&
    isIdentifier(value.root_contribution_id) &&
    typeof value.restricted_by_history_boundary === "boolean" &&
    (value.author === undefined || isPrincipalSummaryShape(value.author)) &&
    (value.excerpt === undefined || value.excerpt === null || typeof value.excerpt === "string")
  );
}

function isRoomMessagePreviewResultShape(value: unknown): value is RoomMessagePreviewResult {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "room_id",
        "roster_revision",
        "policy_revision",
        "addressing_mode",
        "audience",
        "responders",
        "ambiguous_mentions",
        "broadcast_bound_exceeded",
        "display_filter_ignored",
        "estimated_bot_runs",
      ],
      ["parent_summary", "unknown_mentions", "convened_via_desk", "humans_only"],
    ) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    isSafeIntegerAtLeast(value.policy_revision, 0) &&
    isAddressingModeValue(value.addressing_mode) &&
    Array.isArray(value.audience) &&
    value.audience.every(isResolvedRecipientShape) &&
    Array.isArray(value.responders) &&
    value.responders.every(isResolvedRecipientShape) &&
    isStringArray(value.ambiguous_mentions) &&
    typeof value.broadcast_bound_exceeded === "boolean" &&
    value.display_filter_ignored === true &&
    isSafeIntegerAtLeast(value.estimated_bot_runs, 0) &&
    (value.parent_summary === undefined || isParentMessageSummaryShape(value.parent_summary)) &&
    (value.unknown_mentions === undefined || isStringArray(value.unknown_mentions)) &&
    (value.convened_via_desk === undefined || typeof value.convened_via_desk === "boolean") &&
    (value.humans_only === undefined || typeof value.humans_only === "boolean")
  );
}

function isTurnStatusValue(value: unknown): value is TurnStatus {
  return (
    value === "queued" ||
    value === "running" ||
    value === "awaiting_approval" ||
    value === "complete" ||
    value === "partial" ||
    value === "failed" ||
    value === "cancelled"
  );
}

function isBotRunStatusValue(value: unknown): value is BotRunStatus {
  return (
    value === "queued" ||
    value === "running" ||
    value === "awaiting_approval" ||
    value === "completed" ||
    value === "failed" ||
    value === "timed_out" ||
    value === "cancelled" ||
    value === "rejected_stale_generation"
  );
}

function isMissingContributionShape(value: unknown): value is MissingContribution {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["principal_id", "display_name", "reason", "detail"]) &&
    isIdentifier(value.principal_id) &&
    typeof value.display_name === "string" &&
    (value.reason === "cancelled" ||
      value.reason === "failed" ||
      value.reason === "timed_out" ||
      value.reason === "removed" ||
      value.reason === "budget_exceeded" ||
      value.reason === "approval_denied" ||
      value.reason === "unavailable") &&
    typeof value.detail === "string"
  );
}

function isBotRunShape(value: unknown): value is BotRun {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "run_id",
        "turn_id",
        "room_id",
        "bot_principal_id",
        "bot_display_name",
        "status",
        "revision",
        "execution_generation",
        "hop_depth",
        "input_cutoff_seq",
        "tool_calls_used",
        "tokens_used",
        "created_at",
      ],
      [
        "queue_position",
        "parent_run_id",
        "contribution_id",
        "failure_reason",
        "started_at",
        "completed_at",
      ],
    ) &&
    isIdentifier(value.run_id) &&
    isIdentifier(value.turn_id) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.bot_principal_id) &&
    typeof value.bot_display_name === "string" &&
    isBotRunStatusValue(value.status) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    isSafeIntegerAtLeast(value.execution_generation, 1) &&
    isSafeIntegerAtLeast(value.hop_depth, 0) &&
    isSafeIntegerAtLeast(value.input_cutoff_seq, 0) &&
    isSafeIntegerAtLeast(value.tool_calls_used, 0) &&
    isSafeIntegerAtLeast(value.tokens_used, 0) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    (value.queue_position === undefined ||
      value.queue_position === null ||
      isSafeIntegerAtLeast(value.queue_position, 1)) &&
    (value.parent_run_id === undefined ||
      value.parent_run_id === null ||
      isIdentifier(value.parent_run_id)) &&
    (value.contribution_id === undefined ||
      value.contribution_id === null ||
      isIdentifier(value.contribution_id)) &&
    (value.failure_reason === undefined ||
      value.failure_reason === null ||
      typeof value.failure_reason === "string") &&
    isNullableUtcTimestamp(value.started_at) &&
    isNullableUtcTimestamp(value.completed_at)
  );
}

function isHandoffSummaryShape(value: unknown): value is HandoffSummary {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "handoff_id",
        "turn_id",
        "room_id",
        "requester_principal_id",
        "target_principal_id",
        "task",
        "parent_run_id",
        "originating_message_id",
        "hop_depth",
        "status",
        "created_at",
      ],
      ["child_run_id", "result_contribution_id", "rejection_reason"],
    ) &&
    isIdentifier(value.handoff_id) &&
    isIdentifier(value.turn_id) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.requester_principal_id) &&
    isIdentifier(value.target_principal_id) &&
    typeof value.task === "string" &&
    isIdentifier(value.parent_run_id) &&
    isIdentifier(value.originating_message_id) &&
    isSafeIntegerAtLeast(value.hop_depth, 1) &&
    (value.status === "accepted" ||
      value.status === "completed" ||
      value.status === "failed" ||
      value.status === "cancelled" ||
      value.status === "rejected") &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    (value.child_run_id === undefined ||
      value.child_run_id === null ||
      isIdentifier(value.child_run_id)) &&
    (value.result_contribution_id === undefined ||
      value.result_contribution_id === null ||
      isIdentifier(value.result_contribution_id)) &&
    (value.rejection_reason === undefined ||
      value.rejection_reason === null ||
      typeof value.rejection_reason === "string")
  );
}

function isTurnBudgetUsageShape(value: unknown): value is TurnBudgetUsage {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "bot_replies_used",
      "max_bot_replies",
      "max_hop_depth_used",
      "max_handoff_hops",
      "runs_used",
      "max_runs",
      "tool_calls_used",
      "max_tool_calls",
      "tokens_used",
      "token_budget",
      "elapsed_ms",
      "run_timeout_seconds",
    ]) &&
    isSafeIntegerAtLeast(value.bot_replies_used, 0) &&
    isSafeIntegerAtLeast(value.max_bot_replies, 1) &&
    isSafeIntegerAtLeast(value.max_hop_depth_used, 0) &&
    isSafeIntegerAtLeast(value.max_handoff_hops, 0) &&
    isSafeIntegerAtLeast(value.runs_used, 0) &&
    isSafeIntegerAtLeast(value.max_runs, 1) &&
    isSafeIntegerAtLeast(value.tool_calls_used, 0) &&
    isSafeIntegerAtLeast(value.max_tool_calls, 0) &&
    isSafeIntegerAtLeast(value.tokens_used, 0) &&
    isSafeIntegerAtLeast(value.token_budget, 256) &&
    isSafeIntegerAtLeast(value.elapsed_ms, 0) &&
    isSafeIntegerAtLeast(value.run_timeout_seconds, 5)
  );
}

function isThreadParticipantMarkShape(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["principal_id", "callsign", "mark", "dissent"]) &&
    isIdentifier(value.principal_id) &&
    typeof value.callsign === "string" &&
    value.callsign.length >= 1 &&
    typeof value.mark === "string" &&
    value.mark.length >= 1 &&
    typeof value.dissent === "boolean"
  );
}

function isCollapsedThreadSummaryShape(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "turn_id",
        "trigger_contribution_id",
        "participant_marks",
        "reply_count",
        "handoff_count",
        "dissent_count",
        "summary_label",
        "status",
        "default_collapsed",
        "dispatch_contribution_ids",
      ],
      ["synthesis_contribution_id", "briefing_artifact_id", "wall_time_ms", "convened_display"],
    ) &&
    isIdentifier(value.turn_id) &&
    isIdentifier(value.trigger_contribution_id) &&
    (value.synthesis_contribution_id === undefined ||
      value.synthesis_contribution_id === null ||
      isIdentifier(value.synthesis_contribution_id)) &&
    (value.briefing_artifact_id === undefined ||
      value.briefing_artifact_id === null ||
      isIdentifier(value.briefing_artifact_id)) &&
    Array.isArray(value.participant_marks) &&
    value.participant_marks.every(isThreadParticipantMarkShape) &&
    isSafeIntegerAtLeast(value.reply_count, 0) &&
    isSafeIntegerAtLeast(value.handoff_count, 0) &&
    isSafeIntegerAtLeast(value.dissent_count, 0) &&
    (value.wall_time_ms === undefined ||
      value.wall_time_ms === null ||
      isSafeIntegerAtLeast(value.wall_time_ms, 0)) &&
    (value.convened_display === undefined ||
      value.convened_display === null ||
      typeof value.convened_display === "string") &&
    typeof value.summary_label === "string" &&
    isTurnStatusValue(value.status) &&
    typeof value.default_collapsed === "boolean" &&
    isIdentifierArray(value.dispatch_contribution_ids)
  );
}

function isRoomTurnShape(value: unknown): value is RoomTurn {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "turn_id",
        "room_id",
        "revision",
        "initiator_principal_id",
        "trigger_contribution_id",
        "root_contribution_id",
        "status",
        "input_cutoff_seq",
        "policy_revision",
        "roster_revision",
        "planned_bot_principal_ids",
        "runs",
        "handoffs",
        "missing_contributions",
        "budget_usage",
        "created_at",
        "updated_at",
      ],
      [
        "mandate_version_id",
        "rebrief_of_artifact_id",
        "coordinator_synthesis_contribution_id",
        "settled_at",
        "wall_time_ms",
        "convened_display",
        "thread_summary",
      ],
    ) &&
    isIdentifier(value.turn_id) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    isIdentifier(value.initiator_principal_id) &&
    isIdentifier(value.trigger_contribution_id) &&
    isIdentifier(value.root_contribution_id) &&
    isTurnStatusValue(value.status) &&
    isSafeIntegerAtLeast(value.input_cutoff_seq, 0) &&
    isSafeIntegerAtLeast(value.policy_revision, 0) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    isIdentifierArray(value.planned_bot_principal_ids) &&
    Array.isArray(value.runs) &&
    value.runs.every(isBotRunShape) &&
    Array.isArray(value.handoffs) &&
    value.handoffs.every(isHandoffSummaryShape) &&
    Array.isArray(value.missing_contributions) &&
    value.missing_contributions.every(isMissingContributionShape) &&
    isTurnBudgetUsageShape(value.budget_usage) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at) &&
    isNullableUtcTimestamp(value.settled_at) &&
    (value.wall_time_ms === undefined ||
      value.wall_time_ms === null ||
      isSafeIntegerAtLeast(value.wall_time_ms, 0)) &&
    (value.convened_display === undefined ||
      value.convened_display === null ||
      typeof value.convened_display === "string") &&
    (value.thread_summary === undefined ||
      value.thread_summary === null ||
      isCollapsedThreadSummaryShape(value.thread_summary))
  );
}

function isContributionShape(value: unknown): value is RoomContribution {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "contribution_id",
        "room_id",
        "order",
        "author",
        "kind",
        "title",
        "summary",
        "body",
        "status",
        "revision",
        "created_at",
        "evidence_ids",
      ],
      [
        "stance",
        "linked_contribution_ids",
        "latency_ms",
        "latency_display",
        "dissent",
        "query",
        "root_contribution_id",
        "parent_contribution_id",
        "audience",
        "addressed_principal_ids",
        "turn_id",
        "bot_run_id",
        "handoff",
        "pinned_by_me",
        "pinned_in_room",
        "memory_citations",
        "in_collapsed_thread",
        "linked_briefing_artifact_id",
        "humans_only",
      ],
    ) &&
    isIdentifier(value.contribution_id) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.order, 1) &&
    isPrincipalSummaryShape(value.author) &&
    (value.kind === "message" || value.kind === "dispatch" || value.kind === "synthesis") &&
    typeof value.title === "string" &&
    typeof value.summary === "string" &&
    typeof value.body === "string" &&
    (value.status === "filing" || value.status === "filed" || value.status === "superseded") &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    isIdentifierArray(value.evidence_ids) &&
    (value.stance === undefined ||
      value.stance === null ||
      value.stance === "supports" ||
      value.stance === "challenges" ||
      value.stance === "neutral") &&
    (value.linked_contribution_ids === undefined ||
      isIdentifierArray(value.linked_contribution_ids)) &&
    (value.latency_ms === undefined ||
      value.latency_ms === null ||
      isSafeIntegerAtLeast(value.latency_ms, 0)) &&
    (value.latency_display === undefined ||
      value.latency_display === null ||
      typeof value.latency_display === "string") &&
    (value.dissent === undefined || typeof value.dissent === "boolean") &&
    (value.query === undefined || value.query === null || typeof value.query === "string") &&
    (value.root_contribution_id === undefined ||
      value.root_contribution_id === null ||
      isIdentifier(value.root_contribution_id)) &&
    (value.parent_contribution_id === undefined ||
      value.parent_contribution_id === null ||
      isIdentifier(value.parent_contribution_id)) &&
    (value.audience === undefined ||
      (Array.isArray(value.audience) && value.audience.every(isPrincipalSummaryShape))) &&
    (value.addressed_principal_ids === undefined ||
      isIdentifierArray(value.addressed_principal_ids)) &&
    (value.turn_id === undefined || value.turn_id === null || isIdentifier(value.turn_id)) &&
    (value.bot_run_id === undefined ||
      value.bot_run_id === null ||
      isIdentifier(value.bot_run_id)) &&
    (value.handoff === undefined || isHandoffSummaryShape(value.handoff)) &&
    (value.pinned_by_me === undefined || typeof value.pinned_by_me === "boolean") &&
    (value.pinned_in_room === undefined || typeof value.pinned_in_room === "boolean") &&
    (value.memory_citations === undefined || Array.isArray(value.memory_citations)) &&
    (value.in_collapsed_thread === undefined || typeof value.in_collapsed_thread === "boolean") &&
    (value.linked_briefing_artifact_id === undefined ||
      value.linked_briefing_artifact_id === null ||
      isIdentifier(value.linked_briefing_artifact_id)) &&
    (value.humans_only === undefined || typeof value.humans_only === "boolean")
  );
}

function isRoomMessageListShape(value: unknown): value is RoomMessageList {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["room_id", "history_visible_from_seq", "items", "total_visible", "watermark"],
      ["next_cursor"],
    ) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.history_visible_from_seq, 0) &&
    Array.isArray(value.items) &&
    value.items.every(isContributionShape) &&
    (value.next_cursor === undefined ||
      value.next_cursor === null ||
      typeof value.next_cursor === "string") &&
    isSafeIntegerAtLeast(value.total_visible, 0) &&
    isWatermarkShape(value.watermark)
  );
}

function isRoomTurnListShape(value: unknown): value is RoomTurnList {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["room_id", "turns", "watermark"]) &&
    isIdentifier(value.room_id) &&
    Array.isArray(value.turns) &&
    value.turns.every(isRoomTurnShape) &&
    isWatermarkShape(value.watermark)
  );
}

function isRoomMessageCreateResultShape(value: unknown): value is RoomMessageCreateResult {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["contribution", "room_revision", "watermark", "idempotent_replay"],
      ["turn"],
    ) &&
    isContributionShape(value.contribution) &&
    (value.turn === undefined || isRoomTurnShape(value.turn)) &&
    isSafeIntegerAtLeast(value.room_revision, 0) &&
    isWatermarkShape(value.watermark) &&
    typeof value.idempotent_replay === "boolean"
  );
}

function isBotRunCancelResultShape(value: unknown): value is BotRunCancelResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "turn",
      "cancelled_run_ids",
      "unaffected_run_ids",
      "invalidated_generation",
      "room_revision",
    ]) &&
    isRoomTurnShape(value.turn) &&
    isIdentifierArray(value.cancelled_run_ids) &&
    isIdentifierArray(value.unaffected_run_ids) &&
    isSafeIntegerAtLeast(value.invalidated_generation, 1) &&
    isSafeIntegerAtLeast(value.room_revision, 0)
  );
}

async function readBoundedText(
  response: Response,
  maxBytes: number = MAX_PAYLOAD_BYTES,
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

    if (parsed.type === ROOM_CONFLICT_TYPE) {
      if (
        hasExactKeys(parsed, ROOM_CONFLICT_BASE_KEYS) &&
        parsed.title === ROOM_CONFLICT_TITLE &&
        parsed.status === 409 &&
        parsed.detail === ROOM_CONFLICT_DETAIL &&
        typeof parsed.code === "string" &&
        ROOM_CONFLICT_CODES.has(parsed.code) &&
        isValidProblemInstance(parsed.instance)
      ) {
        return new RoomConflictProblemError(
          parsed as unknown as RoomConflictProblem,
          parsed.code as RoomConflictCode,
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

function createDefaultAddressingTransport(
  baseUrl: string,
  fetchImpl?: FetchImplementation,
): AddressingPreviewTransport {
  const request: FetchImplementation = fetchImpl ?? globalThis.fetch.bind(globalThis);

  async function postJson<T>(
    path: string,
    body: unknown,
    guard: (value: unknown) => value is T,
    signal?: AbortSignal,
  ): Promise<T> {
    const response = await request(buildUrl(baseUrl, path), {
      method: "POST",
      credentials: "same-origin",
      headers: {
        Accept: "application/json, application/problem+json",
        "Content-Type": "application/json",
      },
      body: JSON.stringify(body),
      signal,
    });
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }
    const rawPayload = await readBoundedText(response, MAX_PAYLOAD_BYTES);
    const parsed = parseJsonObjectStrict(rawPayload);
    if (!guard(parsed)) {
      throw new ApiPayloadError();
    }
    return parsed;
  }

  return {
    async previewMessage(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      const result = await postJson(
        `rooms/${id}/messages/preview`,
        body,
        isRoomMessagePreviewResultShape,
        signal,
      );
      if (result.room_id !== id) {
        throw new ApiPayloadError();
      }
      return result;
    },

    async createMessage(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      const result = await postJson(
        `rooms/${id}/messages`,
        body,
        isRoomMessageCreateResultShape,
        signal,
      );
      if (
        result.contribution.room_id !== id ||
        (result.turn !== undefined && result.turn.room_id !== id)
      ) {
        throw new ApiPayloadError();
      }
      return result;
    },

    async cancelTurn(roomId, turnId, body, signal) {
      const rId = assertIdentifier(roomId, "room identifier");
      const tId = assertIdentifier(turnId, "turn identifier");
      const result = await postJson(`rooms/${rId}/turns/${tId}/cancel`, body, isRoomTurnShape, signal);
      if (result.room_id !== rId) {
        throw new ApiPayloadError();
      }
      return result;
    },

    async cancelBranch(roomId, runId, body, signal) {
      const rId = assertIdentifier(roomId, "room identifier");
      const bId = assertIdentifier(runId, "run identifier");
      const result = await postJson(
        `rooms/${rId}/runs/${bId}/cancel`,
        body,
        isBotRunCancelResultShape,
        signal,
      );
      if (result.turn.room_id !== rId) {
        throw new ApiPayloadError();
      }
      return result;
    },
  };
}

function serializeAddressing(addressing: AddressingSelection): string {
  return JSON.stringify({
    mode: addressing.mode,
    selected_principal_ids: addressing.selected_principal_ids ?? [],
    mention_handles: addressing.mention_handles ?? [],
    broadcast_confirmed: Boolean(addressing.broadcast_confirmed),
    desk_convened: Boolean(addressing.desk_convened),
    humans_only: Boolean(addressing.humans_only),
  });
}

function createIdempotencyKey(prefix: string, seq: number): string {
  const entropy =
    typeof globalThis.crypto !== "undefined" && typeof globalThis.crypto.randomUUID === "function"
      ? globalThis.crypto.randomUUID().replaceAll("-", "").slice(0, 12)
      : Math.random().toString(36).slice(2, 14);
  return `idem_${prefix}_${seq}_${Date.now().toString(36)}_${entropy}`;
}

function deriveRevisionInvalidation(
  previewRosterRev: number,
  previewPolicyRev: number,
  currentRosterRev: number,
  currentPolicyRev: number,
): PreviewInvalidationReason | null {
  const rosterChanged = previewRosterRev !== currentRosterRev;
  const policyChanged = previewPolicyRev !== currentPolicyRev;
  if (rosterChanged && policyChanged) {
    return "roster_and_policy_changed";
  }
  if (rosterChanged) {
    return "roster_changed";
  }
  if (policyChanged) {
    return "policy_changed";
  }
  return null;
}

export function useAddressingPreview({
  roomId,
  body,
  parentContributionId = null,
  addressing,
  rosterRevision,
  policyRevision,
  activeDisplayFilterPrincipalIds,
  starterId = null,
  enabled = true,
  baseUrl = "/api/v1",
  fetchImplementation,
  transport,
}: UseAddressingPreviewOptions): AddressingPreviewState {
  const nativeApi = useAccountApi();
  fetchImplementation ??= nativeApi?.request;
  const defaultTransportRef = useRef<{
    readonly baseUrl: string;
    readonly fetchImpl: FetchImplementation | undefined;
    readonly client: AddressingPreviewTransport;
  } | null>(null);

  if (
    !transport &&
    (!defaultTransportRef.current ||
      defaultTransportRef.current.baseUrl !== baseUrl ||
      defaultTransportRef.current.fetchImpl !== fetchImplementation)
  ) {
    defaultTransportRef.current = {
      baseUrl,
      fetchImpl: fetchImplementation,
      client: createDefaultAddressingTransport(baseUrl, fetchImplementation),
    };
  }

  const resolvedTransport = transport ?? defaultTransportRef.current!.client;

  const [preview, setPreview] = useState<RoomMessagePreviewResult | null>(null);
  const [loading, setLoading] = useState(false);
  const [sending, setSending] = useState(false);
  const [cancellingTurnId, setCancellingTurnId] = useState<Identifier | null>(null);
  const [cancellingRunIds, setCancellingRunIds] = useState<ReadonlySet<Identifier>>(
    () => new Set(),
  );
  const [error, setError] = useState<string | null>(null);
  const [invalidationReason, setInvalidationReason] = useState<PreviewInvalidationReason | null>(
    null,
  );
  const [broadcastConfirmed, setBroadcastConfirmedState] = useState(
    Boolean(addressing.broadcast_confirmed),
  );

  const mountedRef = useRef(true);
  const roomEpochRef = useRef(0);
  const previewSeqRef = useRef(0);
  const idempotencySeqRef = useRef(0);
  const activeIdempotencyKeyRef = useRef<string | null>(null);
  const abortControllerRef = useRef<AbortController | null>(null);
  const sendAbortControllerRef = useRef<AbortController | null>(null);
  const prevRoomIdRef = useRef<Identifier | null>(roomId);
  const prevBroadcastRespondersKeyRef = useRef<string>("");
  const broadcastConfirmedRef = useRef(broadcastConfirmed);
  broadcastConfirmedRef.current = broadcastConfirmed;
  const prevRevisionsRef = useRef<{ readonly roster: number; readonly policy: number }>({
    roster: rosterRevision,
    policy: policyRevision,
  });
  // Keep latest display filter in a ref so changing the wire filter NEVER triggers
  // a re-preview, invalidation, or audience/responder change.
  const displayFilterRef = useRef<readonly Identifier[] | undefined>(
    activeDisplayFilterPrincipalIds,
  );
  displayFilterRef.current = activeDisplayFilterPrincipalIds;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      roomEpochRef.current += 1;
      abortControllerRef.current?.abort();
      sendAbortControllerRef.current?.abort();
    };
  }, []);

  const addressingKey = serializeAddressing(addressing);

  // Reset idempotency key when draft content or addressing changes.
  useEffect(() => {
    activeIdempotencyKeyRef.current = null;
  }, [roomId, body, parentContributionId, addressingKey, starterId]);

  // Reset state and abort in-flight requests when switching rooms.
  useEffect(() => {
    if (prevRoomIdRef.current !== roomId) {
      prevRoomIdRef.current = roomId;
      roomEpochRef.current += 1;
      abortControllerRef.current?.abort();
      sendAbortControllerRef.current?.abort();
      prevRevisionsRef.current = { roster: rosterRevision, policy: policyRevision };
      prevBroadcastRespondersKeyRef.current = "";
      setPreview(null);
      setLoading(false);
      setSending(false);
      setError(null);
      setInvalidationReason(null);
      setBroadcastConfirmedState(Boolean(addressing.broadcast_confirmed));
      broadcastConfirmedRef.current = Boolean(addressing.broadcast_confirmed);
    }
  }, [roomId, rosterRevision, policyRevision, addressing.broadcast_confirmed]);

  // Reset broadcast confirmation whenever addressing mode leaves broadcast,
  // or when draft/parent changes while in broadcast mode.
  useEffect(() => {
    if (addressing.mode !== "broadcast") {
      setBroadcastConfirmedState(false);
      broadcastConfirmedRef.current = false;
      prevBroadcastRespondersKeyRef.current = "";
      return;
    }
    setBroadcastConfirmedState(false);
    broadcastConfirmedRef.current = false;
  }, [addressing.mode, body, parentContributionId]);

  const executePreview = useCallback(
    async (options?: {
      readonly preserveConfirmation?: PreviewInvalidationReason | null;
      readonly broadcastConfirmedOverride?: boolean;
    }): Promise<RoomMessagePreviewResult | null> => {
      if (!roomId || !enabled || body.trim().length === 0) {
        abortControllerRef.current?.abort();
        previewSeqRef.current += 1;
        setPreview(null);
        setLoading(false);
        setInvalidationReason((current) =>
          current === "ambiguous_mention" ? null : current,
        );
        return null;
      }

      abortControllerRef.current?.abort();
      const controller = new AbortController();
      abortControllerRef.current = controller;
      const requestSeq = ++previewSeqRef.current;
      const capturedEpoch = roomEpochRef.current;

      setLoading(true);
      setError(null);

      const effectiveBroadcastConfirmed =
        options?.broadcastConfirmedOverride ?? broadcastConfirmedRef.current;
      const filterIds = displayFilterRef.current;
      const requestPayload: RoomMessagePreviewRequest = {
        body,
        parent_contribution_id: parentContributionId,
        addressing: {
          mode: addressing.mode,
          ...(addressing.selected_principal_ids !== undefined
            ? { selected_principal_ids: [...addressing.selected_principal_ids] }
            : {}),
          ...(addressing.mention_handles !== undefined
            ? { mention_handles: [...addressing.mention_handles] }
            : {}),
          ...(addressing.mode === "broadcast"
            ? { broadcast_confirmed: effectiveBroadcastConfirmed }
            : {}),
          ...(addressing.desk_convened !== undefined
            ? { desk_convened: addressing.desk_convened }
            : {}),
          ...(addressing.humans_only !== undefined
            ? { humans_only: addressing.humans_only }
            : {}),
        },
        ...(filterIds && filterIds.length > 0
          ? { active_display_filter_principal_ids: [...filterIds] }
          : {}),
      };

      try {
        const result = await resolvedTransport.previewMessage(
          roomId,
          requestPayload,
          controller.signal,
        );
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          roomEpochRef.current !== capturedEpoch ||
          previewSeqRef.current !== requestSeq
        ) {
          return null;
        }
        setPreview(result);

        if (result.addressing_mode === "broadcast") {
          const nextRespondersKey = result.responders
            .map((r) => r.principal_id)
            .sort()
            .join(",");
          if (
            prevBroadcastRespondersKeyRef.current !== "" &&
            prevBroadcastRespondersKeyRef.current !== nextRespondersKey
          ) {
            setBroadcastConfirmedState(false);
            broadcastConfirmedRef.current = false;
          }
          prevBroadcastRespondersKeyRef.current = nextRespondersKey;
        }

        if (result.ambiguous_mentions.length > 0) {
          setInvalidationReason("ambiguous_mention");
        } else if (options?.preserveConfirmation) {
          setInvalidationReason(options.preserveConfirmation);
        } else {
          setInvalidationReason((current) =>
            current === "ambiguous_mention" ? null : current,
          );
        }

        return result;
      } catch (err) {
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          roomEpochRef.current !== capturedEpoch ||
          previewSeqRef.current !== requestSeq
        ) {
          return null;
        }
        setError(err instanceof Error ? err.message : "Failed to preview message addressing");
        return null;
      } finally {
        if (
          mountedRef.current &&
          roomEpochRef.current === capturedEpoch &&
          previewSeqRef.current === requestSeq
        ) {
          setLoading(false);
        }
      }
    },
    [
      roomId,
      enabled,
      body,
      parentContributionId,
      addressing.mode,
      addressing.selected_principal_ids,
      addressing.mention_handles,
      addressing.desk_convened,
      addressing.humans_only,
      resolvedTransport,
    ],
  );

  // Detect roster or policy revision changes: invalidate preview, preserve draft verbatim,
  // reset broadcast confirmation, and request explicit user confirmation without broadening recipients.
  useEffect(() => {
    const prev = prevRevisionsRef.current;
    const revReason = deriveRevisionInvalidation(
      prev.roster,
      prev.policy,
      rosterRevision,
      policyRevision,
    );
    if (revReason && roomId && enabled) {
      prevRevisionsRef.current = { roster: rosterRevision, policy: policyRevision };
      setBroadcastConfirmedState(false);
      broadcastConfirmedRef.current = false;
      if (body.trim().length > 0) {
        setInvalidationReason(revReason);
        void executePreview({
          preserveConfirmation: revReason,
          broadcastConfirmedOverride: false,
        });
      }
      return;
    }
    prevRevisionsRef.current = { roster: rosterRevision, policy: policyRevision };
  }, [rosterRevision, policyRevision, roomId, enabled, body, executePreview]);

  // Fetch preview whenever room, non-empty body, parent, or addressing changes.
  useEffect(() => {
    if (!roomId || !enabled) {
      return;
    }
    if (body.trim().length === 0) {
      abortControllerRef.current?.abort();
      previewSeqRef.current += 1;
      setPreview(null);
      setLoading(false);
      setInvalidationReason((current) => (current === "ambiguous_mention" ? null : current));
      return;
    }
    void executePreview();
    return () => {
      abortControllerRef.current?.abort();
    };
    // Intentionally excludes activeDisplayFilterPrincipalIds so wire filtering
    // never alters audience, responders, or triggers preview invalidation.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [roomId, body, parentContributionId, addressingKey, enabled, resolvedTransport]);

  const hasAmbiguousMentions = (preview?.ambiguous_mentions.length ?? 0) > 0;

  const isStale =
    preview !== null &&
    (preview.roster_revision !== rosterRevision || preview.policy_revision !== policyRevision);

  const effectiveInvalidationReason: PreviewInvalidationReason | null = hasAmbiguousMentions
    ? "ambiguous_mention"
    : isStale
      ? deriveRevisionInvalidation(
          preview.roster_revision,
          preview.policy_revision,
          rosterRevision,
          policyRevision,
        )
      : invalidationReason;

  const effectiveConfirmationRequired = effectiveInvalidationReason !== null;

  const broadcastBlocked =
    addressing.mode === "broadcast" &&
    (!broadcastConfirmed || Boolean(preview?.broadcast_bound_exceeded));

  const canSend =
    Boolean(roomId) &&
    body.trim().length > 0 &&
    preview !== null &&
    !loading &&
    !sending &&
    !isStale &&
    !hasAmbiguousMentions &&
    !effectiveConfirmationRequired &&
    !broadcastBlocked;

  const confirmPreview = useCallback(() => {
    if (isStale || hasAmbiguousMentions) {
      return;
    }
    setInvalidationReason(null);
  }, [isStale, hasAmbiguousMentions]);

  const setBroadcastConfirmed = useCallback((confirmed: boolean) => {
    setBroadcastConfirmedState(confirmed);
    broadcastConfirmedRef.current = confirmed;
  }, []);

  const refreshPreview = useCallback(async (): Promise<RoomMessagePreviewResult | null> => {
    return executePreview();
  }, [executePreview]);

  const sendMessage = useCallback(async (): Promise<RoomMessageCreateResult | null> => {
    if (!roomId || !preview || !canSend) {
      return null;
    }

    const capturedEpoch = roomEpochRef.current;
    sendAbortControllerRef.current?.abort();
    const sendController = new AbortController();
    sendAbortControllerRef.current = sendController;

    setSending(true);
    setError(null);

    if (!activeIdempotencyKeyRef.current) {
      idempotencySeqRef.current += 1;
      activeIdempotencyKeyRef.current = createIdempotencyKey("msg", idempotencySeqRef.current);
    }

    const requestPayload: RoomMessageCreateRequest = {
      body,
      parent_contribution_id: parentContributionId,
      addressing: {
        mode: addressing.mode,
        ...(addressing.selected_principal_ids !== undefined
          ? { selected_principal_ids: [...addressing.selected_principal_ids] }
          : {}),
        ...(addressing.mention_handles !== undefined
          ? { mention_handles: [...addressing.mention_handles] }
          : {}),
        ...(addressing.mode === "broadcast" ? { broadcast_confirmed: broadcastConfirmed } : {}),
        ...(addressing.desk_convened !== undefined
          ? { desk_convened: addressing.desk_convened }
          : {}),
        ...(addressing.humans_only !== undefined
          ? { humans_only: addressing.humans_only }
          : {}),
      },
      starter_id: starterId,
      expected_roster_revision: preview.roster_revision,
      expected_policy_revision: preview.policy_revision,
      idempotency_key: activeIdempotencyKeyRef.current,
    };

    try {
      const result = await resolvedTransport.createMessage(
        roomId,
        requestPayload,
        sendController.signal,
      );
      if (
        !mountedRef.current ||
        sendController.signal.aborted ||
        roomEpochRef.current !== capturedEpoch
      ) {
        return null;
      }
      activeIdempotencyKeyRef.current = null;
      setBroadcastConfirmedState(false);
      broadcastConfirmedRef.current = false;
      setInvalidationReason(null);
      return result;
    } catch (err) {
      if (
        !mountedRef.current ||
        sendController.signal.aborted ||
        roomEpochRef.current !== capturedEpoch
      ) {
        return null;
      }
      if (isRoomConflictProblemError(err)) {
        if (err.code === "conflicting_idempotency_key") {
          activeIdempotencyKeyRef.current = null;
          setError(err.detail);
          return null;
        }
        if (
          err.code === "stale_roster_revision" ||
          err.code === "stale_policy_revision" ||
          err.code === "stale_revision"
        ) {
          const reason: PreviewInvalidationReason =
            err.code === "stale_roster_revision"
              ? "roster_changed"
              : err.code === "stale_policy_revision"
                ? "policy_changed"
                : "roster_and_policy_changed";
          activeIdempotencyKeyRef.current = null;
          setInvalidationReason(reason);
          setBroadcastConfirmedState(false);
          broadcastConfirmedRef.current = false;
          setError(err.detail);
          void executePreview({
            preserveConfirmation: reason,
            broadcastConfirmedOverride: false,
          });
          return null;
        }
      }
      setError(err instanceof Error ? err.message : "Failed to send message");
      return null;
    } finally {
      if (mountedRef.current && roomEpochRef.current === capturedEpoch) {
        setSending(false);
      }
    }
  }, [
    roomId,
    preview,
    canSend,
    body,
    parentContributionId,
    addressing.mode,
    addressing.selected_principal_ids,
    addressing.mention_handles,
    addressing.desk_convened,
    addressing.humans_only,
    broadcastConfirmed,
    starterId,
    resolvedTransport,
    executePreview,
  ]);

  const cancelTurn = useCallback(
    async (
      turnId: Identifier,
      options?: { readonly reason?: string | null; readonly expectedRevision?: number },
    ): Promise<RoomTurn | null> => {
      if (!roomId || !resolvedTransport.cancelTurn) {
        return null;
      }
      const capturedEpoch = roomEpochRef.current;
      setCancellingTurnId(turnId);
      setError(null);
      idempotencySeqRef.current += 1;
      const payload: RoomCancelRequest = {
        ...(options?.reason !== undefined ? { reason: options.reason } : {}),
        ...(options?.expectedRevision !== undefined
          ? { expected_revision: options.expectedRevision }
          : {}),
        idempotency_key: createIdempotencyKey("cancel_turn", idempotencySeqRef.current),
      };
      try {
        const result = await resolvedTransport.cancelTurn(roomId, turnId, payload);
        if (!mountedRef.current || roomEpochRef.current !== capturedEpoch) {
          return null;
        }
        return result;
      } catch (err) {
        if (mountedRef.current && roomEpochRef.current === capturedEpoch) {
          setError(err instanceof Error ? err.message : "Failed to cancel turn");
        }
        return null;
      } finally {
        if (mountedRef.current && roomEpochRef.current === capturedEpoch) {
          setCancellingTurnId((current) => (current === turnId ? null : current));
        }
      }
    },
    [roomId, resolvedTransport],
  );

  const cancelBranch = useCallback(
    async (
      runId: Identifier,
      options?: { readonly reason?: string | null; readonly expectedRevision?: number },
    ): Promise<BotRunCancelResult | null> => {
      if (!roomId || !resolvedTransport.cancelBranch) {
        return null;
      }
      const capturedEpoch = roomEpochRef.current;
      setCancellingRunIds((prev) => {
        const next = new Set(prev);
        next.add(runId);
        return next;
      });
      setError(null);
      idempotencySeqRef.current += 1;
      const payload: RoomCancelRequest = {
        ...(options?.reason !== undefined ? { reason: options.reason } : {}),
        ...(options?.expectedRevision !== undefined
          ? { expected_revision: options.expectedRevision }
          : {}),
        idempotency_key: createIdempotencyKey("cancel_run", idempotencySeqRef.current),
      };
      try {
        const result = await resolvedTransport.cancelBranch(roomId, runId, payload);
        if (!mountedRef.current || roomEpochRef.current !== capturedEpoch) {
          return null;
        }
        return result;
      } catch (err) {
        if (mountedRef.current && roomEpochRef.current === capturedEpoch) {
          setError(err instanceof Error ? err.message : "Failed to stop branch");
        }
        return null;
      } finally {
        if (mountedRef.current && roomEpochRef.current === capturedEpoch) {
          setCancellingRunIds((prev) => {
            const next = new Set(prev);
            next.delete(runId);
            return next;
          });
        }
      }
    },
    [roomId, resolvedTransport],
  );

  return {
    preview,
    loading,
    sending,
    cancellingTurnId,
    cancellingRunIds,
    error,
    isStale,
    hasAmbiguousMentions,
    invalidationReason: effectiveInvalidationReason,
    confirmationRequired: effectiveConfirmationRequired,
    broadcastConfirmed,
    canSend,
    refreshPreview,
    confirmPreview,
    setBroadcastConfirmed,
    sendMessage,
    cancelTurn,
    cancelBranch,
  };
}

export interface RoomComposerControllerStarter {
  readonly starter_id: string;
  readonly label: string;
  readonly prompt: string;
  readonly addressing?: {
    readonly mode: AddressingMode;
    readonly selected_principal_ids?: readonly string[];
    readonly mention_handles?: readonly string[];
    readonly broadcast_confirmed?: boolean;
  };
}

export interface RoomComposerControllerInput {
  readonly roomId: string;
  readonly policy: {
    readonly room_status: "active" | "archived" | "expired";
    readonly reply_policy: {
      readonly allow_broadcast: boolean;
    };
    readonly policy_revision: number;
    readonly roster_revision: number;
  };
  readonly value?: string;
  readonly onValueChange?: (nextBody: string) => void;
  readonly activeBots?: readonly RoomComposerMentionMember[];
  readonly replyBotId?: string;
  readonly parentContributionId?: string | null;
  readonly activeDisplayFilterPrincipalIds?: readonly string[];
  readonly disabled?: boolean;
  readonly baseUrl?: string;
  readonly transport?: AddressingPreviewMessageTransport;
  readonly onMessageSent?: (result: RoomMessageCreateResult) => void;
}

const COMPOSER_MENTION_CANDIDATE_PATTERN =
  /(?:^|[\s([{"'.,;:!?—–-])(@[A-Za-z0-9][A-Za-z0-9_.-]*)/g;
const OPENAPI_MENTION_HANDLE_PATTERN = /^@[A-Za-z0-9][A-Za-z0-9_.-]{0,62}$/;

function extractComposerMentionHandles(text: string): string[] {
  const seen = new Set<string>();
  const handles: string[] = [];
  for (const match of text.matchAll(COMPOSER_MENTION_CANDIDATE_PATTERN)) {
    const raw = match[1];
    if (!raw) {
      continue;
    }
    const token = raw.replace(/[.,;:!?]+$/, "");
    if (!OPENAPI_MENTION_HANDLE_PATTERN.test(token)) {
      continue;
    }
    const lower = token.toLowerCase();
    if (!seen.has(lower)) {
      seen.add(lower);
      handles.push(token);
    }
  }
  return handles;
}

export function useRoomComposerController({
  roomId,
  policy,
  value,
  onValueChange,
  activeBots = [],
  replyBotId,
  parentContributionId = null,
  activeDisplayFilterPrincipalIds = [],
  disabled = false,
  baseUrl,
  transport,
  onMessageSent,
}: RoomComposerControllerInput) {
  const instanceId = useId();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const isControlled = value !== undefined;
  const [uncontrolledDraft, setUncontrolledDraft] = useState("");
  const draft = isControlled ? value : uncontrolledDraft;

  const [starterId, setStarterId] = useState<string | null>(null);
  const [mode, setMode] = useState<AddressingMode>("default_policy");
  const [selectedBotIds, setSelectedBotIds] = useState<readonly string[]>([]);
  const [humansOnly, setHumansOnly] = useState<boolean>(false);

  const voiceStatusRef = useRef<"idle" | "recording" | "tidying">("idle");
  const cancelVoiceRef = useRef<(() => void) | null>(null);
  const prevRoomIdRef = useRef<string>(roomId);
  useEffect(() => {
    if (prevRoomIdRef.current !== roomId) {
      prevRoomIdRef.current = roomId;
      cancelVoiceRef.current?.();
      if (!isControlled) {
        setUncontrolledDraft("");
      }
      setStarterId(null);
      setMode("default_policy");
      setSelectedBotIds([]);
      setHumansOnly(false);
    }
  }, [roomId, isControlled]);

  // Reply is an explicit, editable choice of responder. The parent link alone
  // only threads the message and the server still resolves who may respond.
  const previousParent = useRef<string | null>(null);
  useEffect(() => {
    if (previousParent.current === parentContributionId) return;
    previousParent.current = parentContributionId;
    const target = parentContributionId && replyBotId;
    setMode(target ? "explicit_selection" : "default_policy");
    setSelectedBotIds(target ? [target] : []);
    if (target) {
      setHumansOnly(false);
    }
    if (parentContributionId) textareaRef.current?.focus();
  }, [parentContributionId, replyBotId]);

  const mentionHandles = humansOnly ? [] : extractComposerMentionHandles(messageProse(draft));
  const deskConvened =
    !humansOnly && mentionHandles.some((handle) => handle.toLowerCase() === "@desk");
  const addressing: AddressingSelection = humansOnly
    ? {
        mode: "default_policy",
        humans_only: true,
      }
    : {
        mode,
        ...(mode === "explicit_selection" ? { selected_principal_ids: [...selectedBotIds] } : {}),
        ...(mentionHandles.length > 0 ? { mention_handles: mentionHandles } : {}),
        ...(deskConvened ? { desk_convened: true } : {}),
      };

  const isReadOnlyRoom = policy.room_status !== "active";

  const previewState = useAddressingPreview({
    roomId,
    body: draft,
    parentContributionId,
    addressing,
    rosterRevision: policy.roster_revision,
    policyRevision: policy.policy_revision,
    activeDisplayFilterPrincipalIds,
    starterId,
    enabled: !disabled && !isReadOnlyRoom,
    baseUrl,
    transport,
  });

  const handleTextareaElement = useCallback((element: HTMLTextAreaElement | null) => {
    textareaRef.current = element;
  }, []);

  const updateDraft = useCallback(
    (nextValue: string) => {
      if (!isControlled) {
        setUncontrolledDraft(nextValue);
      }
      onValueChange?.(nextValue);
    },
    [isControlled, onValueChange],
  );

  const draftRef = useRef(draft);
  draftRef.current = draft;
  const currentRoomIdRef = useRef(roomId);
  currentRoomIdRef.current = roomId;

  const toggleHumansOnly = useCallback(() => {
    setHumansOnly((prev) => !prev);
    previewState.setBroadcastConfirmed(false);
  }, [previewState]);

  const handleModeChange = useCallback(
    (nextMode: AddressingMode) => {
      if (nextMode === "broadcast" && !policy.reply_policy.allow_broadcast) {
        return;
      }
      setHumansOnly(false);
      setMode(nextMode);
      previewState.setBroadcastConfirmed(false);
    },
    [policy.reply_policy.allow_broadcast, previewState],
  );

  const handleStarterClick = useCallback(
    (starter: RoomComposerControllerStarter) => {
      if (disabled || isReadOnlyRoom) {
        return;
      }
      previewState.setBroadcastConfirmed(false);
      updateDraft(starter.prompt);
      setStarterId(starter.starter_id);
      if (starter.addressing) {
        if (
          starter.addressing.mode === "broadcast" &&
          !policy.reply_policy.allow_broadcast
        ) {
          setMode("default_policy");
        } else {
          setMode(starter.addressing.mode);
        }
        setSelectedBotIds(starter.addressing.selected_principal_ids ?? []);
      }
      textareaRef.current?.focus();
    },
    [disabled, isReadOnlyRoom, policy.reply_policy.allow_broadcast, previewState, updateDraft],
  );

  const toggleBotSelection = useCallback((principalId: string) => {
    setSelectedBotIds((prev) =>
      prev.includes(principalId)
        ? prev.filter((id) => id !== principalId)
        : [...prev, principalId],
    );
  }, []);

  const submitCurrentDraft = useCallback(async () => {
    if (disabled || isReadOnlyRoom || !previewState.canSend || voiceStatusRef.current !== "idle") {
      return;
    }
    const capturedRoomId = currentRoomIdRef.current;
    const capturedDraft = draftRef.current;
    const result = await previewState.sendMessage();
    if (result && currentRoomIdRef.current === capturedRoomId) {
      if (draftRef.current === capturedDraft) {
        updateDraft("");
        setStarterId(null);
      }
      onMessageSent?.(result);
      textareaRef.current?.focus();
    }
  }, [disabled, isReadOnlyRoom, previewState, updateDraft, onMessageSent]);

  const handleSubmit = useCallback(
    (event: { preventDefault(): void }) => {
      event.preventDefault();
      void submitCurrentDraft();
    },
    [submitCurrentDraft],
  );

  const handleBaseTextareaKeyDown = useCallback(
    (event: { key: string; metaKey: boolean; ctrlKey: boolean; preventDefault(): void }) => {
      if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
        event.preventDefault();
        void submitCurrentDraft();
      }
    },
    [submitCurrentDraft],
  );

  const mentions = useRoomComposerMentions({
    draft,
    activeBots: humansOnly ? [] : activeBots,
    disabled,
    isReadOnlyRoom,
    onUpdateDraft: updateDraft,
    onBaseTextareaElement: handleTextareaElement,
    onBaseTextareaKeyDown: handleBaseTextareaKeyDown,
  });

  const slash = useSlashCommandMenu({
    draft,
    disabled,
    isReadOnlyRoom,
    mentionMenuOpen: mentions.mentionMenuOpen,
    onUpdateDraft: mentions.handleDraftChange,
    onBaseTextareaElement: mentions.handleTextareaElement,
    onBaseCursorActivity: mentions.handleCursorActivity,
    onBaseTextareaKeyDown: mentions.handleTextareaKeyDown,
  });

  const voice = useVoiceDictation({
    disabled: disabled || isReadOnlyRoom || previewState.sending,
    statusCheckEnabled: !transport,
    baseUrl,
    getDraft: () => draftRef.current,
    getSelection: () => {
      const el = textareaRef.current;
      if (el) {
        return { start: el.selectionStart, end: el.selectionEnd };
      }
      return null;
    },
    onApplyDraft: (nextDraft, cursorPos) => {
      slash.handleDraftChange(nextDraft, cursorPos);
      requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (el) {
          el.focus();
          el.setSelectionRange(cursorPos, cursorPos);
        }
      });
    },
  });
  voiceStatusRef.current = voice.status;
  cancelVoiceRef.current = voice.cancelRecording;

  return {
    textareaId: `${instanceId}-composer-input`,
    previewRegionId: `${instanceId}-preview-region`,
    mentionListboxId: mentions.mentionListboxId,
    mentionMenuOpen: mentions.mentionMenuOpen,
    mentionOptions: mentions.mentionOptions,
    activeMentionIndex: mentions.activeMentionIndex,
    slashListboxId: slash.slashListboxId,
    slashValidationId: slash.slashValidationId,
    slashMenuOpen: slash.slashMenuOpen,
    slashOptions: slash.slashOptions,
    activeSlashIndex: slash.activeSlashIndex,
    slashValidation: slash.slashValidation,
    draft,
    activeStarterId: starterId,
    mode,
    humansOnly,
    toggleHumansOnly,
    voiceStatus: voice.status,
    voiceConfigured: voice.configured,
    voiceLiveTranscript: voice.liveTranscript,
    voiceElapsedSeconds: voice.elapsedSeconds,
    voiceNotice: voice.notice,
    voiceError: voice.error,
    toggleVoiceRecording: voice.toggleRecording,
    dismissVoiceFeedback: voice.dismissFeedback,
    selectedBotIds,
    isReadOnlyRoom,
    preview: previewState.preview,
    loading: previewState.loading,
    sending: previewState.sending,
    error: previewState.error,
    isStale: previewState.isStale,
    invalidationReason: previewState.invalidationReason,
    confirmationRequired: previewState.confirmationRequired,
    broadcastConfirmed: previewState.broadcastConfirmed,
    canSend: previewState.canSend,
    handleTextareaElement: slash.handleTextareaElement,
    updateDraft: slash.handleDraftChange,
    handleCursorActivity: slash.handleCursorActivity,
    handleSelectMention: mentions.handleSelectMention,
    handleSelectSlashCommand: slash.handleSelectSlashCommand,
    handleStarterClick,
    toggleBotSelection,
    handleModeChange,
    setBroadcastConfirmed: previewState.setBroadcastConfirmed,
    confirmPreview: previewState.confirmPreview,
    submitCurrentDraft,
    handleSubmit,
    handleTextareaKeyDown: slash.handleTextareaKeyDown,
  };
}

export interface AskZoneControllerReplyTarget {
  readonly contribution_id: string;
  readonly author_name: string;
  readonly excerpt?: string | null;
  readonly restricted_by_history_boundary?: boolean;
}

export interface AskZoneNormalizedReplyTarget {
  readonly contribution_id: string;
  readonly author_name: string;
  readonly excerpt: string | null;
  readonly restricted_by_history_boundary: boolean;
}

export interface AskZoneResolvedResponderChip {
  readonly id: string;
  readonly label: string;
}

export interface AskZoneResponderPreviewModel {
  readonly visible: boolean;
  readonly source: "server" | "local-fallback";
  readonly deskConvened: boolean;
  readonly responders: readonly AskZoneResolvedResponderChip[];
  readonly unknownMentions: readonly string[];
  readonly ambiguousMentions: readonly string[];
  readonly displayFilterIgnored: true;
  readonly filterLabel: string;
  readonly loading: boolean;
}

export interface AskZonePreviewTransport {
  previewMessage(
    roomId: string,
    request: WireMessagePreviewRequest,
  ): Promise<WireMessagePreviewResult>;
}

export interface UseAskZoneControllerOptions {
  readonly participants: readonly WireParticipant[];
  readonly value?: string;
  readonly onValueChange?: (nextValue: string) => void;
  readonly inputRef?: { current: HTMLInputElement | null };
  readonly onInputElement?: (element: HTMLInputElement | null) => void;
  readonly onSubmit: (payload: AskZoneSubmitPayload) => boolean | void | Promise<boolean | void>;
  readonly replyTarget?: AskZoneControllerReplyTarget | WireParentMessageSummary | null;
  readonly onClearReply?: () => void;
  readonly roomId?: string | null;
  readonly previewResult?: WireMessagePreviewResult | null;
  readonly onPreviewAddressing?: (
    request: WireMessagePreviewRequest,
  ) => Promise<WireMessagePreviewResult>;
  readonly previewTransport?: AskZonePreviewTransport | null;
  readonly previewDebounceMs: number;
  readonly hasActiveFilter: boolean;
  readonly activeFilterLabel?: string | null;
  readonly activeDisplayFilterPrincipalIds?: readonly string[];
  readonly onClearFilter?: () => void;
  readonly isSubmitting: boolean;
  readonly disabled: boolean;
  readonly maxLength: number;
}

const MAX_ASK_REPLY_EXCERPT_CHARS = 88;

function isAskTypingElement(element: Element | null): boolean {
  if (!element || !(element instanceof HTMLElement)) {
    return false;
  }
  const tagName = element.tagName;
  if (tagName === "INPUT" || tagName === "TEXTAREA" || tagName === "SELECT") {
    return true;
  }
  return element.isContentEditable;
}

function truncateAskSnippet(text: string | null | undefined): string | null {
  if (!text) {
    return null;
  }
  const normalized = text.replace(/\s+/g, " ").trim();
  if (!normalized) {
    return null;
  }
  if (normalized.length <= MAX_ASK_REPLY_EXCERPT_CHARS) {
    return normalized;
  }
  return `${normalized.slice(0, MAX_ASK_REPLY_EXCERPT_CHARS - 1).trimEnd()}…`;
}

function normalizeAskReplyTarget(
  target: AskZoneControllerReplyTarget | WireParentMessageSummary | null | undefined,
): AskZoneNormalizedReplyTarget | null {
  if (!target) {
    return null;
  }
  if ("author_name" in target) {
    return {
      contribution_id: target.contribution_id,
      author_name: target.author_name.trim() || "Unknown",
      excerpt: truncateAskSnippet(target.excerpt),
      restricted_by_history_boundary: Boolean(target.restricted_by_history_boundary),
    };
  }
  return {
    contribution_id: target.contribution_id,
    author_name: target.author?.display_name?.trim() || "Earlier message",
    excerpt: truncateAskSnippet(target.excerpt),
    restricted_by_history_boundary: target.restricted_by_history_boundary,
  };
}

function formatAskServerRecipientLabel(
  recipient: WireResolvedRecipient,
  participants: readonly WireParticipant[],
): string {
  const matched = participants.find(
    (participant) => participant.principal_id === recipient.principal_id,
  );
  if (matched) {
    return formatParticipantMentionHandle(matched);
  }
  if (recipient.handle?.trim()) {
    const cleaned = recipient.handle.trim().replace(/^@+/, "");
    return `@${cleaned.toUpperCase()}`;
  }
  return `@${recipient.display_name.trim().toUpperCase()}`;
}

function buildAskMessagePreviewRequest(
  draft: string,
  participants: readonly WireParticipant[],
  options?: {
    readonly parentContributionId?: string | null;
    readonly activeDisplayFilterPrincipalIds?: readonly string[];
  },
): WireMessagePreviewRequest {
  const analysis = analyzeMentionDraft(draft, participants);
  const selectedIds = analysis.responders.map((bot) => bot.principal_id);
  const addressing: WireAddressingSelection = {
    mode: analysis.hasAnyMentions ? "explicit_selection" : "default_policy",
    ...(selectedIds.length > 0 ? { selected_principal_ids: selectedIds } : {}),
    ...(analysis.mentionHandles.length > 0
      ? { mention_handles: [...analysis.mentionHandles] }
      : {}),
    ...(analysis.deskConvened ? { desk_convened: true } : {}),
  };

  return {
    body: draft,
    parent_contribution_id: options?.parentContributionId ?? null,
    addressing,
    ...(options?.activeDisplayFilterPrincipalIds &&
    options.activeDisplayFilterPrincipalIds.length > 0
      ? {
          active_display_filter_principal_ids: [...options.activeDisplayFilterPrincipalIds],
        }
      : {}),
  };
}

function focusInputAtCaret(input: HTMLInputElement | null, caret: number): void {
  if (!input) {
    return;
  }
  input.focus();
  if (typeof input.setSelectionRange === "function") {
    globalThis.queueMicrotask(() => {
      try {
        input.setSelectionRange(caret, caret);
      } catch {
        // Ignore selection failures on detached/unsupported inputs.
      }
    });
  }
}

function buildAskResponderPreviewModel(
  analysis: MentionDraftAnalysis,
  serverPreview: WireMessagePreviewResult | null,
  participants: readonly WireParticipant[],
  activeFilterLabel: string | null | undefined,
  hasActiveFilter: boolean,
  previewLoading: boolean,
): AskZoneResponderPreviewModel {
  const filterLabel = activeFilterLabel?.trim()
    ? activeFilterLabel.trim().toUpperCase()
    : hasActiveFilter
      ? "ACTIVE FILTER"
      : "ALL MESSAGES";

  if (serverPreview) {
    const deskConvened = Boolean(serverPreview.convened_via_desk);
    const responders: AskZoneResolvedResponderChip[] = serverPreview.responders.map(
      (recipient) => ({
        id: recipient.principal_id,
        label: formatAskServerRecipientLabel(recipient, participants),
      }),
    );
    const unknownMentions = serverPreview.unknown_mentions ?? [];
    const ambiguousMentions = serverPreview.ambiguous_mentions ?? [];
    const visible =
      deskConvened ||
      responders.length > 0 ||
      unknownMentions.length > 0 ||
      ambiguousMentions.length > 0;

    return {
      visible,
      source: "server",
      deskConvened,
      responders,
      unknownMentions,
      ambiguousMentions,
      displayFilterIgnored: true,
      filterLabel,
      loading: previewLoading,
    };
  }

  const responders: AskZoneResolvedResponderChip[] = analysis.responders.map((bot) => ({
    id: bot.principal_id,
    label: formatParticipantMentionHandle(bot),
  }));
  const visible =
    analysis.deskConvened ||
    responders.length > 0 ||
    analysis.unknownMentions.length > 0 ||
    analysis.ambiguousMentions.length > 0;

  return {
    visible,
    source: "local-fallback",
    deskConvened: analysis.deskConvened,
    responders,
    unknownMentions: analysis.unknownMentions,
    ambiguousMentions: analysis.ambiguousMentions,
    displayFilterIgnored: true,
    filterLabel,
    loading: previewLoading,
  };
}

export function useAskZoneController({
  participants,
  value,
  onValueChange,
  inputRef,
  onInputElement,
  onSubmit,
  replyTarget = null,
  onClearReply,
  roomId = null,
  previewResult,
  onPreviewAddressing,
  previewTransport = null,
  previewDebounceMs,
  hasActiveFilter,
  activeFilterLabel = null,
  activeDisplayFilterPrincipalIds,
  onClearFilter,
  isSubmitting,
  disabled,
  maxLength,
}: UseAskZoneControllerOptions) {
  const internalInputRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);
  const previewSeqRef = useRef(0);
  const displayFilterIdsRef = useRef(activeDisplayFilterPrincipalIds);
  displayFilterIdsRef.current = activeDisplayFilterPrincipalIds;

  const isControlled = value !== undefined;
  const [uncontrolledDraft, setUncontrolledDraft] = useState("");
  const uncontrolledDraftRef = useRef(uncontrolledDraft);
  uncontrolledDraftRef.current = uncontrolledDraft;
  const currentDraft = isControlled ? value : uncontrolledDraft;
  const [localError, setLocalError] = useState<string | null>(null);
  const [cursorPosition, setCursorPosition] = useState<number | null>(null);
  const [mentionDismissedAtText, setMentionDismissedAtText] = useState<string | null>(null);
  const [activeMentionIndex, setActiveMentionIndex] = useState(0);
  const [fetchedPreview, setFetchedPreview] = useState<WireMessagePreviewResult | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);

  const normalizedReply = useMemo(() => normalizeAskReplyTarget(replyTarget), [replyTarget]);

  const allMentionOptions = useMemo(
    () => buildMentionAutocompleteOptions(participants),
    [participants],
  );

  const activeMentionQuery: ActiveMentionQuery | null = useMemo(() => {
    if (disabled || mentionDismissedAtText === currentDraft) {
      return null;
    }
    return findActiveMentionQuery(currentDraft, cursorPosition ?? currentDraft.length);
  }, [currentDraft, cursorPosition, disabled, mentionDismissedAtText]);

  const filteredMentionOptions = useMemo(() => {
    if (!activeMentionQuery) {
      return [];
    }
    return filterMentionAutocompleteOptions(allMentionOptions, activeMentionQuery.query);
  }, [activeMentionQuery, allMentionOptions]);

  const mentionMenuOpen = Boolean(activeMentionQuery && filteredMentionOptions.length > 0);

  useEffect(() => {
    setActiveMentionIndex(0);
  }, [activeMentionQuery?.query, filteredMentionOptions.length]);

  const localAnalysis = useMemo(
    () => analyzeMentionDraft(currentDraft, participants),
    [currentDraft, participants],
  );

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const isServerPreviewControlled = previewResult !== undefined;
  const hasServerPreviewChannel = Boolean(
    !isServerPreviewControlled && (onPreviewAddressing || (previewTransport && roomId)),
  );
  const trimmedDraft = currentDraft.trim();
  const previewSignature = `${roomId ?? ""}|${trimmedDraft}|${normalizedReply?.contribution_id ?? ""}`;

  useEffect(() => {
    if (!hasServerPreviewChannel || disabled) {
      previewSeqRef.current += 1;
      setFetchedPreview(null);
      setPreviewLoading(false);
      return;
    }
    if (!trimmedDraft || (!localAnalysis.hasAnyMentions && !normalizedReply)) {
      previewSeqRef.current += 1;
      setFetchedPreview(null);
      setPreviewLoading(false);
      return;
    }

    const requestSeq = ++previewSeqRef.current;
    let cancelled = false;
    setFetchedPreview(null);
    setPreviewLoading(true);

    const requestBody = buildAskMessagePreviewRequest(trimmedDraft, participants, {
      parentContributionId: normalizedReply?.contribution_id ?? null,
      activeDisplayFilterPrincipalIds: displayFilterIdsRef.current,
    });

    const runPreview = () => {
      const promise = onPreviewAddressing
        ? onPreviewAddressing(requestBody)
        : previewTransport!.previewMessage(roomId!, requestBody);

      void Promise.resolve(promise)
        .then((result) => {
          if (!mountedRef.current || cancelled || previewSeqRef.current !== requestSeq) {
            return;
          }
          setFetchedPreview(result);
          setPreviewLoading(false);
        })
        .catch(() => {
          if (!mountedRef.current || cancelled || previewSeqRef.current !== requestSeq) {
            return;
          }
          setPreviewLoading(false);
        });
    };

    if (previewDebounceMs <= 0) {
      runPreview();
      return () => {
        cancelled = true;
      };
    }

    const timer = globalThis.setTimeout(runPreview, previewDebounceMs);
    return () => {
      cancelled = true;
      globalThis.clearTimeout(timer);
    };
    // Intentionally excludes activeFilterLabel and activeDisplayFilterPrincipalIds:
    // changing presentation filters must never re-query or alter addressing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    hasServerPreviewChannel,
    disabled,
    previewSignature,
    previewDebounceMs,
    onPreviewAddressing,
    previewTransport,
    participants,
    localAnalysis.hasAnyMentions,
  ]);

  const effectiveServerPreview = isServerPreviewControlled ? previewResult : fetchedPreview;

  const responderPreview = useMemo(
    () =>
      buildAskResponderPreviewModel(
        localAnalysis,
        effectiveServerPreview ?? null,
        participants,
        activeFilterLabel,
        hasActiveFilter,
        previewLoading,
      ),
    [
      localAnalysis,
      effectiveServerPreview,
      participants,
      activeFilterLabel,
      hasActiveFilter,
      previewLoading,
    ],
  );

  const handleInputElement = useCallback(
    (element: HTMLInputElement | null) => {
      internalInputRef.current = element;
      if (inputRef) {
        inputRef.current = element;
      }
      onInputElement?.(element);
    },
    [inputRef, onInputElement],
  );

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing) {
        return;
      }

      if (
        event.key === "/" &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        !isAskTypingElement(document.activeElement)
      ) {
        const targetInput = internalInputRef.current;
        if (!disabled && targetInput) {
          event.preventDefault();
          targetInput.focus();
        }
        return;
      }

      if (event.key === "Escape" && !(document.activeElement instanceof HTMLSelectElement)) {
        if (mentionMenuOpen) {
          event.preventDefault();
          setMentionDismissedAtText(currentDraft);
          return;
        }
        if (normalizedReply && onClearReply) {
          event.preventDefault();
          onClearReply();
          return;
        }
        if (hasActiveFilter && onClearFilter) {
          event.preventDefault();
          onClearFilter();
        }
      }
    };

    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [
    disabled,
    hasActiveFilter,
    onClearFilter,
    mentionMenuOpen,
    currentDraft,
    normalizedReply,
    onClearReply,
  ]);

  const handleDraftChange = useCallback(
    (nextValue: string, selectionStart?: number | null) => {
      if (localError !== null) {
        setLocalError(null);
      }
      setMentionDismissedAtText(null);
      setCursorPosition(selectionStart ?? nextValue.length);
      if (!isControlled) {
        uncontrolledDraftRef.current = nextValue;
        setUncontrolledDraft(nextValue);
      }
      onValueChange?.(nextValue);
    },
    [isControlled, localError, onValueChange],
  );

  const handleSelectMention = useCallback(
    (option: MentionAutocompleteOption) => {
      if (!activeMentionQuery) {
        return;
      }
      const { nextText, nextCursor } = applyMentionSelection(
        currentDraft,
        activeMentionQuery,
        option.handle,
      );
      handleDraftChange(nextText, nextCursor);
      focusInputAtCaret(internalInputRef.current, nextCursor);
    },
    [activeMentionQuery, currentDraft, handleDraftChange],
  );

  const handleInputKeyDown = useCallback(
    (event: {
      key: string;
      nativeEvent: { isComposing: boolean };
      preventDefault(): void;
      stopPropagation(): void;
    }) => {
      if (event.nativeEvent.isComposing) {
        return;
      }

      if (mentionMenuOpen) {
        if (event.key === "ArrowDown") {
          event.preventDefault();
          setActiveMentionIndex((previous) => (previous + 1) % filteredMentionOptions.length);
          return;
        }
        if (event.key === "ArrowUp") {
          event.preventDefault();
          setActiveMentionIndex(
            (previous) =>
              (previous - 1 + filteredMentionOptions.length) % filteredMentionOptions.length,
          );
          return;
        }
        if (event.key === "Enter" || event.key === "Tab") {
          event.preventDefault();
          const chosen =
            filteredMentionOptions[
              Math.min(activeMentionIndex, filteredMentionOptions.length - 1)
            ];
          if (chosen) {
            handleSelectMention(chosen);
          }
          return;
        }
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          setMentionDismissedAtText(currentDraft);
          return;
        }
      }

      if (event.key === "Escape" && normalizedReply && onClearReply) {
        event.preventDefault();
        event.stopPropagation();
        onClearReply();
      }
    },
    [
      mentionMenuOpen,
      filteredMentionOptions,
      activeMentionIndex,
      handleSelectMention,
      currentDraft,
      normalizedReply,
      onClearReply,
    ],
  );

  const handleFormSubmit = useCallback(
    (event: { preventDefault(): void }) => {
      event.preventDefault();
      if (disabled || isSubmitting) {
        return;
      }

      const trimmed = currentDraft.trim();
      if (!trimmed) {
        return;
      }

      if (Array.from(trimmed).length > maxLength) {
        setLocalError(`Prompt must be ${maxLength} characters or fewer.`);
        return;
      }

      setLocalError(null);
      const payload = buildAskSubmitPayload(
        trimmed,
        null,
        participants,
        normalizedReply?.contribution_id ?? null,
      );

      void Promise.resolve()
        .then(() => onSubmit(payload))
        .then((accepted) => {
          if (
            mountedRef.current &&
            !isControlled &&
            accepted === true &&
            uncontrolledDraftRef.current === currentDraft
          ) {
            uncontrolledDraftRef.current = "";
            setUncontrolledDraft("");
            setCursorPosition(0);
          }
        })
        .catch(() => {
          // Preserve pending draft on rejected submission; caller surfaces RFC 9457 error via `error` prop.
        });
    },
    [
      disabled,
      isSubmitting,
      currentDraft,
      maxLength,
      participants,
      normalizedReply,
      onSubmit,
      isControlled,
    ],
  );

  const handleStarterClick = useCallback(
    (starter: WireStarterPrompt, event: { shiftKey: boolean }) => {
      if (disabled || isSubmitting) {
        return;
      }
      setLocalError(null);
      const composedPrompt = composeStarterDraft(starter);
      const actionMode = starter.action_mode ?? "submit";

      if (actionMode === "populate_draft" || event.shiftKey) {
        handleDraftChange(composedPrompt, composedPrompt.length);
        focusInputAtCaret(internalInputRef.current, composedPrompt.length);
        return;
      }

      const payload = buildAskSubmitPayload(
        composedPrompt,
        starter.starter_id,
        participants,
        normalizedReply?.contribution_id ?? null,
      );
      void Promise.resolve()
        .then(() => onSubmit(payload))
        .catch(() => {
          // Preserve pending draft on error.
        });
    },
    [disabled, isSubmitting, handleDraftChange, participants, normalizedReply, onSubmit],
  );

  return {
    draft: currentDraft,
    localError,
    replyTarget: normalizedReply,
    mentionMenuOpen,
    mentionOptions: filteredMentionOptions,
    activeMentionIndex,
    responderPreview,
    handleInputElement,
    handleDraftChange,
    handleInputKeyDown,
    handleSelectMention,
    handleFormSubmit,
    handleStarterClick,
  };
}

export interface RoomComposerMentionMember {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
  readonly status: "active" | "invited" | "removed";
  readonly description?: string | null;
}

export interface RoomComposerMentionOption {
  readonly id: string;
  readonly handle: string;
  readonly displayName: string;
  readonly description: string;
  readonly kind: "bot" | "group";
  readonly principalId: string | null;
  readonly searchTerms: readonly string[];
}

function formatRoomComposerHandle(member: RoomComposerMentionMember): string {
  const raw = member.handle?.trim();
  if (raw) {
    return raw.startsWith("@") ? raw : `@${raw}`;
  }
  const slug = member.display_name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "");
  return `@${slug || member.principal_id}`;
}

function buildRoomComposerMentionOptions(
  activeBots: readonly RoomComposerMentionMember[],
  idPrefix: string,
): readonly RoomComposerMentionOption[] {
  const options: RoomComposerMentionOption[] = activeBots.map((bot) => {
    const handle = formatRoomComposerHandle(bot);
    const description = bot.description?.trim() || "Local room assistant";
    const terms = new Set<string>([
      handle.slice(1).toLowerCase(),
      bot.display_name.toLowerCase(),
      ...bot.display_name.toLowerCase().split(/\s+/).filter(Boolean),
      ...description.toLowerCase().split(/[\s,/·-]+/).filter((word) => word.length > 1),
    ]);
    return {
      id: `${idPrefix}-opt-${bot.principal_id}`,
      handle,
      displayName: bot.display_name,
      description,
      kind: "bot",
      principalId: bot.principal_id,
      searchTerms: [...terms],
    };
  });

  if (activeBots.length > 1) {
    options.push({
      id: `${idPrefix}-opt-desk`,
      handle: "@desk",
      displayName: "All room bots",
      description: `Address all ${activeBots.length} active bots in this room`,
      kind: "group",
      principalId: null,
      searchTerms: ["desk", "all", "team", "bots", "everyone"],
    });
  }

  return options;
}

function filterRoomComposerMentionOptions(
  options: readonly RoomComposerMentionOption[],
  query: string,
): readonly RoomComposerMentionOption[] {
  const normalized = query.trim().toLowerCase();
  if (!normalized) {
    return options;
  }
  const prefixMatches: RoomComposerMentionOption[] = [];
  const substringMatches: RoomComposerMentionOption[] = [];
  for (const option of options) {
    const bareHandle = option.handle.slice(1).toLowerCase();
    if (
      bareHandle.startsWith(normalized) ||
      option.displayName.toLowerCase().startsWith(normalized) ||
      option.searchTerms.some((term) => term.startsWith(normalized))
    ) {
      prefixMatches.push(option);
    } else if (
      bareHandle.includes(normalized) ||
      option.displayName.toLowerCase().includes(normalized) ||
      option.description.toLowerCase().includes(normalized) ||
      option.searchTerms.some((term) => term.includes(normalized))
    ) {
      substringMatches.push(option);
    }
  }
  return [...prefixMatches, ...substringMatches];
}

export interface UseRoomComposerMentionsOptions {
  readonly draft: string;
  readonly activeBots: readonly RoomComposerMentionMember[];
  readonly disabled: boolean;
  readonly isReadOnlyRoom: boolean;
  readonly onUpdateDraft: (nextBody: string) => void;
  readonly onBaseTextareaElement: (element: HTMLTextAreaElement | null) => void;
  readonly onBaseTextareaKeyDown: (event: {
    readonly key: string;
    readonly ctrlKey: boolean;
    readonly metaKey: boolean;
    readonly nativeEvent?: { readonly isComposing?: boolean };
    preventDefault(): void;
    stopPropagation(): void;
  }) => void;
}

export function useRoomComposerMentions({
  draft,
  activeBots,
  disabled,
  isReadOnlyRoom,
  onUpdateDraft,
  onBaseTextareaElement,
  onBaseTextareaKeyDown,
}: UseRoomComposerMentionsOptions) {
  const mentionListboxId = useId();
  const [cursorPosition, setCursorPosition] = useState<number>(0);
  const [mentionDismissedAtText, setMentionDismissedAtText] = useState<string | null>(null);
  const [activeMentionIndex, setActiveMentionIndex] = useState<number>(0);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const lastInternalDraftRef = useRef<string>(draft);

  // Sync cursor position when draft is replaced externally (e.g. starter chip, room switch, or post-send clear).
  useEffect(() => {
    if (lastInternalDraftRef.current !== draft) {
      lastInternalDraftRef.current = draft;
      setCursorPosition(draft.length);
      setMentionDismissedAtText(null);
      setActiveMentionIndex(0);
    }
  }, [draft]);

  const allMentionOptions = useMemo(
    () => buildRoomComposerMentionOptions(activeBots, mentionListboxId),
    [activeBots, mentionListboxId],
  );
  const effectiveCursor = Math.min(cursorPosition, draft.length);
  const activeMentionQuery = useMemo(
    () => findActiveMentionQuery(messageProse(draft), effectiveCursor),
    [draft, effectiveCursor],
  );
  const mentionOptions = useMemo(
    () =>
      activeMentionQuery
        ? filterRoomComposerMentionOptions(allMentionOptions, activeMentionQuery.query)
        : [],
    [activeMentionQuery, allMentionOptions],
  );
  const mentionMenuOpen =
    !disabled &&
    !isReadOnlyRoom &&
    activeMentionQuery !== null &&
    mentionDismissedAtText !== draft &&
    mentionOptions.length > 0;

  const handleTextareaElement = useCallback(
    (element: HTMLTextAreaElement | null) => {
      textareaRef.current = element;
      onBaseTextareaElement(element);
    },
    [onBaseTextareaElement],
  );

  const handleDraftChange = useCallback(
    (nextBody: string, selectionStart?: number | null) => {
      lastInternalDraftRef.current = nextBody;
      setMentionDismissedAtText(null);
      setActiveMentionIndex(0);
      setCursorPosition(selectionStart ?? nextBody.length);
      onUpdateDraft(nextBody);
    },
    [onUpdateDraft],
  );

  const handleCursorActivity = useCallback((selectionStart: number | null) => {
    if (selectionStart !== null) {
      setCursorPosition(selectionStart);
    }
  }, []);

  const handleSelectMention = useCallback(
    (option: RoomComposerMentionOption) => {
      if (!activeMentionQuery) {
        return;
      }
      const { nextText, nextCursor } = applyMentionSelection(
        draft,
        activeMentionQuery,
        option.handle,
      );
      lastInternalDraftRef.current = nextText;
      setMentionDismissedAtText(null);
      setActiveMentionIndex(0);
      setCursorPosition(nextCursor);
      onUpdateDraft(nextText);
      const input = textareaRef.current;
      if (input) {
        input.focus();
        if (typeof input.setSelectionRange === "function") {
          requestAnimationFrame(() => {
            input.setSelectionRange(nextCursor, nextCursor);
          });
        }
      }
    },
    [activeMentionQuery, draft, onUpdateDraft],
  );

  const handleTextareaKeyDown = useCallback(
    (event: {
      readonly key: string;
      readonly ctrlKey: boolean;
      readonly metaKey: boolean;
      readonly nativeEvent?: { readonly isComposing?: boolean };
      preventDefault(): void;
      stopPropagation(): void;
    }) => {
      if (event.nativeEvent?.isComposing) {
        return;
      }
      if (mentionMenuOpen) {
        if (event.key === "ArrowDown") {
          event.preventDefault();
          setActiveMentionIndex((prev) => (prev + 1) % mentionOptions.length);
          return;
        }
        if (event.key === "ArrowUp") {
          event.preventDefault();
          setActiveMentionIndex(
            (prev) => (prev - 1 + mentionOptions.length) % mentionOptions.length,
          );
          return;
        }
        if ((event.key === "Enter" || event.key === "Tab") && !event.ctrlKey && !event.metaKey) {
          event.preventDefault();
          const chosen =
            mentionOptions[Math.min(activeMentionIndex, mentionOptions.length - 1)];
          if (chosen) {
            handleSelectMention(chosen);
          }
          return;
        }
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          setMentionDismissedAtText(draft);
          return;
        }
      }
      onBaseTextareaKeyDown(event);
    },
    [
      activeMentionIndex,
      draft,
      handleSelectMention,
      mentionMenuOpen,
      mentionOptions,
      onBaseTextareaKeyDown,
    ],
  );

  return {
    mentionListboxId,
    mentionMenuOpen,
    mentionOptions,
    activeMentionIndex,
    handleTextareaElement,
    handleDraftChange,
    handleCursorActivity,
    handleSelectMention,
    handleTextareaKeyDown,
  };
}

export interface UseRoomConversationFeedOptions {
  readonly roomId: string | null;
  readonly enabled?: boolean;
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
  readonly activePollMs?: number;
}

export interface RoomConversationFeedState {
  readonly contributions: readonly RoomContribution[];
  readonly turns: readonly RoomTurn[];
  readonly historyVisibleFromSeq: number;
  readonly loadedRoomId: string | null;
  readonly refresh: () => Promise<void>;
  readonly recordCreatedMessage: (result: {
    readonly contribution: RoomContribution;
    readonly turn?: unknown;
  }) => void;
}

function isTurnInFlight(turn: RoomTurn): boolean {
  return (
    turn.status === "queued" ||
    turn.status === "running" ||
    turn.status === "awaiting_approval"
  );
}

async function fetchValidatedFeedJson<T>(
  request: FetchImplementation,
  url: string,
  guard: (value: unknown) => value is T,
  signal?: AbortSignal,
): Promise<T | null> {
  const response = await request(url, {
    method: "GET",
    credentials: "same-origin",
    headers: {
      Accept: "application/json, application/problem+json",
    },
    signal,
  });
  if (!response.ok) {
    return null;
  }
  const raw = await readBoundedText(response, MAX_PAYLOAD_BYTES);
  const parsed = parseJsonObjectStrict(raw);
  if (!guard(parsed)) {
    return null;
  }
  return parsed;
}

export function useRoomMessageLoader(request: FetchImplementation, baseUrl = "/api/v1") {
  return useCallback((roomId: string, signal: AbortSignal) => fetchValidatedFeedJson(
    request, buildUrl(baseUrl, `rooms/${roomId}/messages?limit=200`), isRoomMessageListShape, signal,
  ), [baseUrl, request]);
}

export function useRoomConversationFeed({
  roomId,
  enabled = true,
  baseUrl = "/api/v1",
  fetchImplementation,
  activePollMs = 1500,
}: UseRoomConversationFeedOptions): RoomConversationFeedState {
  const nativeApi = useAccountApi();
  const request = useMemo(() => fetchImplementation ?? nativeApi?.request ?? globalThis.fetch.bind(globalThis),
    [fetchImplementation, nativeApi]);
  const loadMessages = useRoomMessageLoader(request, baseUrl);
  const [contributions, setContributions] = useState<readonly RoomContribution[]>([]);
  const [turns, setTurns] = useState<readonly RoomTurn[]>([]);
  const [historyVisibleFromSeq, setHistoryVisibleFromSeq] = useState(0);
  const [loadedRoomId, setLoadedRoomId] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const epochRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      epochRef.current += 1;
      abortRef.current?.abort();
    };
  }, []);

  const refresh = useCallback(async () => {
    if (!enabled || !roomId || !IDENTIFIER_PATTERN.test(roomId)) {
      return;
    }
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const capturedEpoch = epochRef.current;
    try {
      const [messageList, turnList] = await Promise.all([
        loadMessages(roomId, controller.signal).catch(() => null),
        fetchValidatedFeedJson(
          request,
          buildUrl(baseUrl, `rooms/${roomId}/turns?limit=100`),
          isRoomTurnListShape,
          controller.signal,
        ).catch(() => null),
      ]);

      if (!mountedRef.current || controller.signal.aborted || epochRef.current !== capturedEpoch) {
        return;
      }

      if (messageList && messageList.room_id === roomId) {
        setContributions(messageList.items);
        setHistoryVisibleFromSeq(messageList.history_visible_from_seq);
        setLoadedRoomId(roomId);
      }
      if (turnList && turnList.room_id === roomId) {
        setTurns(turnList.turns);
      }
    } catch {
      // Preserve current conversation state across transient network failures.
    }
  }, [baseUrl, enabled, loadMessages, request, roomId]);

  useEffect(() => {
    epochRef.current += 1;
    abortRef.current?.abort();
    setContributions([]);
    setTurns([]);
    setHistoryVisibleFromSeq(0);
    setLoadedRoomId(null);
    if (enabled && roomId) {
      void refresh();
    }
  }, [enabled, roomId, refresh]);

  const hasInFlightTurn = turns.some(isTurnInFlight);

  useEffect(() => {
    if (!enabled || !roomId || activePollMs <= 0) {
      return;
    }
    const intervalMs = hasInFlightTurn || nativeApi ? activePollMs : Math.max(activePollMs, 2000);
    const timer = setInterval(() => {
      void refresh();
    }, intervalMs);
    return () => clearInterval(timer);
  }, [activePollMs, enabled, hasInFlightTurn, nativeApi, refresh, roomId]);

  const recordCreatedMessage = useCallback(
    (result: { readonly contribution: RoomContribution; readonly turn?: unknown }) => {
      if (!enabled || !roomId || result.contribution.room_id !== roomId) {
        return;
      }
      setContributions((current) => {
        if (current.some((item) => item.contribution_id === result.contribution.contribution_id)) {
          return current;
        }
        return [...current, result.contribution];
      });
      if (isRoomTurnShape(result.turn) && result.turn.room_id === roomId) {
        const nextTurn = result.turn;
        setTurns((current) => {
          const existingIndex = current.findIndex((item) => item.turn_id === nextTurn.turn_id);
          if (existingIndex === -1) {
            return [...current, nextTurn];
          }
          const copy = [...current];
          copy[existingIndex] = nextTurn;
          return copy;
        });
      }
    },
    [enabled, roomId],
  );

  return {
    contributions,
    turns,
    historyVisibleFromSeq,
    loadedRoomId,
    refresh,
    recordCreatedMessage,
  };
}
