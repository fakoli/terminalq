import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  IDENTIFIER_PATTERN,
  UTF8_ENCODER,
  createApiClient,
  hasAllowedKeys,
  hasExactKeys,
  hasJsonObjectWithoutDuplicateKeys,
  hasMediaType,
  isIdentifier,
  isRecord,
  isSafeIntegerAtLeast,
  isUtcTimestamp,
  parseProblemText,
  PROBLEM_MEDIA_TYPE,
  type ApiClientOptions,
  type ContractSchemas,
  type FetchImplementation,
  type Identifier,
  type RoomList,
  type RoomSummary,
  type Timestamp,
} from "./client";

export type {
  ApiClientOptions,
  FetchImplementation,
  Identifier,
  RoomList,
  RoomSummary,
  Timestamp,
};

export type IdempotencyKey = ContractSchemas["IdempotencyKey"];
export type RoomKind = ContractSchemas["RoomKind"];
export type RoomStatus = ContractSchemas["RoomStatus"];
export type RoomMembershipRole = ContractSchemas["RoomMembershipRole"];
export type RoomReplyPolicyMode = ContractSchemas["RoomReplyPolicyMode"];
export type RoomReplyPolicy = ContractSchemas["RoomReplyPolicy"];
export type RoomExecutionLimits = ContractSchemas["RoomExecutionLimits"];
export type TemporaryRoomRetention = ContractSchemas["TemporaryRoomRetention"];
export type RoomPolicy = ContractSchemas["RoomPolicy"];
export type UnreadCounts = ContractSchemas["UnreadCounts"];
export type BotAvailabilityStatus = ContractSchemas["BotAvailabilityStatus"];
export type HumanPresenceStatus = ContractSchemas["HumanPresenceStatus"];
export type RoomCreateRequest = ContractSchemas["RoomCreateRequest"];
export type RoomUpdateRequest = ContractSchemas["RoomUpdateRequest"];
export type RoomArchiveRequest = ContractSchemas["RoomArchiveRequest"];
export type RoomRenewRequest = ContractSchemas["RoomRenewRequest"];
export type RoomPromoteRequest = ContractSchemas["RoomPromoteRequest"];
export type RoomCoreDescriptor = ContractSchemas["RoomCoreDescriptor"];
export type RoomDetail = ContractSchemas["RoomDetail"];
export type RoomLifecycleResult = ContractSchemas["RoomLifecycleResult"];
export type RoomTombstone = ContractSchemas["RoomTombstone"];
export type HistoryBoundary = ContractSchemas["HistoryBoundary"];
export type BotCapabilityDisclosure = ContractSchemas["BotCapabilityDisclosure"];
export type RoomMember = ContractSchemas["RoomMember"];
export type RoomMemberList = ContractSchemas["RoomMemberList"];
export type RoomMemberUpdateRequest = ContractSchemas["RoomMemberUpdateRequest"];
export type RoomMemberRemovalResult = ContractSchemas["RoomMemberRemovalResult"];
export type RoomInvitationStatus = ContractSchemas["RoomInvitationStatus"];
export type RoomInvitation = ContractSchemas["RoomInvitation"];
export type RoomInvitationList = ContractSchemas["RoomInvitationList"];
export type RoomInvitationCreateRequest = ContractSchemas["RoomInvitationCreateRequest"];
export type RoomInvitationRevokeRequest = ContractSchemas["RoomInvitationRevokeRequest"];
export type RoomInvitationPreview = ContractSchemas["RoomInvitationPreview"];
export type RoomInvitationAcceptRequest = ContractSchemas["RoomInvitationAcceptRequest"];
export type RoomInvitationAcceptResult = ContractSchemas["RoomInvitationAcceptResult"];
export type AddressingMode = ContractSchemas["AddressingMode"];
export type AddressingSelection = ContractSchemas["AddressingSelection"];
export type RoomReadState = ContractSchemas["RoomReadState"];
export type RoomReadStateUpdateRequest = ContractSchemas["RoomReadStateUpdateRequest"];
export type RoomDraft = ContractSchemas["RoomDraft"];
export type RoomDraftResponse = ContractSchemas["RoomDraftResponse"];
export type RoomDraftUpsertRequest = ContractSchemas["RoomDraftUpsertRequest"];
export type RoomDraftDeleteResult = ContractSchemas["RoomDraftDeleteResult"];
export type HumanPresenceEntry = ContractSchemas["HumanPresenceEntry"];
export type BotAvailabilityEntry = ContractSchemas["BotAvailabilityEntry"];
export type RoomPresenceSnapshot = ContractSchemas["RoomPresenceSnapshot"];
export type RoomPresenceUpdateRequest = ContractSchemas["RoomPresenceUpdateRequest"];
export type RoomConflictProblem = ContractSchemas["RoomConflictProblem"];

