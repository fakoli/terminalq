import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  IDENTIFIER_PATTERN,
  createApiClient,
  hasJsonObjectWithoutDuplicateKeys,
  hasMediaType,
  isIdentifier,
  isRecord,
  isSafeIntegerAtLeast,
  isSafeProblemText,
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
const MAX_ROOM_PAYLOAD_BYTES = 1_000_000;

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
  ): Promise<RoomLifecycleResult>;
  promoteRoom(
    roomId: Identifier,
    request: RoomPromoteRequest,
    signal?: AbortSignal,
  ): Promise<RoomLifecycleResult>;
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

function assertIdentifier(value: string, label: string): Identifier {
  if (!IDENTIFIER_PATTERN.test(value)) {
    throw new RangeError(`Invalid ${label}`);
  }
  return value;
}

function buildUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, "")}/${path.replace(/^\//, "")}`;
}

async function readBoundedText(response: Response): Promise<string> {
  const text = await response.text();
  if (new TextEncoder().encode(text).byteLength > MAX_ROOM_PAYLOAD_BYTES) {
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
    rawPayload = await readBoundedText(response);
  } catch {
    return new ApiPayloadError();
  }

  if (response.status === 409) {
    try {
      const parsed = parseJsonObjectStrict(rawPayload);
      if (
        parsed.type === ROOM_CONFLICT_TYPE &&
        parsed.status === 409 &&
        typeof parsed.title === "string" &&
        typeof parsed.detail === "string" &&
        isSafeProblemText(parsed.detail) &&
        typeof parsed.code === "string" &&
        ROOM_CONFLICT_CODES.has(parsed.code) &&
        typeof parsed.instance === "string"
      ) {
        return new RoomConflictProblemError(
          parsed as unknown as RoomConflictProblem,
          parsed.code as RoomConflictCode,
        );
      }
    } catch {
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

function isUnreadCountsShape(value: unknown): value is UnreadCounts {
  return (
    isRecord(value) &&
    isSafeIntegerAtLeast(value.unread_replies, 0) &&
    isSafeIntegerAtLeast(value.unread_mentions, 0) &&
    isSafeIntegerAtLeast(value.unread_approvals, 0)
  );
}

function isRoomReadStateShape(value: unknown): value is RoomReadState {
  return (
    isRecord(value) &&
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
    isIdentifier(value.room_id) &&
    typeof value.title === "string" &&
    (value.profile === "night_wire" || value.profile === "general") &&
    isIdentifier(value.owner_principal_id) &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at)
  );
}

function isRoomPolicyShape(value: unknown): value is RoomPolicy {
  return (
    isRecord(value) &&
    (value.room_kind === "persistent" || value.room_kind === "temporary") &&
    (value.room_status === "active" ||
      value.room_status === "archived" ||
      value.room_status === "expired") &&
    isRecord(value.reply_policy) &&
    isRecord(value.execution_limits) &&
    isSafeIntegerAtLeast(value.policy_revision, 0) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    typeof value.durable_memory_enabled === "boolean" &&
    typeof value.backup_excluded === "boolean" &&
    typeof value.shared_human_rooms_enabled === "boolean"
  );
}

function isRoomDetailShape(value: unknown): value is RoomDetail {
  return (
    isRecord(value) &&
    isRoomCoreDescriptorShape(value.room) &&
    isRoomPolicyShape(value.policy) &&
    Array.isArray(value.members) &&
    isRecord(value.watermark) &&
    isSafeIntegerAtLeast(value.watermark.event_seq, 0) &&
    isRoomReadStateShape(value.unread) &&
    typeof value.updated_at === "string" &&
    isUtcTimestamp(value.updated_at)
  );
}

function isRoomLifecycleResultShape(value: unknown): value is RoomLifecycleResult {
  return (
    isRecord(value) &&
    isRoomCoreDescriptorShape(value.room) &&
    isRoomPolicyShape(value.policy) &&
    Array.isArray(value.cancelled_turn_ids) &&
    Array.isArray(value.cancelled_run_ids) &&
    Array.isArray(value.revoked_invitation_ids) &&
    typeof value.occurred_at === "string" &&
    isUtcTimestamp(value.occurred_at)
  );
}

function isRoomTombstoneShape(value: unknown): value is RoomTombstone {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    typeof value.expired_at === "string" &&
    isUtcTimestamp(value.expired_at) &&
    (value.purged_at === null ||
      (typeof value.purged_at === "string" && isUtcTimestamp(value.purged_at))) &&
    typeof value.policy_reason === "string"
  );
}

function isRoomMemberShape(value: unknown): value is RoomMember {
  return (
    isRecord(value) &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    (value.room_role === "owner" || value.room_role === "member" || value.room_role === "viewer") &&
    (value.status === "active" || value.status === "invited" || value.status === "removed") &&
    isSafeIntegerAtLeast(value.history_visible_from_seq, 0) &&
    typeof value.joined_at === "string" &&
    isUtcTimestamp(value.joined_at)
  );
}

function isRoomMemberListShape(value: unknown): value is RoomMemberList {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    Array.isArray(value.members) &&
    value.members.every(isRoomMemberShape)
  );
}

function isRoomMemberRemovalResultShape(value: unknown): value is RoomMemberRemovalResult {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.principal_id) &&
    typeof value.removed === "boolean" &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    isSafeIntegerAtLeast(value.room_revision, 0) &&
    Array.isArray(value.cancelled_turn_ids) &&
    Array.isArray(value.cancelled_run_ids) &&
    value.authorship_retained === true &&
    typeof value.removed_at === "string" &&
    isUtcTimestamp(value.removed_at)
  );
}