export type RoomConflictCode = NonNullable<RoomConflictProblem["code"]>;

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
const INVITATION_CODE_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_-]{7,63}$/;
const MAX_ROOM_PAYLOAD_BYTES = 1_000_000;
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;

export class RoomConflictProblemError extends ApiResponseError {
  readonly problem: Readonly<RoomConflictProblem>;
  readonly problemType: string;
  readonly title: string;
  readonly detail: string;
  readonly code: RoomConflictCode;
  readonly instance: string;
  readonly isConflict = true;

  constructor(problem: RoomConflictProblem, code: RoomConflictCode) {
    super(409, problem.detail);
    this.name = "RoomConflictProblemError";
    this.problem = Object.freeze({ ...problem, code });
    this.problemType = problem.type;
    this.title = problem.title;
    this.detail = problem.detail;
    this.code = code;
    this.instance = problem.instance;
  }
}

export function isRoomConflictProblemError(error: unknown): error is RoomConflictProblemError {
  return error instanceof RoomConflictProblemError;
}

export interface RoomsApiClient {
  listRooms(signal?: AbortSignal): Promise<RoomList>;
  createRoom(request: RoomCreateRequest, signal?: AbortSignal): Promise<RoomDetail>;
  getRoom(roomId: Identifier, signal?: AbortSignal): Promise<RoomDetail>;
  updateRoom(
    roomId: Identifier,
    request: RoomUpdateRequest,
    signal?: AbortSignal,
  ): Promise<RoomDetail>;
  archiveRoom(
    roomId: Identifier,
    request: RoomArchiveRequest,
    signal?: AbortSignal,
  ): Promise<RoomLifecycleResult>;
  renewRoom(
    roomId: Identifier,
    request: RoomRenewRequest,
    signal?: AbortSignal,
  ): Promise<RoomDetail>;
  promoteRoom(
    roomId: Identifier,
    request: RoomPromoteRequest,
    signal?: AbortSignal,
  ): Promise<RoomDetail>;
  getRoomTombstone(roomId: Identifier, signal?: AbortSignal): Promise<RoomTombstone>;
  listMembers(roomId: Identifier, signal?: AbortSignal): Promise<RoomMemberList>;
  updateMember(
    roomId: Identifier,
    principalId: Identifier,
    request: RoomMemberUpdateRequest,
    signal?: AbortSignal,
  ): Promise<RoomMember>;
  removeMember(
    roomId: Identifier,
    principalId: Identifier,
    signal?: AbortSignal,
    expectedRosterRevision?: number,
  ): Promise<RoomMemberRemovalResult>;
  listInvitations(roomId: Identifier, signal?: AbortSignal): Promise<RoomInvitationList>;
  createInvitation(
    roomId: Identifier,
    request: RoomInvitationCreateRequest,
    signal?: AbortSignal,
  ): Promise<RoomInvitation>;
  revokeInvitation(
    roomId: Identifier,
    invitationId: Identifier,
    request: RoomInvitationRevokeRequest,
    signal?: AbortSignal,
  ): Promise<RoomInvitation>;
  getInvitationPreview(
    invitationId: Identifier,
    signal?: AbortSignal,
  ): Promise<RoomInvitationPreview>;
  acceptInvitation(
    invitationId: Identifier,
    request: RoomInvitationAcceptRequest,
    signal?: AbortSignal,
  ): Promise<RoomInvitationAcceptResult>;
  getReadState(roomId: Identifier, signal?: AbortSignal): Promise<RoomReadState>;
  updateReadState(
    roomId: Identifier,
    request: RoomReadStateUpdateRequest,
    signal?: AbortSignal,
  ): Promise<RoomReadState>;
  getDraft(roomId: Identifier, signal?: AbortSignal): Promise<RoomDraftResponse>;
  upsertDraft(
    roomId: Identifier,
    request: RoomDraftUpsertRequest,
    signal?: AbortSignal,
  ): Promise<RoomDraft>;
  deleteDraft(roomId: Identifier, signal?: AbortSignal): Promise<RoomDraftDeleteResult>;
  getPresence(roomId: Identifier, signal?: AbortSignal): Promise<RoomPresenceSnapshot>;
  updatePresence(
    roomId: Identifier,
    request: RoomPresenceUpdateRequest,
    signal?: AbortSignal,
  ): Promise<RoomPresenceSnapshot>;
}