function isRoomInvitationShape(value: unknown): value is RoomInvitation {
  return (
    isRecord(value) &&
    isIdentifier(value.invitation_id) &&
    isIdentifier(value.room_id) &&
    typeof value.room_title === "string" &&
    typeof value.invitation_code === "string" &&
    isIdentifier(value.invitee_principal_id) &&
    (value.invitee_kind === "human" || value.invitee_kind === "bot") &&
    typeof value.invitee_display_name === "string" &&
    isIdentifier(value.invited_by_principal_id) &&
    (value.room_role === "member" || value.room_role === "viewer") &&
    (value.status === "pending" ||
      value.status === "accepted" ||
      value.status === "revoked" ||
      value.status === "expired") &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    isRecord(value.history_boundary) &&
    typeof value.included_context_summary === "string" &&
    typeof value.owner_confirmed_disclosure === "boolean" &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.expires_at === "string" &&
    isUtcTimestamp(value.expires_at)
  );
}

function isRoomInvitationListShape(value: unknown): value is RoomInvitationList {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    Array.isArray(value.invitations) &&
    value.invitations.every(isRoomInvitationShape)
  );
}

function isRoomInvitationPreviewShape(value: unknown): value is RoomInvitationPreview {
  return (
    isRecord(value) &&
    isRoomInvitationShape(value.invitation) &&
    value.personal_resource_access_granted === false &&
    value.private_publish_permission_granted === false &&
    typeof value.can_accept === "boolean"
  );
}

function isRoomInvitationAcceptResultShape(value: unknown): value is RoomInvitationAcceptResult {
  return (
    isRecord(value) &&
    isRoomInvitationShape(value.invitation) &&
    isRoomMemberShape(value.member) &&
    isIdentifier(value.room_id) &&
    isSafeIntegerAtLeast(value.roster_revision, 0) &&
    isSafeIntegerAtLeast(value.room_revision, 0)
  );
}

function isRoomDraftShape(value: unknown): value is RoomDraft {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    isIdentifier(value.principal_id) &&
    typeof value.body === "string" &&
    isRecord(value.addressing) &&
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

function isRoomPresenceSnapshotShape(value: unknown): value is RoomPresenceSnapshot {
  return (
    isRecord(value) &&
    isIdentifier(value.room_id) &&
    value.durable === false &&
    Array.isArray(value.human_presence) &&
    Array.isArray(value.bot_availability) &&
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

    const rawPayload = await readBoundedText(response);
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
      return requestJson(
        `rooms/${id}/renew`,
        { method: "POST", body, signal },
        isRoomLifecycleResultShape,
      );
    },

    async promoteRoom(roomId, body, signal) {
      const id = assertIdentifier(roomId, "room identifier");
      return requestJson(
        `rooms/${id}/promote`,
        { method: "POST", body, signal },
        isRoomLifecycleResultShape,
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

    async removeMember(roomId, principalId, signal) {
      const rId = assertIdentifier(roomId, "room identifier");
      const pId = assertIdentifier(principalId, "principal identifier");
      return requestJson(
        `rooms/${rId}/members/${pId}`,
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