// An invitation can stay open while another person joins. Read the guard at
// submission time without changing the chosen recipient, role or history.
export async function inviteWithCurrentRoster(
  client: Pick<RoomsApiClient, "listMembers" | "createInvitation">,
  roomId: Identifier,
  request: RoomInvitationCreateRequest,
): Promise<RoomInvitation> {
  async function currentRevision() {
    const roster = await client.listMembers(roomId);
    if (roster.room_id !== roomId ||
        !isSafeIntegerAtLeast(roster.roster_revision, request.expected_roster_revision ?? 0)) {
      throw new ApiPayloadError();
    }
    return roster.roster_revision;
  }

  const revision = await currentRevision();
  try {
    return await client.createInvitation(roomId, { ...request, expected_roster_revision: revision });
  } catch (error) {
    // Only this rejection proves the write lost a race and did not commit.
    // Do not replay an ambiguous failure, or repeat the bot acceptance step.
    if (!isRoomConflictProblemError(error) || error.code !== "stale_roster_revision") throw error;
    const latest = await currentRevision();
    if (latest <= revision) throw error;
    return client.createInvitation(roomId, { ...request, expected_roster_revision: latest });
  }
}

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

async function readBoundedText(
  response: Response,
  maxBytes: number = MAX_ROOM_PAYLOAD_BYTES,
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

function isBoundedString(value: unknown, min: number, max: number): value is string {
  return typeof value === "string" && value.length >= min && value.length <= max;
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((entry) => typeof entry === "string");
}

function isBoundedStringArray(value: unknown, min: number, max: number): value is string[] {
  return Array.isArray(value) && value.every((entry) => isBoundedString(entry, min, max));
}

function isIdentifierArray(value: unknown): value is Identifier[] {
  return Array.isArray(value) && value.every(isIdentifier);
}

function isNullableUtcTimestamp(value: unknown): boolean {
  return value === undefined || value === null || (typeof value === "string" && isUtcTimestamp(value));
}

function isSafeIntInRange(value: unknown, min: number, max: number): value is number {
  return isSafeIntegerAtLeast(value, min) && value <= max;
}

function isBotAvailabilityStatusValue(value: unknown): value is BotAvailabilityStatus {
  return (
    value === "available" ||
    value === "queued" ||
    value === "working" ||
    value === "awaiting_approval" ||
    value === "paused" ||
    value === "unavailable"
  );
}

function isHumanPresenceStatusValue(value: unknown): value is HumanPresenceStatus {
  return value === "online" || value === "away";
}

function isUnreadCountsShape(value: unknown): value is UnreadCounts {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["unread_replies", "unread_mentions", "unread_approvals"]) &&
    isSafeIntegerAtLeast(value.unread_replies, 0) &&
    isSafeIntegerAtLeast(value.unread_mentions, 0) &&
    isSafeIntegerAtLeast(value.unread_approvals, 0)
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

function isRoomReplyPolicyShape(value: unknown): value is RoomReplyPolicy {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      ["mode", "allow_broadcast", "allow_handoffs"],
      ["coordinator_principal_id"],
    )
  ) {
    return false;
  }
  if (value.mode !== "explicit_only" && value.mode !== "coordinator_opt_in") {
    return false;
  }
  if (typeof value.allow_broadcast !== "boolean" || typeof value.allow_handoffs !== "boolean") {
    return false;
  }
  if (value.mode === "coordinator_opt_in") {
    return isIdentifier(value.coordinator_principal_id);
  }
  return value.coordinator_principal_id === undefined || value.coordinator_principal_id === null;
}

function isRoomExecutionLimitsShape(value: unknown): value is RoomExecutionLimits {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "max_active_turns_per_bot",
      "max_bot_replies_per_message",
      "max_handoff_hops",
      "max_runs_per_turn",
      "max_tool_calls_per_turn",
      "token_budget",
      "run_timeout_seconds",
    ]) &&
    isSafeIntInRange(value.max_active_turns_per_bot, 1, 1) &&
    isSafeIntInRange(value.max_bot_replies_per_message, 1, 3) &&
    isSafeIntInRange(value.max_handoff_hops, 0, 2) &&
    isSafeIntInRange(value.max_runs_per_turn, 1, 12) &&
    isSafeIntInRange(value.max_tool_calls_per_turn, 0, 64) &&
    isSafeIntInRange(value.token_budget, 256, 200000) &&
    isSafeIntInRange(value.run_timeout_seconds, 5, 60)
  );
}

function isTemporaryRoomRetentionShape(value: unknown): value is TemporaryRoomRetention {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "ttl_hours",
      "purge_within_minutes",
      "durable_memory_enabled",
      "backup_excluded",
      "tombstone_retained",
      "retention_notice",
    ]) &&
    isSafeIntInRange(value.ttl_hours, 1, 168) &&
    isSafeIntInRange(value.purge_within_minutes, 1, 60) &&
    typeof value.durable_memory_enabled === "boolean" &&
    typeof value.backup_excluded === "boolean" &&
    value.tombstone_retained === true &&
    typeof value.retention_notice === "string" &&
    value.retention_notice.length >= 1 &&
    value.retention_notice.length <= 500
  );
}

function isRoomReadStateShape(value: unknown): value is RoomReadState {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["room_id", "principal_id", "last_read_seq", "unread_counts", "revision", "updated_at"],
      ["reading_position_contribution_id"],
    ) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.principal_id) &&
    isSafeIntegerAtLeast(value.last_read_seq, 0) &&
    (value.reading_position_contribution_id === undefined ||
      value.reading_position_contribution_id === null ||
      isIdentifier(value.reading_position_contribution_id)) &&
    isUnreadCountsShape(value.unread_counts) &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isRoomCoreDescriptorShape(value: unknown): value is RoomCoreDescriptor {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["room_id", "title", "profile", "owner_principal_id", "revision", "created_at"],
      ["room_role", "purpose"],
    ) &&
    isIdentifier(value.room_id) &&
    typeof value.title === "string" &&
    value.title.trim().length > 0 &&
    (value.profile === "night_wire" || value.profile === "general") &&
    isIdentifier(value.owner_principal_id) &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    (value.room_role === undefined ||
      value.room_role === "owner" ||
      value.room_role === "member" ||
      value.room_role === "viewer") &&
    (value.purpose === undefined || value.purpose === null || typeof value.purpose === "string")
  );
}

function isRoomPolicyShape(value: unknown): value is RoomPolicy {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "room_kind",
        "room_status",
        "reply_policy",
        "execution_limits",
        "policy_revision",
        "roster_revision",
        "durable_memory_enabled",
        "backup_excluded",
        "shared_human_rooms_enabled",
      ],
      ["expires_at", "archived_at", "temporary_retention"],
    ) &&
    (value.room_kind === "persistent" || value.room_kind === "temporary") &&
    (value.room_status === "active" ||
      value.room_status === "archived" ||
      value.room_status === "expired") &&
    isRoomReplyPolicyShape(value.reply_policy) &&
    isRoomExecutionLimitsShape(value.execution_limits) &&
    isSafeIntegerAtLeast(value.policy_revision, 0) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    typeof value.durable_memory_enabled === "boolean" &&
    typeof value.backup_excluded === "boolean" &&
    typeof value.shared_human_rooms_enabled === "boolean" &&
    isNullableUtcTimestamp(value.expires_at) &&
    isNullableUtcTimestamp(value.archived_at) &&
    (value.temporary_retention === undefined ||
      isTemporaryRoomRetentionShape(value.temporary_retention))
  );
}

function isBotCapabilityDisclosureShape(value: unknown): value is BotCapabilityDisclosure {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "operator_name",
      "processing_destination",
      "requested_capabilities",
      "effective_permissions",
      "personal_resource_access_granted",
      "private_publish_permission_granted",
    ]) &&
    isBoundedString(value.operator_name, 1, 120) &&
    value.operator_name.trim().length > 0 &&
    isBoundedString(value.processing_destination, 1, 160) &&
    value.processing_destination.trim().length > 0 &&
    isBoundedStringArray(value.requested_capabilities, 1, 80) &&
    isBoundedStringArray(value.effective_permissions, 1, 80) &&
    value.personal_resource_access_granted === false &&
    value.private_publish_permission_granted === false
  );
}

function isHistoryBoundaryShape(value: unknown): value is HistoryBoundary {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["mode", "visible_from_seq", "summary"],
      ["visible_through_seq"],
    ) &&
    (value.mode === "future_only" || value.mode === "explicit_range") &&
    isSafeIntegerAtLeast(value.visible_from_seq, 0) &&
    (value.visible_through_seq === undefined ||
      value.visible_through_seq === null ||
      isSafeIntegerAtLeast(value.visible_through_seq, 0)) &&
    isBoundedString(value.summary, 1, 240)
  );
}

function isRoomMemberShape(value: unknown): value is RoomMember {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "principal_id",
        "kind",
        "display_name",
        "room_role",
        "status",
        "history_visible_from_seq",
        "joined_at",
      ],
      [
        "handle",
        "removed_at",
        "specialty",
        "availability_status",
        "availability_label",
        "bot_disclosure",
      ],
    )
  ) {
    return false;
  }
  if (
    !isIdentifier(value.principal_id) ||
    (value.kind !== "human" && value.kind !== "bot") ||
    typeof value.display_name !== "string" ||
    value.display_name.trim().length === 0 ||
    (value.handle !== undefined && typeof value.handle !== "string") ||
    (value.room_role !== "owner" && value.room_role !== "member" && value.room_role !== "viewer") ||
    (value.status !== "active" && value.status !== "invited" && value.status !== "removed") ||
    !isSafeIntegerAtLeast(value.history_visible_from_seq, 0) ||
    typeof value.joined_at !== "string" ||
    !isUtcTimestamp(value.joined_at) ||
    !isNullableUtcTimestamp(value.removed_at) ||
    (value.specialty !== undefined && value.specialty !== null && typeof value.specialty !== "string")
  ) {
    return false;
  }
  if (value.kind === "bot") {
    if (value.room_role === "owner") {
      return false;
    }
    if (!isBotCapabilityDisclosureShape(value.bot_disclosure)) {
      return false;
    }
    if (
      value.availability_status !== undefined &&
      !isBotAvailabilityStatusValue(value.availability_status)
    ) {
      return false;
    }
    if (
      value.availability_label !== undefined &&
      value.availability_label !== null &&
      typeof value.availability_label !== "string"
    ) {
      return false;
    }
    return true;
  }
  // Human members must not carry bot-only disclosure or availability fields.
  return (
    value.bot_disclosure === undefined &&
    value.availability_status === undefined &&
    value.availability_label === undefined
  );
}

function isRoomDetailShape(value: unknown): value is RoomDetail {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["room", "policy", "members", "watermark", "unread", "updated_at"]) &&
    isRoomCoreDescriptorShape(value.room) &&
    isRoomPolicyShape(value.policy) &&
    Array.isArray(value.members) &&
    value.members.every(isRoomMemberShape) &&
    isWatermarkShape(value.watermark) &&
    isRoomReadStateShape(value.unread) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isRoomLifecycleResultShape(value: unknown): value is RoomLifecycleResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "room",
      "policy",
      "cancelled_turn_ids",
      "cancelled_run_ids",
      "revoked_invitation_ids",
      "occurred_at",
    ]) &&
    isRoomCoreDescriptorShape(value.room) &&
    isRoomPolicyShape(value.policy) &&
    isIdentifierArray(value.cancelled_turn_ids) &&
    isIdentifierArray(value.cancelled_run_ids) &&
    isIdentifierArray(value.revoked_invitation_ids) &&
    typeof value.occurred_at === "string" &&
    isUtcTimestamp(value.occurred_at)
  );
}

function isRoomTombstoneShape(value: unknown): value is RoomTombstone {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["room_id", "expired_at", "purged_at", "policy_reason"]) &&
    isIdentifier(value.room_id) &&
    typeof value.expired_at === "string" &&
    isUtcTimestamp(value.expired_at) &&
    (value.purged_at === null ||
      (typeof value.purged_at === "string" && isUtcTimestamp(value.purged_at))) &&
    isBoundedString(value.policy_reason, 1, 240)
  );
}

function isRoomMemberListShape(value: unknown): value is RoomMemberList {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["room_id", "roster_revision", "members"]) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    Array.isArray(value.members) &&
    value.members.every(isRoomMemberShape)
  );
}

function isRoomMemberRemovalResultShape(value: unknown): value is RoomMemberRemovalResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "room_id",
      "principal_id",
      "removed",
      "roster_revision",
      "room_revision",
      "cancelled_turn_ids",
      "cancelled_run_ids",
      "authorship_retained",
      "removed_at",
    ]) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.principal_id) &&
    typeof value.removed === "boolean" &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    isSafeIntegerAtLeast(value.room_revision, 0) &&
    isIdentifierArray(value.cancelled_turn_ids) &&
    isIdentifierArray(value.cancelled_run_ids) &&
    value.authorship_retained === true &&
    typeof value.removed_at === "string" &&
    isUtcTimestamp(value.removed_at)
  );
}

function isRoomInvitationShape(value: unknown): value is RoomInvitation {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "invitation_id",
        "room_id",
        "room_title",
        "invitation_code",
        "invitee_principal_id",
        "invitee_kind",
        "invitee_display_name",
        "invited_by_principal_id",
        "room_role",
        "status",
        "revision",
        "history_boundary",
        "included_context_summary",
        "owner_confirmed_disclosure",
        "created_at",
        "expires_at",
      ],
      ["bot_disclosure", "resolved_at"],
    )
  ) {
    return false;
  }
  if (
    !isIdentifier(value.invitation_id) ||
    !isIdentifier(value.room_id) ||
    typeof value.room_title !== "string" ||
    value.room_title.trim().length === 0 ||
    typeof value.invitation_code !== "string" ||
    !INVITATION_CODE_PATTERN.test(value.invitation_code) ||
    !isIdentifier(value.invitee_principal_id) ||
    (value.invitee_kind !== "human" && value.invitee_kind !== "bot") ||
    typeof value.invitee_display_name !== "string" ||
    value.invitee_display_name.length < 1 ||
    !isIdentifier(value.invited_by_principal_id) ||
    (value.room_role !== "member" && value.room_role !== "viewer") ||
    (value.status !== "pending" &&
      value.status !== "accepted" &&
      value.status !== "revoked" &&
      value.status !== "expired") ||
    !isSafeIntegerAtLeast(value.revision, 1) ||
    !isHistoryBoundaryShape(value.history_boundary) ||
    !isBoundedString(value.included_context_summary, 1, 400) ||
    typeof value.owner_confirmed_disclosure !== "boolean" ||
    typeof value.created_at !== "string" ||
    !isUtcTimestamp(value.created_at) ||
    typeof value.expires_at !== "string" ||
    !isUtcTimestamp(value.expires_at) ||
    !isNullableUtcTimestamp(value.resolved_at)
  ) {
    return false;
  }
  if (value.invitee_kind === "bot") {
    return (
      value.owner_confirmed_disclosure === true &&
      isBotCapabilityDisclosureShape(value.bot_disclosure)
    );
  }
  return value.bot_disclosure === undefined;
}

function isRoomInvitationListShape(value: unknown): value is RoomInvitationList {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["room_id", "invitations"]) &&
    isIdentifier(value.room_id) &&
    Array.isArray(value.invitations) &&
    value.invitations.every(isRoomInvitationShape)
  );
}

function isRoomInvitationPreviewShape(value: unknown): value is RoomInvitationPreview {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "invitation",
        "personal_resource_access_granted",
        "private_publish_permission_granted",
        "can_accept",
      ],
      ["unavailable_reason"],
    ) &&
    isRoomInvitationShape(value.invitation) &&
    value.personal_resource_access_granted === false &&
    value.private_publish_permission_granted === false &&
    typeof value.can_accept === "boolean" &&
    (value.unavailable_reason === undefined ||
      value.unavailable_reason === null ||
      typeof value.unavailable_reason === "string")
  );
}

function isRoomInvitationAcceptResultShape(value: unknown): value is RoomInvitationAcceptResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "invitation",
      "member",
      "room_id",
      "roster_revision",
      "room_revision",
    ]) &&
    isRoomInvitationShape(value.invitation) &&
    isRoomMemberShape(value.member) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    isSafeIntegerAtLeast(value.room_revision, 0)
  );
}

function isAddressingSelectionShape(value: unknown): value is AddressingSelection {
  return (
    isRecord(value) &&
    (value.mode === "default_policy" ||
      value.mode === "explicit_selection" ||
      value.mode === "broadcast") &&
    (value.selected_principal_ids === undefined ||
      isIdentifierArray(value.selected_principal_ids)) &&
    (value.mention_handles === undefined || isStringArray(value.mention_handles)) &&
    (value.broadcast_confirmed === undefined || typeof value.broadcast_confirmed === "boolean") &&
    (value.desk_convened === undefined || typeof value.desk_convened === "boolean") &&
    (value.humans_only === undefined || typeof value.humans_only === "boolean")
  );
}

function isRoomDraftShape(value: unknown): value is RoomDraft {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.principal_id) &&
    typeof value.body === "string" &&
    (value.parent_contribution_id === undefined ||
      value.parent_contribution_id === null ||
      isIdentifier(value.parent_contribution_id)) &&
    isAddressingSelectionShape(value.addressing) &&
    (value.starter_id === undefined ||
      value.starter_id === null ||
      typeof value.starter_id === "string") &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isRoomDraftResponseShape(value: unknown): value is RoomDraftResponse {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.principal_id) &&
    (value.draft === null || isRoomDraftShape(value.draft))
  );
}

function isRoomDraftDeleteResultShape(value: unknown): value is RoomDraftDeleteResult {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.principal_id) &&
    typeof value.cleared === "boolean"
  );
}

function isHumanPresenceEntryShape(value: unknown): value is HumanPresenceEntry {
  return (
    isRecord(value) &&
    isIdentifier(value.principal_id) &&
    typeof value.display_name === "string" &&
    isHumanPresenceStatusValue(value.status) &&
    typeof value.typing === "boolean" &&
    typeof value.last_seen_at === "string" &&
    isUtcTimestamp(value.last_seen_at)
  );
}

function isBotAvailabilityEntryShape(value: unknown): value is BotAvailabilityEntry {
  return (
    isRecord(value) &&
    isIdentifier(value.principal_id) &&
    typeof value.display_name === "string" &&
    isBotAvailabilityStatusValue(value.availability_status) &&
    typeof value.status_text === "string" &&
    (value.active_turn_id === undefined ||
      value.active_turn_id === null ||
      isIdentifier(value.active_turn_id)) &&
    (value.active_run_id === undefined ||
      value.active_run_id === null ||
      isIdentifier(value.active_run_id)) &&
    isSafeIntegerAtLeast(value.queued_turns, 0)
  );
}

function isRoomPresenceSnapshotShape(value: unknown): value is RoomPresenceSnapshot {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    value.durable === false &&
    Array.isArray(value.human_presence) &&
    value.human_presence.every(isHumanPresenceEntryShape) &&
    Array.isArray(value.bot_availability) &&
    value.bot_availability.every(isBotAvailabilityEntryShape) &&
    typeof value.captured_at === "string" &&
    isUtcTimestamp(value.captured_at)
  );
}

export function createRoomsApiClient(options: ApiClientOptions = {}): RoomsApiClient {
  const baseUrl = options.baseUrl ?? "/api/v1";
  const request: FetchImplementation =
    options.fetchImplementation ?? globalThis.fetch.bind(globalThis);
  const baseClient = createApiClient({ baseUrl, fetchImplementation: request });

  async function requestJson<T>(
    path: string,
    init: {
      readonly method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
      readonly body?: unknown;
      readonly signal?: AbortSignal;
    },
    guard: (value: unknown) => value is T,
  ): Promise<T> {
    const headers: Record<string, string> = {
      Accept: "application/json, application/problem+json",
    };
    const fetchInit: RequestInit = {
      method: init.method,
      credentials: "same-origin",
      headers,
      signal: init.signal,
    };
    if (init.body !== undefined) {
      headers["Content-Type"] = "application/json";
      fetchInit.body = JSON.stringify(init.body);
    }

    const response = await request(buildUrl(baseUrl, path), fetchInit);
    if (!response.ok) {
      throw await parseErrorResponse(response);
    }

    const rawPayload = await readBoundedText(response, MAX_ROOM_PAYLOAD_BYTES);
    const parsed = parseJsonObjectStrict(rawPayload);
    if (!guard(parsed)) {
      throw new ApiPayloadError();
    }
    return parsed;
  }

  return {
    async listRooms(signal) {
      return baseClient.listRooms(signal);
    },

    async createRoom(body, signal) {
      return requestJson("rooms", { method: "POST", body, signal }, isRoomDetailShape);
    },

    async getRoom(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(`rooms/${id}`, { method: "GET", signal }, isRoomDetailShape);
    },

    async updateRoom(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(`rooms/${id}`, { method: "PATCH", body, signal }, isRoomDetailShape);
    },

    async archiveRoom(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/archive`,
        { method: "POST", body, signal },
        isRoomLifecycleResultShape,
      );
    },

    async renewRoom(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(`rooms/${id}/renew`, { method: "POST", body, signal }, isRoomDetailShape);
    },

    async promoteRoom(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/promote`,
        { method: "POST", body, signal },
        isRoomDetailShape,
      );
    },

    async getRoomTombstone(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/tombstone`,
        { method: "GET", signal },
        isRoomTombstoneShape,
      );
    },

    async listMembers(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/members`,
        { method: "GET", signal },
        isRoomMemberListShape,
      );
    },

    async updateMember(roomId, principalId, body, signal) {
      const rId = assertIdentifier(roomId, "room identifier");
      const pId = assertIdentifier(principalId, "principal identifier");
      return requestJson(
        `rooms/${rId}/members/${pId}`,
        { method: "PATCH", body, signal },
        isRoomMemberShape,
      );
    },

    async removeMember(roomId, principalId, signal, expectedRosterRevision) {
      const rId = assertIdentifier(roomId, "room identifier");
      const pId = assertIdentifier(principalId, "principal identifier");
      return requestJson(
        `rooms/${rId}/members/${pId}` +
          (expectedRosterRevision === undefined ? "" : `?expected_roster_revision=${expectedRosterRevision}`),
        { method: "DELETE", signal },
        isRoomMemberRemovalResultShape,
      );
    },

    async listInvitations(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/invitations`,
        { method: "GET", signal },
        isRoomInvitationListShape,
      );
    },

    async createInvitation(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/invitations`,
        { method: "POST", body, signal },
        isRoomInvitationShape,
      );
    },

    async revokeInvitation(roomId, invitationId, body, signal) {
      const rId = assertIdentifier(roomId, "room identifier");
      const iId = assertIdentifier(invitationId, "invitation identifier");
      return requestJson(
        `rooms/${rId}/invitations/${iId}/revoke`,
        { method: "POST", body, signal },
        isRoomInvitationShape,
      );
    },

    async getInvitationPreview(invitationId, signal) {
      const iId = assertIdentifier(invitationId, "invitation identifier");
      return requestJson(
        `invitations/${iId}`,
        { method: "GET", signal },
        isRoomInvitationPreviewShape,
      );
    },

    async acceptInvitation(invitationId, body, signal) {
      const iId = assertIdentifier(invitationId, "invitation identifier");
      return requestJson(
        `invitations/${iId}/accept`,
        { method: "POST", body, signal },
        isRoomInvitationAcceptResultShape,
      );
    },

    async getReadState(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/read-state`,
        { method: "GET", signal },
        isRoomReadStateShape,
      );
    },

    async updateReadState(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/read-state`,
        { method: "PUT", body, signal },
        isRoomReadStateShape,
      );
    },

    async getDraft(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/draft`,
        { method: "GET", signal },
        isRoomDraftResponseShape,
      );
    },

    async upsertDraft(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(`rooms/${id}/draft`, { method: "PUT", body, signal }, isRoomDraftShape);
    },

    async deleteDraft(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/draft`,
        { method: "DELETE", signal },
        isRoomDraftDeleteResultShape,
      );
    },

    async getPresence(roomId, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/presence`,
        { method: "GET", signal },
        isRoomPresenceSnapshotShape,
      );
    },

    async updatePresence(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/presence`,
        { method: "PUT", body, signal },
        isRoomPresenceSnapshotShape,
      );
    },
  };
}
