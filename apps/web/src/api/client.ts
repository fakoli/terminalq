import type { components, operations, paths } from "./schema";

export type { components, operations, paths };
export type ContractSchemas = components["schemas"];
export type ContractOperations = operations;
export type ContractPaths = paths;

export type Identifier = ContractSchemas["Identifier"];
export type Timestamp = ContractSchemas["Timestamp"];
export type Health = ContractSchemas["Health"];
export type BootstrapRequest = ContractSchemas["BootstrapRequest"];
export type PrincipalSummary = ContractSchemas["PrincipalSummary"];
export type Principal = ContractSchemas["Principal"];
export type Session = ContractSchemas["Session"];
export type RoomDescriptor = ContractSchemas["RoomDescriptor"];
export type Participant = ContractSchemas["Participant"];
export type Watermark = ContractSchemas["Watermark"];
export type DissentItem = ContractSchemas["DissentItem"];
export type EvidenceItem = ContractSchemas["EvidenceItem"];
export type FilingStep = ContractSchemas["FilingStep"];
export type FilingProgress = ContractSchemas["FilingProgress"];
export type DispatchSummary = ContractSchemas["DispatchSummary"];
export type Contribution = ContractSchemas["Contribution"];
export type BriefingArtifact = ContractSchemas["BriefingArtifact"];
export type MandateCap = ContractSchemas["MandateCap"];
export type MandateTarget = ContractSchemas["MandateTarget"];
export type MandateArtifact = ContractSchemas["MandateArtifact"];
export type Position = ContractSchemas["Position"];
export type BookTotals = ContractSchemas["BookTotals"];
export type BookArtifact = ContractSchemas["BookArtifact"];
export type LedgerEntry = ContractSchemas["LedgerEntry"];
export type LedgerArtifact = ContractSchemas["LedgerArtifact"];
export type VerdictArtifact = ContractSchemas["VerdictArtifact"];
export type WatchlistItem = ContractSchemas["WatchlistItem"];
export type WatchlistArtifact = ContractSchemas["WatchlistArtifact"];
export type Artifact = ContractSchemas["Artifact"];
export type SnapshotCounts = ContractSchemas["SnapshotCounts"];
export type RoomSnapshot = ContractSchemas["RoomSnapshot"];
export type SubmissionRequest = ContractSchemas["SubmissionRequest"];
export type SubmissionResult = ContractSchemas["SubmissionResult"];
export type PreferencesUpdate = ContractSchemas["PreferencesUpdate"];
export type Preferences = ContractSchemas["Preferences"];
export type ProblemFieldError = ContractSchemas["ProblemFieldError"];
export type Problem = ContractSchemas["Problem"];
export type ValidationProblem = ContractSchemas["ValidationProblem"];
export type UnauthorizedProblem = ContractSchemas["UnauthorizedProblem"];
export type BootstrapUnauthorizedProblem = ContractSchemas["BootstrapUnauthorizedProblem"];
export type ForbiddenProblem = ContractSchemas["ForbiddenProblem"];
export type NotFoundProblem = ContractSchemas["NotFoundProblem"];
export type SubmissionConflictProblem = ContractSchemas["SubmissionConflictProblem"];
export type StaleRevisionConflictProblem = ContractSchemas["StaleRevisionConflictProblem"];
export type InternalProblem = ContractSchemas["InternalProblem"];
export type UnavailableProblem = ContractSchemas["UnavailableProblem"];

type GeneratedRoomListResponse =
  operations["roomsList"]["responses"][200]["content"]["application/json"];
type GeneratedRoomSummary = GeneratedRoomListResponse["rooms"][number];
type AuthoritativeRoomIntegerField = "revision" | "participant_count" | "contribution_count";

export type RoomProfile = GeneratedRoomSummary["profile"];
export type RoomRole = GeneratedRoomSummary["role"];

export type ContractInteger = number | bigint;

export type RoomSummary = Readonly<
  Omit<GeneratedRoomSummary, AuthoritativeRoomIntegerField> & {
    readonly [Key in AuthoritativeRoomIntegerField]: GeneratedRoomSummary[Key] extends number
      ? ContractInteger
      : never;
  }
>;

export type RoomList = Readonly<
  Omit<GeneratedRoomListResponse, "rooms"> & {
    readonly rooms: readonly RoomSummary[];
  }
>;

export type RoomEventType =
  | "submission.filing"
  | "contribution.created"
  | "artifact.published"
  | "mandate.updated";

export interface RoomEventCause {
  readonly kind: "submission" | "mutation" | "system";
  readonly actor_principal_id?: Identifier | null;
  readonly request_id?: string | null;
}

interface RoomEventEnvelope<EventType extends RoomEventType, Payload> {
  readonly event_id: string;
  readonly room_id: Identifier;
  readonly room_seq: number;
  readonly event_type: EventType;
  readonly entity_id: Identifier;
  readonly entity_revision: number;
  readonly cause: RoomEventCause;
  readonly occurred_at: Timestamp;
  readonly payload: Payload;
}

export interface SubmissionFilingPayload {
  readonly submission_id: Identifier;
  readonly step_id: Identifier;
  readonly label: string;
  readonly status: FilingStep["status"];
}

export type ContributionAuthor = Readonly<PrincipalSummary>;

export interface ContributionCreatedPayload {
  readonly contribution_id: Identifier;
  readonly order: number;
  readonly author: ContributionAuthor;
  readonly contribution_kind: Contribution["kind"];
  readonly title: string;
  readonly summary: string;
  readonly status: Contribution["status"];
  readonly stance?: Contribution["stance"];
}

export interface ArtifactPublishedPayload {
  readonly artifact_id: Identifier;
  readonly artifact_kind: Artifact["kind"];
  readonly revision: number;
  readonly version?: number | null;
  readonly status: BriefingArtifact["status"];
}

export interface MandateUpdatedPayload {
  readonly artifact_id: Identifier;
  readonly revision: number;
  readonly risk_band: string;
  readonly horizon: string;
  readonly coverage: string;
  readonly summary: string;
  readonly rebrief_status: "queued" | "completed";
  readonly superseded_artifact_id?: Identifier | null;
  readonly briefing_artifact_id?: Identifier | null;
}

export type SubmissionFilingEvent = RoomEventEnvelope<"submission.filing", SubmissionFilingPayload>;
export type ContributionCreatedEvent = RoomEventEnvelope<"contribution.created", ContributionCreatedPayload>;
export type ArtifactPublishedEvent = RoomEventEnvelope<"artifact.published", ArtifactPublishedPayload>;
export type MandateUpdatedEvent = RoomEventEnvelope<"mandate.updated", MandateUpdatedPayload>;
export type RoomEvent =
  | SubmissionFilingEvent
  | ContributionCreatedEvent
  | ArtifactPublishedEvent
  | MandateUpdatedEvent;

export interface RoomStreamHeartbeat {
  readonly at: Timestamp;
  readonly room_id: Identifier;
}

export type RoomStreamResetReason =
  | "replay_expired"
  | "sequence_gap"
  | "authorization_changed"
  | "queue_overflow";

export interface RoomStreamReset {
  readonly required: true;
  readonly reason: RoomStreamResetReason;
  readonly snapshot_url: string;
}

export interface RoomStreamHandlers {
  readonly onOpen: () => void;
  readonly onEvent: (event: RoomEvent) => void;
  readonly onHeartbeat?: (heartbeat: RoomStreamHeartbeat) => void;
  readonly onReset?: (reset: RoomStreamReset) => void;
  readonly onClose?: () => void;
  readonly onError: (error: Error) => void;
}

export interface RoomStreamSubscribeOptions {
  readonly lastEventId?: number | null;
}

export interface RoomStreamSubscription {
  close(): void;
}

export interface RoomStreamTransport {
  subscribe(
    roomId: string,
    handlers: RoomStreamHandlers,
    options?: RoomStreamSubscribeOptions,
  ): RoomStreamSubscription;
}

export type ProblemVariantName =
  | "ValidationProblem"
  | "UnauthorizedProblem"
  | "BootstrapUnauthorizedProblem"
  | "ForbiddenProblem"
  | "NotFoundProblem"
  | "SubmissionConflictProblem"
  | "StaleRevisionConflictProblem"
  | "InternalProblem"
  | "UnavailableProblem";

export type KnownValidationProblem = Readonly<{
  type: "https://terminalq.local/problems/validation-error";
  title: "Validation failed";
  status: 400;
  detail: "Request validation failed; field identifiers and safe messages are listed in errors.";
  code: "validation_error";
  instance: string;
  errors: readonly Readonly<ProblemFieldError>[];
}>;

export type KnownUnauthorizedProblem = Readonly<{
  type: "https://terminalq.local/problems/unauthorized";
  title: "Unauthorized";
  status: 401;
  detail: "A valid application session is required.";
  code: "unauthorized";
  instance: string;
}>;

export type KnownBootstrapUnauthorizedProblem = Readonly<{
  type: "https://terminalq.local/problems/bootstrap-unauthorized";
  title: "Unauthorized";
  status: 401;
  detail: "Bootstrap exchange failed; no credential was issued.";
  code: "unauthorized" | "invalid_bootstrap_secret";
  instance: string;
}>;

export type KnownForbiddenProblem = Readonly<{
  type: "https://terminalq.local/problems/forbidden";
  title: "Forbidden";
  status: 403;
  detail: "Request host, origin or authorization is not permitted.";
  code: "forbidden_host" | "forbidden_origin" | "forbidden";
  instance: string;
}>;

export type KnownNotFoundProblem = Readonly<{
  type: "https://terminalq.local/problems/not-found";
  title: "Not found";
  status: 404;
  detail: "The requested resource is not available.";
  code: "room_not_found" | "not_found";
  instance: string;
}>;

export type KnownSubmissionConflictProblem = Readonly<{
  type: "https://terminalq.local/problems/submission-conflict";
  title: "Conflict";
  status: 409;
  detail: "The submission could not be accepted because of a conflict.";
  code: "conflicting_idempotency_key" | "stale_revision";
  instance: string;
}>;

export type KnownStaleRevisionConflictProblem = Readonly<{
  type: "https://terminalq.local/problems/stale-revision-conflict";
  title: "Conflict";
  status: 409;
  detail: "The preferences revision is stale.";
  code: "stale_revision";
  instance: string;
}>;

export type KnownInternalProblem = Readonly<{
  type: "https://terminalq.local/problems/internal-error";
  title: "Internal error";
  status: 500;
  detail: "An internal error occurred.";
  code: "internal_error";
  instance: string;
}>;

export type KnownUnavailableProblem = Readonly<{
  type: "https://terminalq.local/problems/unavailable";
  title: "Service unavailable";
  status: 503;
  detail: "The store is temporarily unavailable.";
  code: "store_unavailable";
  instance: string;
}>;

export type ConflictProblem = KnownSubmissionConflictProblem | KnownStaleRevisionConflictProblem;

export type KnownProblem =
  | KnownValidationProblem
  | KnownUnauthorizedProblem
  | KnownBootstrapUnauthorizedProblem
  | KnownForbiddenProblem
  | KnownNotFoundProblem
  | KnownSubmissionConflictProblem
  | KnownStaleRevisionConflictProblem
  | KnownInternalProblem
  | KnownUnavailableProblem;

export const PROBLEM_MEDIA_TYPE = "application/problem+json";

export interface ApiClient {
  listRooms(signal?: AbortSignal): Promise<RoomList>;
  getRoomSnapshot(roomId: Identifier, signal?: AbortSignal): Promise<RoomSnapshot>;
  createSubmission(
    roomId: Identifier,
    submission: SubmissionRequest,
    signal?: AbortSignal,
  ): Promise<SubmissionResult>;
  updatePreferences(update: PreferencesUpdate, signal?: AbortSignal): Promise<Preferences>;
}

export type FetchImplementation = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

export interface ApiClientOptions {
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
}

export class ApiResponseError extends Error {
  readonly status: number;

  constructor(status: number, message = `TerminalQ API request failed with status ${status}`) {
    super(message);
    this.name = "ApiResponseError";
    this.status = status;
  }
}

export class ApiProblemError<P extends KnownProblem = KnownProblem> extends ApiResponseError {
  readonly problem: P;
  readonly variant: ProblemVariantName;
  readonly problemType: P["type"];
  readonly title: P["title"];
  readonly detail: P["detail"];
  readonly code: P["code"];
  readonly instance: string;
  readonly errors: readonly Readonly<ProblemFieldError>[];
  readonly isValidation: boolean;
  readonly isConflict: boolean;

  constructor(problem: P) {
    const variant = classifyProblemVariant(problem);
    super(problem.status, problem.detail);
    this.name = "ApiProblemError";
    this.problem = problem;
    this.variant = variant;
    this.problemType = problem.type;
    this.title = problem.title;
    this.detail = problem.detail;
    this.code = problem.code;
    this.instance = problem.instance;
    this.errors =
      problem.status === 400 && "errors" in problem ? problem.errors : emptyProblemFieldErrors;
    this.isValidation = variant === "ValidationProblem";
    this.isConflict =
      variant === "SubmissionConflictProblem" || variant === "StaleRevisionConflictProblem";
  }
}

export function isApiProblemError(error: unknown): error is ApiProblemError {
  return error instanceof ApiProblemError;
}

export function isValidationProblemError(
  error: unknown,
): error is ApiProblemError<KnownValidationProblem> {
  return error instanceof ApiProblemError && error.isValidation;
}

export function isConflictProblemError(
  error: unknown,
): error is ApiProblemError<ConflictProblem> {
  return error instanceof ApiProblemError && error.isConflict;
}

export interface PendingInputState<TInput> {
  readonly pendingInput: TInput | null;
  readonly lastProblem: ApiProblemError | null;
  readonly hasConflict: boolean;
  readonly submitting: boolean;
}

export interface PendingInputController<TInput> {
  getState(): PendingInputState<TInput>;
  setPendingInput(input: TInput | null): void;
  clearProblem(): void;
  submit<TResult>(operation: (input: TInput) => Promise<TResult>): Promise<TResult>;
}

export class ApiPayloadError extends Error {
  constructor() {
    super("TerminalQ API returned an invalid response payload");
    this.name = "ApiPayloadError";
  }
}

type AssertExactKeys<Actual extends PropertyKey, Expected extends PropertyKey> =
  Exclude<Actual, Expected> extends never
    ? Exclude<Expected, Actual> extends never
      ? true
      : never
    : never;

const ROOM_LIST_KEYS = ["rooms"] as const satisfies readonly (keyof GeneratedRoomListResponse)[];
const ROOM_SUMMARY_REQUIRED_KEYS = [
  "room_id",
  "title",
  "profile",
  "revision",
  "role",
  "participant_count",
  "contribution_count",
  "last_selected",
  "updated_at",
] as const satisfies readonly (keyof GeneratedRoomSummary)[];
const ROOM_SUMMARY_OPTIONAL_KEYS = [
  "room_kind",
  "room_status",
  "room_role",
  "purpose",
  "reply_policy",
  "expires_at",
  "archived_at",
  "unread_counts",
  "execution_limits",
] as const satisfies readonly (keyof GeneratedRoomSummary)[];
const ROOM_SUMMARY_KEYS = [
  ...ROOM_SUMMARY_REQUIRED_KEYS,
  ...ROOM_SUMMARY_OPTIONAL_KEYS,
] as const satisfies readonly (keyof GeneratedRoomSummary)[];
const ROOM_SUMMARY_ALLOWED_KEY_SET: ReadonlySet<string> = new Set(ROOM_SUMMARY_KEYS);
const ROOM_REPLY_POLICY_REQUIRED_KEYS = [
  "mode",
  "allow_broadcast",
  "allow_handoffs",
] as const satisfies readonly (keyof ContractSchemas["RoomReplyPolicy"])[];
const ROOM_REPLY_POLICY_OPTIONAL_KEYS = [
  "coordinator_principal_id",
] as const satisfies readonly (keyof ContractSchemas["RoomReplyPolicy"])[];
const ROOM_REPLY_POLICY_KEYS = [
  ...ROOM_REPLY_POLICY_REQUIRED_KEYS,
  ...ROOM_REPLY_POLICY_OPTIONAL_KEYS,
] as const satisfies readonly (keyof ContractSchemas["RoomReplyPolicy"])[];
const UNREAD_COUNTS_KEYS = [
  "unread_replies",
  "unread_mentions",
  "unread_approvals",
] as const satisfies readonly (keyof ContractSchemas["UnreadCounts"])[];
const UNREAD_COUNTS_KEY_SET: ReadonlySet<string> = new Set(UNREAD_COUNTS_KEYS);
const ROOM_EXECUTION_LIMITS_KEYS = [
  "max_active_turns_per_bot",
  "max_bot_replies_per_message",
  "max_handoff_hops",
  "max_runs_per_turn",
  "max_tool_calls_per_turn",
  "token_budget",
  "run_timeout_seconds",
] as const satisfies readonly (keyof ContractSchemas["RoomExecutionLimits"])[];
const ROOM_EXECUTION_LIMITS_KEY_SET: ReadonlySet<string> = new Set(ROOM_EXECUTION_LIMITS_KEYS);

type RoomContractKeysMatchSchema = readonly [
  AssertExactKeys<(typeof ROOM_LIST_KEYS)[number], keyof GeneratedRoomListResponse>,
  AssertExactKeys<(typeof ROOM_SUMMARY_KEYS)[number], keyof GeneratedRoomSummary>,
  AssertExactKeys<(typeof ROOM_REPLY_POLICY_KEYS)[number], keyof ContractSchemas["RoomReplyPolicy"]>,
  AssertExactKeys<(typeof UNREAD_COUNTS_KEYS)[number], keyof ContractSchemas["UnreadCounts"]>,
  AssertExactKeys<(typeof ROOM_EXECUTION_LIMITS_KEYS)[number], keyof ContractSchemas["RoomExecutionLimits"]>,
];
const ROOM_CONTRACT_KEYS_MATCH_SCHEMA: RoomContractKeysMatchSchema = [
  true,
  true,
  true,
  true,
  true,
];
void ROOM_CONTRACT_KEYS_MATCH_SCHEMA;

const PROBLEM_BASE_KEYS = [
  "type",
  "title",
  "status",
  "detail",
  "code",
  "instance",
] as const;
const VALIDATION_PROBLEM_KEYS = [
  "type",
  "title",
  "status",
  "detail",
  "code",
  "instance",
  "errors",
] as const satisfies readonly (keyof Problem)[];
const PROBLEM_FIELD_ERROR_KEYS = [
  "field",
  "code",
  "message",
] as const satisfies readonly (keyof ProblemFieldError)[];

type AssertAssignable<Sub, Super> = Sub extends Super ? true : never;
type ReadonlyValidationProblem = Omit<ValidationProblem, "errors"> & {
  readonly errors: readonly Readonly<ProblemFieldError>[];
};
type ProblemContractMatchesSchema = readonly [
  AssertExactKeys<(typeof VALIDATION_PROBLEM_KEYS)[number], keyof Problem>,
  AssertExactKeys<(typeof PROBLEM_FIELD_ERROR_KEYS)[number], keyof ProblemFieldError>,
  AssertExactKeys<keyof KnownValidationProblem, keyof ValidationProblem>,
  AssertAssignable<KnownValidationProblem, ReadonlyValidationProblem>,
  AssertAssignable<KnownUnauthorizedProblem, UnauthorizedProblem>,
  AssertAssignable<KnownBootstrapUnauthorizedProblem, BootstrapUnauthorizedProblem>,
  AssertAssignable<KnownForbiddenProblem, ForbiddenProblem>,
  AssertAssignable<KnownNotFoundProblem, NotFoundProblem>,
  AssertAssignable<KnownSubmissionConflictProblem, SubmissionConflictProblem>,
  AssertAssignable<KnownStaleRevisionConflictProblem, StaleRevisionConflictProblem>,
  AssertAssignable<KnownInternalProblem, InternalProblem>,
  AssertAssignable<KnownUnavailableProblem, UnavailableProblem>,
];
const PROBLEM_CONTRACT_MATCHES_SCHEMA: ProblemContractMatchesSchema = [
  true,
  true,
  true,
  true,
  true,
  true,
  true,
  true,
  true,
  true,
  true,
  true,
];
void PROBLEM_CONTRACT_MATCHES_SCHEMA;

const emptyProblemFieldErrors: readonly Readonly<ProblemFieldError>[] = Object.freeze([]);
export const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const PROBLEM_FIELD_PATTERN = /^[$A-Za-z_][A-Za-z0-9_.\[\]-]*$/;
const PROBLEM_CODE_PATTERN = /^[a-z][a-z0-9_.]*$/;
const PROBLEM_INSTANCE_PATTERN = /^\/[A-Za-z0-9_./-]*$/;
const FORBIDDEN_PROBLEM_CONTROL_PATTERN = /[\u0000-\u001F\u007F-\u009F\u2028\u2029]/u;
const FORBIDDEN_PROBLEM_TERM_PATTERN = /(?:secret|token|password|cookie|bearer)/i;
const FORBIDDEN_PROBLEM_PHRASE_PATTERN = /(?:submitted\s+value|value\s+was)/iu;
const MAX_PROBLEM_TEXT_CHARS = 240;
const MAX_PROBLEM_FIELD_LENGTH = 120;
const MAX_PROBLEM_INSTANCE_LENGTH = 240;
const MAX_PROBLEM_PAYLOAD_BYTES = 64 * 1024;
const UTC_TIMESTAMP_PATTERN = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?Z$/;
const AUTHORITATIVE_INTEGER_KEYS: ReadonlySet<string> = new Set<AuthoritativeRoomIntegerField>([
  "revision",
  "participant_count",
  "contribution_count",
]);
const JSON_NUMBER_STICKY_PATTERN = /-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/uy;
const MAX_JSON_SCAN_DEPTH = 64;
const MAX_JSON_PAYLOAD_BYTES = 1_000_000;
const MAX_CONTRACT_INTEGER_DIGITS = 1024;
const MAX_INTEGER_TOKEN_LENGTH = 4096;
export const UTF8_ENCODER = new TextEncoder();

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function hasExactKeys(value: Record<string, unknown>, expected: readonly string[]): boolean {
  const keys = Object.keys(value);
  return keys.length === expected.length && expected.every((key) => Object.hasOwn(value, key));
}

function isNonNegativeInteger(value: unknown): value is ContractInteger {
  return typeof value === "bigint"
    ? value >= 0n
    : typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export function isUtcTimestamp(value: string): boolean {
  const match = UTC_TIMESTAMP_PATTERN.exec(value);
  if (!match) {
    return false;
  }
  const [, yearText, monthText, dayText, hourText, minuteText, secondText] = match;
  const year = Number(yearText);
  const month = Number(monthText);
  const day = Number(dayText);
  const hour = Number(hourText);
  const minute = Number(minuteText);
  const second = Number(secondText);
  const leapYear = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const daysInMonth = [31, leapYear ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  return (
    month >= 1 &&
    month <= 12 &&
    day >= 1 &&
    day <= (daysInMonth[month - 1] ?? 0) &&
    hour <= 23 &&
    minute <= 59 &&
    second <= 59
  );
}

function isSafeIntInRange(value: unknown, min: number, max: number): value is number {
  return isSafeIntegerAtLeast(value, min) && value <= max;
}

function isRoomReplyPolicy(value: unknown): boolean {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(value, ROOM_REPLY_POLICY_REQUIRED_KEYS, ROOM_REPLY_POLICY_OPTIONAL_KEYS)
  ) {
    return false;
  }
  if (value.mode !== "explicit_only" && value.mode !== "coordinator_opt_in") {
    return false;
  }
  if (typeof value.allow_broadcast !== "boolean" || typeof value.allow_handoffs !== "boolean") {
    return false;
  }
  const hasCoordinator = Object.hasOwn(value, "coordinator_principal_id");
  if (value.mode === "coordinator_opt_in") {
    return hasCoordinator && isIdentifier(value.coordinator_principal_id);
  }
  return !hasCoordinator || value.coordinator_principal_id === null;
}

function isUnreadCounts(value: unknown): boolean {
  if (!isRecord(value) || !hasExactKeys(value, UNREAD_COUNTS_KEYS)) {
    return false;
  }
  return (
    isSafeIntegerAtLeast(value.unread_replies, 0) &&
    isSafeIntegerAtLeast(value.unread_mentions, 0) &&
    isSafeIntegerAtLeast(value.unread_approvals, 0)
  );
}

function isRoomExecutionLimits(value: unknown): boolean {
  if (!isRecord(value) || !hasExactKeys(value, ROOM_EXECUTION_LIMITS_KEYS)) {
    return false;
  }
  return (
    isSafeIntInRange(value.max_active_turns_per_bot, 1, 1) &&
    isSafeIntInRange(value.max_bot_replies_per_message, 1, 3) &&
    isSafeIntInRange(value.max_handoff_hops, 0, 2) &&
    isSafeIntInRange(value.max_runs_per_turn, 1, 12) &&
    isSafeIntInRange(value.max_tool_calls_per_turn, 0, 64) &&
    isSafeIntInRange(value.token_budget, 256, 200000) &&
    isSafeIntInRange(value.run_timeout_seconds, 5, 60)
  );
}

function isRoomSummary(value: unknown): value is RoomSummary {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(value, ROOM_SUMMARY_REQUIRED_KEYS, ROOM_SUMMARY_OPTIONAL_KEYS)
  ) {
    return false;
  }
  if (
    !(
      typeof value.room_id === "string" &&
      IDENTIFIER_PATTERN.test(value.room_id) &&
      typeof value.title === "string" &&
      (value.profile === "night_wire" || value.profile === "general") &&
      isNonNegativeInteger(value.revision) &&
      (value.role === "owner" || value.role === "member" || value.role === "bot") &&
      isNonNegativeInteger(value.participant_count) &&
      isNonNegativeInteger(value.contribution_count) &&
      typeof value.last_selected === "boolean" &&
      typeof value.updated_at === "string" &&
      isUtcTimestamp(value.updated_at)
    )
  ) {
    return false;
  }
  if (Object.hasOwn(value, "room_kind") && value.room_kind !== "persistent" && value.room_kind !== "temporary") {
    return false;
  }
  if (
    Object.hasOwn(value, "room_status") &&
    value.room_status !== "active" &&
    value.room_status !== "archived" &&
    value.room_status !== "expired"
  ) {
    return false;
  }
  if (
    Object.hasOwn(value, "room_role") &&
    value.room_role !== "owner" &&
    value.room_role !== "member" &&
    value.room_role !== "viewer"
  ) {
    return false;
  }
  if (
    Object.hasOwn(value, "purpose") &&
    value.purpose !== null &&
    (typeof value.purpose !== "string" || unicodeScalarLength(value.purpose) > 500)
  ) {
    return false;
  }
  if (Object.hasOwn(value, "reply_policy") && !isRoomReplyPolicy(value.reply_policy)) {
    return false;
  }
  if (Object.hasOwn(value, "expires_at") && !isNullableTimestamp(value.expires_at)) {
    return false;
  }
  if (Object.hasOwn(value, "archived_at") && !isNullableTimestamp(value.archived_at)) {
    return false;
  }
  if (Object.hasOwn(value, "unread_counts") && !isUnreadCounts(value.unread_counts)) {
    return false;
  }
  if (Object.hasOwn(value, "execution_limits") && !isRoomExecutionLimits(value.execution_limits)) {
    return false;
  }
  return true;
}

type AuthoritativeIntegerKey = AuthoritativeRoomIntegerField;
type RoomAuthoritativeIntegerValues = Record<AuthoritativeIntegerKey, ContractInteger>;
type AuthoritativeIntegerValues = readonly RoomAuthoritativeIntegerValues[];

function parseExactNonNegativeIntegerLexeme(numberToken: string): ContractInteger | null {
  if (numberToken.length > MAX_INTEGER_TOKEN_LENGTH) {
    return null;
  }
  const match = /^(-?)(0|[1-9]\d*)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/u.exec(numberToken);
  if (!match) {
    return null;
  }
  const [, sign, integerDigits, fractionDigits = "", exponentText = "0"] = match;
  const exponent = Number(exponentText);
  if (!Number.isSafeInteger(exponent)) {
    return null;
  }
  const digits = `${integerDigits}${fractionDigits}`;
  if (digits.length > MAX_CONTRACT_INTEGER_DIGITS) {
    return null;
  }
  if (/^0+$/u.test(digits)) {
    return 0;
  }

  const scale = exponent - fractionDigits.length;
  if (Math.abs(scale) > MAX_CONTRACT_INTEGER_DIGITS || digits.length + scale > MAX_CONTRACT_INTEGER_DIGITS) {
    return null;
  }
  let value = BigInt(digits);
  if (scale > 0) {
    value *= 10n ** BigInt(scale);
  } else if (scale < 0) {
    const divisor = 10n ** BigInt(-scale);
    if (value % divisor !== 0n) {
      return null;
    }
    value /= divisor;
  }
  if (sign === "-" && value !== 0n) {
    return null;
  }

  return value <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(value) : value;
}

interface JsonScanner {
  skipWhitespace(): void;
  peek(): string | undefined;
  advance(): void;
  atEnd(): boolean;
  consume(character: string): boolean;
  parseString(): string | null;
  parseNumberToken(): string | null;
  skipValue(depth: number): boolean;
  skipObject(depth: number): boolean;
}

function createJsonScanner(rawPayload: string): JsonScanner {
  let cursor = 0;

  function skipWhitespace(): void {
    while (/\s/u.test(rawPayload[cursor] ?? "")) {
      cursor += 1;
    }
  }

  function consume(character: string): boolean {
    skipWhitespace();
    if (rawPayload[cursor] !== character) {
      return false;
    }
    cursor += 1;
    return true;
  }

  function parseString(): string | null {
    skipWhitespace();
    if (rawPayload[cursor] !== '"') {
      return null;
    }
    const start = cursor;
    cursor += 1;
    let escaped = false;
    while (cursor < rawPayload.length) {
      const character = rawPayload[cursor];
      cursor += 1;
      if (escaped) {
        escaped = false;
      } else if (character === "\\") {
        escaped = true;
      } else if (character === '"') {
        try {
          const value: unknown = JSON.parse(rawPayload.slice(start, cursor));
          return typeof value === "string" ? value : null;
        } catch {
          return null;
        }
      }
    }
    return null;
  }

  function parseNumberToken(): string | null {
    skipWhitespace();
    JSON_NUMBER_STICKY_PATTERN.lastIndex = cursor;
    const match = JSON_NUMBER_STICKY_PATTERN.exec(rawPayload);
    if (!match) {
      return null;
    }
    cursor = JSON_NUMBER_STICKY_PATTERN.lastIndex;
    return match[0];
  }

  function skipArray(depth: number): boolean {
    if (depth > MAX_JSON_SCAN_DEPTH || !consume("[")) {
      return false;
    }
    skipWhitespace();
    if (rawPayload[cursor] === "]") {
      cursor += 1;
      return true;
    }
    while (skipValue(depth + 1)) {
      skipWhitespace();
      if (rawPayload[cursor] === "]") {
        cursor += 1;
        return true;
      }
      if (rawPayload[cursor] !== ",") {
        return false;
      }
      cursor += 1;
    }
    return false;
  }

  function skipObject(depth: number): boolean {
    if (depth > MAX_JSON_SCAN_DEPTH || !consume("{")) {
      return false;
    }
    const keys = new Set<string>();
    skipWhitespace();
    if (rawPayload[cursor] === "}") {
      cursor += 1;
      return true;
    }
    while (true) {
      const key = parseString();
      if (key === null || keys.has(key)) {
        return false;
      }
      keys.add(key);
      if (!consume(":") || !skipValue(depth + 1)) {
        return false;
      }
      skipWhitespace();
      if (rawPayload[cursor] === "}") {
        cursor += 1;
        return true;
      }
      if (rawPayload[cursor] !== ",") {
        return false;
      }
      cursor += 1;
    }
  }

  function skipValue(depth: number): boolean {
    if (depth > MAX_JSON_SCAN_DEPTH) {
      return false;
    }
    skipWhitespace();
    const character = rawPayload[cursor];
    if (character === '"') {
      return parseString() !== null;
    }
    if (character === "{") {
      return skipObject(depth);
    }
    if (character === "[") {
      return skipArray(depth);
    }
    for (const literal of ["true", "false", "null"]) {
      if (rawPayload.startsWith(literal, cursor)) {
        cursor += literal.length;
        return true;
      }
    }
    return parseNumberToken() !== null;
  }

  return {
    skipWhitespace,
    peek: () => rawPayload[cursor],
    advance: () => {
      cursor += 1;
    },
    atEnd: () => {
      skipWhitespace();
      return cursor === rawPayload.length;
    },
    consume,
    parseString,
    parseNumberToken,
    skipValue,
    skipObject,
  };
}

function authoritativeIntegerValues(rawPayload: string): AuthoritativeIntegerValues | null {
  const scanner = createJsonScanner(rawPayload);

  function scanExactNonNegativeIntegerObject(expectedKeys: ReadonlySet<string>): boolean {
    if (!scanner.consume("{")) {
      return false;
    }
    const seen = new Set<string>();
    scanner.skipWhitespace();
    if (scanner.peek() === "}") {
      scanner.advance();
      return expectedKeys.size === 0;
    }
    while (true) {
      const field = scanner.parseString();
      if (field === null || seen.has(field) || !expectedKeys.has(field) || !scanner.consume(":")) {
        return false;
      }
      seen.add(field);
      const token = scanner.parseNumberToken();
      if (token === null || !/^(?:0|[1-9]\d*)$/u.test(token)) {
        return false;
      }
      scanner.skipWhitespace();
      if (scanner.peek() === "}") {
        scanner.advance();
        break;
      }
      if (scanner.peek() !== ",") {
        return false;
      }
      scanner.advance();
    }
    return seen.size === expectedKeys.size;
  }

  function parseRoom(): RoomAuthoritativeIntegerValues | null {
    if (!scanner.consume("{")) {
      return null;
    }
    const keys = new Set<string>();
    const integers: Partial<RoomAuthoritativeIntegerValues> = {};
    scanner.skipWhitespace();
    if (scanner.peek() === "}") {
      scanner.advance();
      return null;
    }
    while (true) {
      const key = scanner.parseString();
      if (
        key === null ||
        keys.has(key) ||
        !ROOM_SUMMARY_ALLOWED_KEY_SET.has(key) ||
        !scanner.consume(":")
      ) {
        return null;
      }
      keys.add(key);
      if (AUTHORITATIVE_INTEGER_KEYS.has(key)) {
        const numberToken = scanner.parseNumberToken();
        const value = numberToken ? parseExactNonNegativeIntegerLexeme(numberToken) : null;
        if (value === null) {
          return null;
        }
        integers[key as AuthoritativeIntegerKey] = value;
      } else if (key === "unread_counts") {
        if (!scanExactNonNegativeIntegerObject(UNREAD_COUNTS_KEY_SET)) {
          return null;
        }
      } else if (key === "execution_limits") {
        if (!scanExactNonNegativeIntegerObject(ROOM_EXECUTION_LIMITS_KEY_SET)) {
          return null;
        }
      } else if (!scanner.skipValue(3)) {
        return null;
      }
      scanner.skipWhitespace();
      if (scanner.peek() === "}") {
        scanner.advance();
        break;
      }
      if (scanner.peek() !== ",") {
        return null;
      }
      scanner.advance();
    }
    if (
      !ROOM_SUMMARY_REQUIRED_KEYS.every((key) => keys.has(key)) ||
      integers.revision === undefined ||
      integers.participant_count === undefined ||
      integers.contribution_count === undefined
    ) {
      return null;
    }
    return {
      revision: integers.revision,
      participant_count: integers.participant_count,
      contribution_count: integers.contribution_count,
    };
  }

  function parseRooms(): AuthoritativeIntegerValues | null {
    if (!scanner.consume("[")) {
      return null;
    }
    const rooms: RoomAuthoritativeIntegerValues[] = [];
    scanner.skipWhitespace();
    if (scanner.peek() === "]") {
      scanner.advance();
      return rooms;
    }
    while (true) {
      const room = parseRoom();
      if (!room) {
        return null;
      }
      rooms.push(room);
      scanner.skipWhitespace();
      if (scanner.peek() === "]") {
        scanner.advance();
        return rooms;
      }
      if (scanner.peek() !== ",") {
        return null;
      }
      scanner.advance();
    }
  }

  if (!scanner.consume("{")) {
    return null;
  }
  const rootKeys = new Set<string>();
  let rooms: AuthoritativeIntegerValues | null = null;
  while (true) {
    scanner.skipWhitespace();
    if (scanner.peek() === "}") {
      scanner.advance();
      break;
    }
    const key = scanner.parseString();
    if (key === null || rootKeys.has(key) || !scanner.consume(":")) {
      return null;
    }
    rootKeys.add(key);
    if (key === "rooms") {
      rooms = parseRooms();
      if (!rooms) {
        return null;
      }
    } else if (!scanner.skipValue(1)) {
      return null;
    }
    scanner.skipWhitespace();
    if (scanner.peek() === "}") {
      scanner.advance();
      break;
    }
    if (scanner.peek() !== ",") {
      return null;
    }
    scanner.advance();
  }
  return scanner.atEnd() && rootKeys.size === 1 && rootKeys.has("rooms") ? rooms : null;
}

function parseRoomListText(rawPayload: string): RoomList {
  const integers = authoritativeIntegerValues(rawPayload);
  if (!integers) {
    throw new ApiPayloadError();
  }
  let payload: unknown;
  try {
    payload = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  if (!isRecord(payload) || !Array.isArray(payload.rooms)) {
    throw new ApiPayloadError();
  }
  const roomCount = payload.rooms.length;
  if (integers.length !== roomCount) {
    throw new ApiPayloadError();
  }
  const rooms = payload.rooms.map((room, index) => {
    const roomIntegers = integers[index];
    return isRecord(room) && roomIntegers
      ? {
          ...room,
          ...roomIntegers,
        }
      : room;
  });
  return parseRoomList({ ...payload, rooms });
}

function parseRoomList(value: unknown): RoomList {
  if (
    !isRecord(value) ||
    !hasExactKeys(value, ROOM_LIST_KEYS) ||
    !Array.isArray(value.rooms) ||
    !value.rooms.every(isRoomSummary)
  ) {
    throw new ApiPayloadError();
  }
  return { rooms: value.rooms };
}

function apiUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, "")}/${path.replace(/^\//, "")}`;
}

async function readResponseBodyText(
  response: Response,
  maxBytes: number = MAX_JSON_PAYLOAD_BYTES,
): Promise<string> {
  const body = response.body;
  if (body && typeof body.getReader === "function") {
    const reader = body.getReader();
    const decoder = new TextDecoder();
    const parts: string[] = [];
    let totalBytes = 0;
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      totalBytes += value.byteLength;
      if (totalBytes > maxBytes) {
        try {
          void Promise.resolve(reader.cancel()).catch(() => undefined);
        } catch {
          // Cancellation failures must not mask the payload error.
        }
        throw new ApiPayloadError();
      }
      parts.push(decoder.decode(value, { stream: true }));
    }
    parts.push(decoder.decode());
    return parts.join("");
  }

  const rawPayload = await response.text();
  if (UTF8_ENCODER.encode(rawPayload).byteLength > maxBytes) {
    throw new ApiPayloadError();
  }
  return rawPayload;
}

function classifyProblemVariant(problem: KnownProblem): ProblemVariantName {
  switch (problem.type) {
    case "https://terminalq.local/problems/validation-error":
      return "ValidationProblem";
    case "https://terminalq.local/problems/unauthorized":
      return "UnauthorizedProblem";
    case "https://terminalq.local/problems/bootstrap-unauthorized":
      return "BootstrapUnauthorizedProblem";
    case "https://terminalq.local/problems/forbidden":
      return "ForbiddenProblem";
    case "https://terminalq.local/problems/not-found":
      return "NotFoundProblem";
    case "https://terminalq.local/problems/submission-conflict":
      return "SubmissionConflictProblem";
    case "https://terminalq.local/problems/stale-revision-conflict":
      return "StaleRevisionConflictProblem";
    case "https://terminalq.local/problems/internal-error":
      return "InternalProblem";
    case "https://terminalq.local/problems/unavailable":
      return "UnavailableProblem";
  }
}

export function hasMediaType(contentType: string | null, expectedMediaType: string): boolean {
  if (!contentType) {
    return false;
  }
  const semicolon = contentType.indexOf(";");
  const mediaType = (semicolon === -1 ? contentType : contentType.slice(0, semicolon)).trim();
  return mediaType.toLowerCase() === expectedMediaType;
}

function isProblemMediaType(contentType: string | null): boolean {
  return hasMediaType(contentType, PROBLEM_MEDIA_TYPE);
}

function unicodeScalarLength(value: string): number {
  let count = 0;
  for (const _char of value) {
    count += 1;
  }
  return count;
}

export function isSafeProblemText(value: string, maxChars: number = MAX_PROBLEM_TEXT_CHARS): boolean {
  const length = unicodeScalarLength(value);
  if (length === 0 || length > maxChars) {
    return false;
  }
  if (FORBIDDEN_PROBLEM_CONTROL_PATTERN.test(value)) {
    return false;
  }
  if (FORBIDDEN_PROBLEM_TERM_PATTERN.test(value)) {
    return false;
  }
  if (FORBIDDEN_PROBLEM_PHRASE_PATTERN.test(value)) {
    return false;
  }
  return true;
}

function isValidProblemInstance(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length <= MAX_PROBLEM_INSTANCE_LENGTH &&
    PROBLEM_INSTANCE_PATTERN.test(value) &&
    !value.split("/").some((segment) => segment === "..")
  );
}

function parseProblemFieldError(value: unknown): Readonly<ProblemFieldError> | null {
  if (!isRecord(value) || !hasExactKeys(value, PROBLEM_FIELD_ERROR_KEYS)) {
    return null;
  }
  const { field, code, message } = value;
  if (
    typeof field !== "string" ||
    field.length === 0 ||
    field.length > MAX_PROBLEM_FIELD_LENGTH ||
    !PROBLEM_FIELD_PATTERN.test(field) ||
    typeof code !== "string" ||
    !PROBLEM_CODE_PATTERN.test(code) ||
    typeof message !== "string" ||
    !isSafeProblemText(message, MAX_PROBLEM_TEXT_CHARS)
  ) {
    return null;
  }
  return Object.freeze({ field, code, message });
}

function scanJsonObjectWithoutDuplicateKeys(
  rawPayload: string,
  exactRootIntegerKeys: ReadonlySet<string>,
): ReadonlyMap<string, ContractInteger> | null {
  const scanner = createJsonScanner(rawPayload);
  const rootIntegers = new Map<string, ContractInteger>();

  if (!scanner.consume("{")) {
    return null;
  }
  const keys = new Set<string>();
  scanner.skipWhitespace();
  if (scanner.peek() === "}") {
    scanner.advance();
    return scanner.atEnd() ? rootIntegers : null;
  }
  while (true) {
    const key = scanner.parseString();
    if (key === null || keys.has(key) || !scanner.consume(":")) {
      return null;
    }
    keys.add(key);
    if (exactRootIntegerKeys.has(key)) {
      const numberToken = scanner.parseNumberToken();
      const exact = numberToken ? parseExactNonNegativeIntegerLexeme(numberToken) : null;
      if (exact === null) {
        return null;
      }
      rootIntegers.set(key, exact);
    } else if (!scanner.skipValue(1)) {
      return null;
    }
    scanner.skipWhitespace();
    if (scanner.peek() === "}") {
      scanner.advance();
      break;
    }
    if (scanner.peek() !== ",") {
      return null;
    }
    scanner.advance();
  }
  return scanner.atEnd() ? rootIntegers : null;
}

const problemExactIntegerKeys: ReadonlySet<string> = new Set<string>(["status"]);
const revisionExactIntegerKeys: ReadonlySet<string> = new Set<string>(["revision"]);

export function parseProblemText(rawPayload: string, expectedHttpStatus: number): KnownProblem {
  if (
    !Number.isInteger(expectedHttpStatus) ||
    expectedHttpStatus < 400 ||
    expectedHttpStatus > 599 ||
    UTF8_ENCODER.encode(rawPayload).byteLength > MAX_PROBLEM_PAYLOAD_BYTES
  ) {
    throw new ApiPayloadError();
  }
  const exactIntegers = scanJsonObjectWithoutDuplicateKeys(rawPayload, problemExactIntegerKeys);
  if (!exactIntegers || exactIntegers.get("status") !== expectedHttpStatus) {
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

  const { type, title, detail, code, instance } = parsed;
  const status = expectedHttpStatus;
  if (
    typeof type !== "string" ||
    typeof title !== "string" ||
    typeof detail !== "string" ||
    typeof code !== "string" ||
    !isValidProblemInstance(instance)
  ) {
    throw new ApiPayloadError();
  }

  if (
    status === 400 &&
    type === "https://terminalq.local/problems/validation-error" &&
    title === "Validation failed" &&
    detail ===
      "Request validation failed; field identifiers and safe messages are listed in errors." &&
    code === "validation_error"
  ) {
    if (!hasExactKeys(parsed, VALIDATION_PROBLEM_KEYS) || !Array.isArray(parsed.errors)) {
      throw new ApiPayloadError();
    }
    if (parsed.errors.length === 0) {
      throw new ApiPayloadError();
    }
    const fieldErrors: Readonly<ProblemFieldError>[] = [];
    for (const item of parsed.errors) {
      const validated = parseProblemFieldError(item);
      if (!validated) {
        throw new ApiPayloadError();
      }
      fieldErrors.push(validated);
    }
    return Object.freeze({
      type,
      title,
      status,
      detail,
      code,
      instance,
      errors: Object.freeze(fieldErrors),
    });
  }

  if (!hasExactKeys(parsed, PROBLEM_BASE_KEYS)) {
    throw new ApiPayloadError();
  }

  if (
    status === 401 &&
    type === "https://terminalq.local/problems/unauthorized" &&
    title === "Unauthorized" &&
    detail === "A valid application session is required." &&
    code === "unauthorized"
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  if (
    status === 401 &&
    type === "https://terminalq.local/problems/bootstrap-unauthorized" &&
    title === "Unauthorized" &&
    detail === "Bootstrap exchange failed; no credential was issued." &&
    (code === "unauthorized" || code === "invalid_bootstrap_secret")
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  if (
    status === 403 &&
    type === "https://terminalq.local/problems/forbidden" &&
    title === "Forbidden" &&
    detail === "Request host, origin or authorization is not permitted." &&
    (code === "forbidden_host" || code === "forbidden_origin" || code === "forbidden")
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  if (
    status === 404 &&
    type === "https://terminalq.local/problems/not-found" &&
    title === "Not found" &&
    detail === "The requested resource is not available." &&
    (code === "room_not_found" || code === "not_found")
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  if (
    status === 409 &&
    type === "https://terminalq.local/problems/submission-conflict" &&
    title === "Conflict" &&
    detail === "The submission could not be accepted because of a conflict." &&
    (code === "conflicting_idempotency_key" || code === "stale_revision")
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  if (
    status === 409 &&
    type === "https://terminalq.local/problems/stale-revision-conflict" &&
    title === "Conflict" &&
    detail === "The preferences revision is stale." &&
    code === "stale_revision"
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  if (
    status === 500 &&
    type === "https://terminalq.local/problems/internal-error" &&
    title === "Internal error" &&
    detail === "An internal error occurred." &&
    code === "internal_error"
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  if (
    status === 503 &&
    type === "https://terminalq.local/problems/unavailable" &&
    title === "Service unavailable" &&
    detail === "The store is temporarily unavailable." &&
    code === "store_unavailable"
  ) {
    return Object.freeze({ type, title, status, detail, code, instance });
  }

  throw new ApiPayloadError();
}

export async function parseProblemResponse(
  response: Response,
): Promise<ApiProblemError | ApiResponseError> {
  if (!Number.isInteger(response.status) || response.status < 100 || response.status > 599) {
    throw new ApiPayloadError();
  }
  const contentType =
    response.headers && typeof response.headers.get === "function"
      ? response.headers.get("content-type")
      : null;
  if (!isProblemMediaType(contentType)) {
    return new ApiResponseError(response.status);
  }
  if (response.status < 400 || response.status > 599) {
    throw new ApiPayloadError();
  }
  const rawPayload = await readResponseBodyText(response, MAX_PROBLEM_PAYLOAD_BYTES);
  const problem = parseProblemText(rawPayload, response.status);
  return new ApiProblemError(problem);
}

const PREFERENCES_KEYS = [
  "principal_id",
  "last_selected_room_id",
  "last_selected_status",
  "unavailable_notice",
  "revision",
  "updated_at",
] as const satisfies readonly (keyof Preferences)[];

const FILING_STEP_KEYS = [
  "step_id",
  "label",
  "status",
  "started_at",
  "completed_at",
] as const satisfies readonly (keyof FilingStep)[];

const FILING_PROGRESS_KEYS = [
  "submission_id",
  "room_id",
  "status",
  "steps",
  "started_at",
  "completed_at",
  "scope_explanation",
] as const satisfies readonly (keyof FilingProgress)[];

const DISPATCH_SUMMARY_KEYS = [
  "contribution_id",
  "author",
  "title",
  "summary",
  "stance",
] as const satisfies readonly (keyof DispatchSummary)[];

const SUBMISSION_RESULT_KEYS = [
  "submission_id",
  "room_id",
  "status",
  "scope_explanation",
  "revision",
  "filing",
  "dispatches",
  "artifact_ids",
  "lede",
  "generated_at",
] as const satisfies readonly (keyof SubmissionResult)[];

export function isIdentifier(value: unknown): value is Identifier {
  return typeof value === "string" && IDENTIFIER_PATTERN.test(value);
}

function isNullableTimestamp(value: unknown): value is string | null {
  return value === null || (typeof value === "string" && isUtcTimestamp(value));
}

export function isPrincipalSummary(value: unknown): value is PrincipalSummary {
  if (!isRecord(value)) {
    return false;
  }
  const keys = Object.keys(value);
  const requiredOk =
    Object.hasOwn(value, "principal_id") &&
    Object.hasOwn(value, "kind") &&
    Object.hasOwn(value, "display_name");
  const allowedOk = keys.every(
    (key) => key === "principal_id" || key === "kind" || key === "display_name" || key === "handle",
  );
  return (
    requiredOk &&
    allowedOk &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    (value.handle === undefined || typeof value.handle === "string")
  );
}

function isFilingStep(value: unknown): value is FilingStep {
  if (!isRecord(value) || !hasExactKeys(value, FILING_STEP_KEYS)) {
    return false;
  }
  return (
    isIdentifier(value.step_id) &&
    typeof value.label === "string" &&
    (value.status === "pending" ||
      value.status === "active" ||
      value.status === "complete" ||
      value.status === "skipped") &&
    isNullableTimestamp(value.started_at) &&
    isNullableTimestamp(value.completed_at)
  );
}

function isFilingProgress(value: unknown): value is FilingProgress {
  if (!isRecord(value) || !hasExactKeys(value, FILING_PROGRESS_KEYS)) {
    return false;
  }
  if (
    !isIdentifier(value.submission_id) ||
    !isIdentifier(value.room_id) ||
    (value.status !== "filed" && value.status !== "unsupported") ||
    !Array.isArray(value.steps) ||
    !value.steps.every(isFilingStep) ||
    typeof value.started_at !== "string" ||
    !isUtcTimestamp(value.started_at) ||
    !isNullableTimestamp(value.completed_at)
  ) {
    return false;
  }
  return value.status === "filed"
    ? value.scope_explanation === null
    : typeof value.scope_explanation === "string" && value.scope_explanation.length >= 1;
}

function isDispatchSummary(value: unknown): value is DispatchSummary {
  if (!isRecord(value) || !hasExactKeys(value, DISPATCH_SUMMARY_KEYS)) {
    return false;
  }
  return (
    isIdentifier(value.contribution_id) &&
    isPrincipalSummary(value.author) &&
    typeof value.title === "string" &&
    typeof value.summary === "string" &&
    (value.stance === "supports" || value.stance === "challenges" || value.stance === "neutral")
  );
}

function parseSubmissionResultText(rawPayload: string): SubmissionResult {
  const exactIntegers = scanJsonObjectWithoutDuplicateKeys(rawPayload, revisionExactIntegerKeys);
  const exactRevision = exactIntegers?.get("revision");
  if (!exactIntegers || typeof exactRevision !== "number") {
    throw new ApiPayloadError();
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  if (!isRecord(parsed) || !hasExactKeys(parsed, SUBMISSION_RESULT_KEYS)) {
    throw new ApiPayloadError();
  }
  if (
    !isIdentifier(parsed.submission_id) ||
    !isIdentifier(parsed.room_id) ||
    (parsed.status !== "filed" && parsed.status !== "unsupported") ||
    !isFilingProgress(parsed.filing) ||
    parsed.filing.submission_id !== parsed.submission_id ||
    parsed.filing.room_id !== parsed.room_id ||
    parsed.filing.status !== parsed.status ||
    !Array.isArray(parsed.dispatches) ||
    !parsed.dispatches.every(isDispatchSummary) ||
    !Array.isArray(parsed.artifact_ids) ||
    !parsed.artifact_ids.every(isIdentifier) ||
    typeof parsed.generated_at !== "string" ||
    !isUtcTimestamp(parsed.generated_at)
  ) {
    throw new ApiPayloadError();
  }
  if (parsed.status === "filed") {
    if (
      parsed.scope_explanation !== null ||
      typeof parsed.lede !== "string" ||
      parsed.lede.length === 0 ||
      parsed.dispatches.length === 0 ||
      parsed.artifact_ids.length === 0
    ) {
      throw new ApiPayloadError();
    }
  } else {
    if (
      typeof parsed.scope_explanation !== "string" ||
      parsed.scope_explanation.length === 0 ||
      parsed.lede !== null ||
      parsed.dispatches.length !== 0 ||
      parsed.artifact_ids.length !== 0
    ) {
      throw new ApiPayloadError();
    }
  }
  return { ...(parsed as unknown as SubmissionResult), revision: exactRevision };
}

export function hasAllowedKeys(
  value: Record<string, unknown>,
  required: readonly string[],
  optional: readonly string[] = [],
): boolean {
  const allowed = new Set([...required, ...optional]);
  return (
    required.every((key) => Object.hasOwn(value, key)) &&
    Object.keys(value).every((key) => allowed.has(key))
  );
}

export function isSafeIntegerAtLeast(value: unknown, minimum: number): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= minimum;
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

function isIdentifierArray(value: unknown): value is Identifier[] {
  return Array.isArray(value) && value.every(isIdentifier);
}

function isRoomDescriptor(value: unknown, expectedRoomId?: Identifier): value is RoomDescriptor {
  if (
    !isRecord(value) ||
    !hasExactKeys(value, [
      "room_id",
      "title",
      "profile",
      "owner_principal_id",
      "revision",
      "created_at",
    ])
  ) {
    return false;
  }
  return (
    isIdentifier(value.room_id) &&
    (expectedRoomId === undefined || value.room_id === expectedRoomId) &&
    typeof value.title === "string" &&
    (value.profile === "night_wire" || value.profile === "general") &&
    isIdentifier(value.owner_principal_id) &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at)
  );
}

function isWatermark(value: unknown): value is Watermark {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["event_seq", "captured_at"]) &&
    isSafeIntegerAtLeast(value.event_seq, 0) &&
    typeof value.captured_at === "string" &&
    isUtcTimestamp(value.captured_at)
  );
}

function isParticipant(value: unknown): value is Participant {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["principal_id", "kind", "display_name", "role", "status", "joined_at"],
      ["handle", "specialty"],
    ) &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    (value.handle === undefined || typeof value.handle === "string") &&
    (value.role === "owner" || value.role === "member" || value.role === "bot") &&
    (value.specialty === undefined ||
      value.specialty === null ||
      typeof value.specialty === "string") &&
    (value.status === "active" || value.status === "invited" || value.status === "removed") &&
    typeof value.joined_at === "string" &&
    isUtcTimestamp(value.joined_at)
  );
}

function isContribution(value: unknown, roomId: Identifier): value is Contribution {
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
      ["stance", "linked_contribution_ids"],
    ) &&
    isIdentifier(value.contribution_id) &&
    value.room_id === roomId &&
    isSafeIntegerAtLeast(value.order, 1) &&
    isPrincipalSummary(value.author) &&
    (value.kind === "message" || value.kind === "dispatch" || value.kind === "synthesis") &&
    typeof value.title === "string" &&
    typeof value.summary === "string" &&
    typeof value.body === "string" &&
    (value.status === "filing" || value.status === "filed" || value.status === "superseded") &&
    (value.stance === undefined ||
      value.stance === null ||
      value.stance === "supports" ||
      value.stance === "challenges" ||
      value.stance === "neutral") &&
    isSafeIntegerAtLeast(value.revision, 1) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    isIdentifierArray(value.evidence_ids) &&
    (value.linked_contribution_ids === undefined || isIdentifierArray(value.linked_contribution_ids))
  );
}

function isDissentItem(value: unknown): value is DissentItem {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "dissent_id",
      "contributor",
      "label",
      "position",
      "rationale",
      "evidence_ids",
    ]) &&
    isIdentifier(value.dissent_id) &&
    isPrincipalSummary(value.contributor) &&
    (value.label === "challenge" || value.label === "objection") &&
    typeof value.position === "string" &&
    typeof value.rationale === "string" &&
    isIdentifierArray(value.evidence_ids)
  );
}

function isBriefingArtifact(value: Record<string, unknown>): boolean {
  return (
    hasAllowedKeys(
      value,
      [
        "artifact_id",
        "room_id",
        "kind",
        "revision",
        "created_at",
        "title",
        "lede",
        "version",
        "status",
        "contribution_ids",
        "evidence_ids",
      ],
      ["supersedes"],
    ) &&
    typeof value.title === "string" &&
    typeof value.lede === "string" &&
    isSafeIntegerAtLeast(value.version, 1) &&
    (value.supersedes === undefined ||
      value.supersedes === null ||
      isIdentifier(value.supersedes)) &&
    isIdentifierArray(value.contribution_ids) &&
    isIdentifierArray(value.evidence_ids)
  );
}

function isMandateArtifact(value: Record<string, unknown>): boolean {
  const cap = value.cap;
  const targets = value.targets;
  return (
    hasExactKeys(value, [
      "artifact_id",
      "room_id",
      "kind",
      "revision",
      "created_at",
      "mandate_text",
      "risk_band",
      "cap",
      "targets",
      "status",
    ]) &&
    typeof value.mandate_text === "string" &&
    typeof value.risk_band === "string" &&
    isRecord(cap) &&
    hasExactKeys(cap, ["max_weight_pct", "cap_label", "cap_status", "cap_detail"]) &&
    isFiniteNumber(cap.max_weight_pct) &&
    typeof cap.cap_label === "string" &&
    (cap.cap_status === "within_cap" ||
      cap.cap_status === "above_cap" ||
      cap.cap_status === "not_evaluated") &&
    typeof cap.cap_detail === "string" &&
    Array.isArray(targets) &&
    targets.every(
      (target) =>
        isRecord(target) &&
        hasExactKeys(target, [
          "target_id",
          "label",
          "target_pct",
          "target_display",
          "status_label",
          "detail",
        ]) &&
        isIdentifier(target.target_id) &&
        typeof target.label === "string" &&
        isFiniteNumber(target.target_pct) &&
        typeof target.target_display === "string" &&
        typeof target.status_label === "string" &&
        typeof target.detail === "string",
    )
  );
}

function isBookArtifact(value: Record<string, unknown>): boolean {
  const totals = value.totals;
  return (
    hasExactKeys(value, [
      "artifact_id",
      "room_id",
      "kind",
      "revision",
      "created_at",
      "as_of",
      "positions",
      "totals",
      "warnings",
      "status",
    ]) &&
    typeof value.as_of === "string" &&
    isUtcTimestamp(value.as_of) &&
    Array.isArray(value.positions) &&
    value.positions.every(
      (position) =>
        isRecord(position) &&
        hasExactKeys(position, [
          "position_id",
          "symbol",
          "name",
          "weight_pct",
          "weight_display",
          "market_value",
          "market_value_display",
          "status_label",
        ]) &&
        isIdentifier(position.position_id) &&
        typeof position.symbol === "string" &&
        typeof position.name === "string" &&
        isFiniteNumber(position.weight_pct) &&
        typeof position.weight_display === "string" &&
        isFiniteNumber(position.market_value) &&
        typeof position.market_value_display === "string" &&
        typeof position.status_label === "string",
    ) &&
    isRecord(totals) &&
    hasExactKeys(totals, ["market_value", "market_value_display", "position_count"]) &&
    isFiniteNumber(totals.market_value) &&
    typeof totals.market_value_display === "string" &&
    isSafeIntegerAtLeast(totals.position_count, 0) &&
    isStringArray(value.warnings)
  );
}

function isLedgerArtifact(value: Record<string, unknown>): boolean {
  return (
    hasExactKeys(value, [
      "artifact_id",
      "room_id",
      "kind",
      "revision",
      "created_at",
      "entries",
      "status",
    ]) &&
    Array.isArray(value.entries) &&
    value.entries.every(
      (entry) =>
        isRecord(entry) &&
        hasExactKeys(entry, [
          "entry_id",
          "recorded_at",
          "label",
          "detail",
          "status_label",
          "amount",
          "amount_display",
        ]) &&
        isIdentifier(entry.entry_id) &&
        typeof entry.recorded_at === "string" &&
        isUtcTimestamp(entry.recorded_at) &&
        typeof entry.label === "string" &&
        typeof entry.detail === "string" &&
        typeof entry.status_label === "string" &&
        isFiniteNumber(entry.amount) &&
        typeof entry.amount_display === "string",
    )
  );
}

function isVerdictArtifact(value: Record<string, unknown>): boolean {
  return (
    hasExactKeys(value, [
      "artifact_id",
      "room_id",
      "kind",
      "revision",
      "created_at",
      "verdict",
      "verdict_code",
      "confidence_label",
      "dissent",
      "status",
    ]) &&
    typeof value.verdict === "string" &&
    typeof value.verdict_code === "string" &&
    typeof value.confidence_label === "string" &&
    Array.isArray(value.dissent) &&
    value.dissent.every(isDissentItem)
  );
}

function isWatchlistArtifact(value: Record<string, unknown>): boolean {
  return (
    hasExactKeys(value, [
      "artifact_id",
      "room_id",
      "kind",
      "revision",
      "created_at",
      "items",
      "status",
    ]) &&
    Array.isArray(value.items) &&
    value.items.every(
      (item) =>
        isRecord(item) &&
        hasExactKeys(item, [
          "item_id",
          "symbol",
          "label",
          "observation_display",
          "status_label",
          "note",
          "observation_time",
          "evidence_ids",
        ]) &&
        isIdentifier(item.item_id) &&
        typeof item.symbol === "string" &&
        typeof item.label === "string" &&
        typeof item.observation_display === "string" &&
        typeof item.status_label === "string" &&
        typeof item.note === "string" &&
        typeof item.observation_time === "string" &&
        isUtcTimestamp(item.observation_time) &&
        isIdentifierArray(item.evidence_ids),
    )
  );
}

function isArtifact(value: unknown, roomId: Identifier): value is Artifact {
  if (
    !isRecord(value) ||
    !isIdentifier(value.artifact_id) ||
    value.room_id !== roomId ||
    typeof value.kind !== "string" ||
    !isSafeIntegerAtLeast(value.revision, 1) ||
    typeof value.created_at !== "string" ||
    !isUtcTimestamp(value.created_at) ||
    (value.status !== "current" && value.status !== "superseded")
  ) {
    return false;
  }
  switch (value.kind) {
    case "briefing":
      return isBriefingArtifact(value);
    case "mandate":
      return isMandateArtifact(value);
    case "book":
      return isBookArtifact(value);
    case "ledger":
      return isLedgerArtifact(value);
    case "verdict":
      return isVerdictArtifact(value);
    case "watchlist":
      return isWatchlistArtifact(value);
    default:
      return false;
  }
}

function isSourceLicenseClass(value: unknown): boolean {
  return (
    value === "open_government" ||
    value === "open_reference" ||
    value === "personal_free_tier" ||
    value === "byo_commercial" ||
    value === "user_supplied"
  );
}

function isEvidenceItem(value: unknown, roomId: Identifier): value is EvidenceItem {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "evidence_id",
        "room_id",
        "source_name",
        "source_kind",
        "title",
        "locator",
        "excerpt",
        "observation_time",
        "retrieved_at",
      ],
      ["license_class", "redistribution_allowed", "attribution_text"],
    ) &&
    isIdentifier(value.evidence_id) &&
    value.room_id === roomId &&
    typeof value.source_name === "string" &&
    (value.source_kind === "filing" ||
      value.source_kind === "market_data" ||
      value.source_kind === "portfolio" ||
      value.source_kind === "calculation" ||
      value.source_kind === "document") &&
    typeof value.title === "string" &&
    typeof value.locator === "string" &&
    typeof value.excerpt === "string" &&
    typeof value.observation_time === "string" &&
    isUtcTimestamp(value.observation_time) &&
    typeof value.retrieved_at === "string" &&
    isUtcTimestamp(value.retrieved_at) &&
    (value.license_class === undefined || isSourceLicenseClass(value.license_class)) &&
    (value.redistribution_allowed === undefined ||
      typeof value.redistribution_allowed === "boolean") &&
    (value.attribution_text === undefined ||
      value.attribution_text === null ||
      (typeof value.attribution_text === "string" &&
        value.attribution_text.length >= 1 &&
        value.attribution_text.length <= 320))
  );
}

function isSnapshotCounts(value: unknown): value is SnapshotCounts {
  return (
    isRecord(value) &&
    hasExactKeys(value, [
      "participants",
      "human_participants",
      "bot_participants",
      "contributions",
      "messages",
      "dispatches",
      "syntheses",
      "evidence_items",
      "dissent_items",
    ]) &&
    isSafeIntegerAtLeast(value.participants, 0) &&
    isSafeIntegerAtLeast(value.human_participants, 0) &&
    isSafeIntegerAtLeast(value.bot_participants, 0) &&
    isSafeIntegerAtLeast(value.contributions, 0) &&
    isSafeIntegerAtLeast(value.messages, 0) &&
    isSafeIntegerAtLeast(value.dispatches, 0) &&
    isSafeIntegerAtLeast(value.syntheses, 0) &&
    isSafeIntegerAtLeast(value.evidence_items, 0) &&
    isSafeIntegerAtLeast(value.dissent_items, 0)
  );
}

export function isValidRoomSnapshot(
  value: unknown,
  expectedRoomId?: Identifier,
): value is RoomSnapshot {
  if (
    !isRecord(value) ||
    !hasAllowedKeys(
      value,
      [
        "room",
        "mode",
        "synthetic",
        "revision",
        "watermark",
        "participants",
        "contributions",
        "artifacts",
        "evidence",
        "counts",
        "generated_at",
      ],
      ["filing"],
    ) ||
    !isRoomDescriptor(value.room, expectedRoomId)
  ) {
    return false;
  }
  const roomId = value.room.room_id;
  return (
    (value.mode === "synthetic" || value.mode === "live") &&
    typeof value.synthetic === "boolean" &&
    value.synthetic === (value.mode === "synthetic") &&
    isSafeIntegerAtLeast(value.revision, 0) &&
    isWatermark(value.watermark) &&
    Array.isArray(value.participants) &&
    value.participants.every(isParticipant) &&
    Array.isArray(value.contributions) &&
    value.contributions.every((contribution) => isContribution(contribution, roomId)) &&
    Array.isArray(value.artifacts) &&
    value.artifacts.every((artifact) => isArtifact(artifact, roomId)) &&
    Array.isArray(value.evidence) &&
    value.evidence.every((evidence) => isEvidenceItem(evidence, roomId)) &&
    isSnapshotCounts(value.counts) &&
    (value.filing === undefined ||
      (isFilingProgress(value.filing) && value.filing.room_id === roomId)) &&
    typeof value.generated_at === "string" &&
    isUtcTimestamp(value.generated_at)
  );
}

export function parseRoomSnapshotText(
  rawPayload: string,
  expectedRoomId?: Identifier,
): RoomSnapshot {
  if (UTF8_ENCODER.encode(rawPayload).byteLength > MAX_JSON_PAYLOAD_BYTES) {
    throw new ApiPayloadError();
  }
  const exactIntegers = scanJsonObjectWithoutDuplicateKeys(rawPayload, revisionExactIntegerKeys);
  const exactRevision = exactIntegers?.get("revision");
  if (!exactIntegers || typeof exactRevision !== "number") {
    throw new ApiPayloadError();
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  if (!isValidRoomSnapshot(parsed, expectedRoomId)) {
    throw new ApiPayloadError();
  }
  return {
    ...parsed,
    revision: exactRevision,
    watermark: {
      ...parsed.watermark,
      event_seq: parsed.watermark.event_seq === 0 ? 0 : parsed.watermark.event_seq,
    },
  };
}

export function hasJsonObjectWithoutDuplicateKeys(rawPayload: string): boolean {
  return scanJsonObjectWithoutDuplicateKeys(rawPayload, emptyExactIntegerKeys) !== null;
}

const emptyExactIntegerKeys: ReadonlySet<string> = new Set<string>();

function parsePreferencesText(rawPayload: string): Preferences {
  const exactIntegers = scanJsonObjectWithoutDuplicateKeys(rawPayload, revisionExactIntegerKeys);
  const exactRevision = exactIntegers?.get("revision");
  if (!exactIntegers || typeof exactRevision !== "number") {
    throw new ApiPayloadError();
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawPayload);
  } catch {
    throw new ApiPayloadError();
  }
  if (!isRecord(parsed) || !hasExactKeys(parsed, PREFERENCES_KEYS)) {
    throw new ApiPayloadError();
  }
  if (
    !isIdentifier(parsed.principal_id) ||
    typeof parsed.updated_at !== "string" ||
    !isUtcTimestamp(parsed.updated_at)
  ) {
    throw new ApiPayloadError();
  }
  if (parsed.last_selected_status === "available") {
    if (!isIdentifier(parsed.last_selected_room_id) || parsed.unavailable_notice !== null) {
      throw new ApiPayloadError();
    }
  } else if (parsed.last_selected_status === "unavailable") {
    if (
      !isIdentifier(parsed.last_selected_room_id) ||
      typeof parsed.unavailable_notice !== "string" ||
      parsed.unavailable_notice.length === 0
    ) {
      throw new ApiPayloadError();
    }
  } else if (parsed.last_selected_status === "none") {
    if (parsed.last_selected_room_id !== null || parsed.unavailable_notice !== null) {
      throw new ApiPayloadError();
    }
  } else {
    throw new ApiPayloadError();
  }
  return { ...(parsed as unknown as Preferences), revision: exactRevision };
}

function clonePendingInput<TInput>(value: TInput): TInput {
  return structuredClone(value);
}

/**
 * Coordinates a pending user input draft (for example a submission or preference update)
 * across an asynchronous API call: clears the draft only when the request succeeds without
 * intervening edits, and preserves pending user input verbatim while rethrowing typed
 * `ApiProblemError` instances on conflict (`409`) or other request failures.
 */
export function createPendingInputController<TInput>(
  initialInput: TInput | null = null,
): PendingInputController<TInput> {
  let pendingInput: TInput | null = initialInput === null ? null : clonePendingInput(initialInput);
  let lastProblem: ApiProblemError | null = null;
  let inFlightCount = 0;
  let editVersion = 0;
  let attemptSeq = 0;

  return {
    getState(): PendingInputState<TInput> {
      return Object.freeze({
        pendingInput: pendingInput === null ? null : clonePendingInput(pendingInput),
        lastProblem,
        hasConflict: lastProblem?.isConflict ?? false,
        submitting: inFlightCount > 0,
      });
    },

    setPendingInput(input: TInput | null): void {
      editVersion += 1;
      pendingInput = input === null ? null : clonePendingInput(input);
    },

    clearProblem(): void {
      lastProblem = null;
    },

    async submit<TResult>(operation: (input: TInput) => Promise<TResult>): Promise<TResult> {
      if (pendingInput === null) {
        throw new Error("No pending user input to submit");
      }
      const submittedVersion = editVersion;
      const submittedDraft = clonePendingInput(pendingInput);
      attemptSeq += 1;
      const myAttempt = attemptSeq;
      inFlightCount += 1;
      try {
        const result = await operation(submittedDraft);
        if (editVersion === submittedVersion && myAttempt === attemptSeq) {
          pendingInput = null;
        }
        if (myAttempt === attemptSeq) {
          lastProblem = null;
        }
        return result;
      } catch (error) {
        if (myAttempt === attemptSeq) {
          lastProblem = isApiProblemError(error) ? error : null;
        }
        throw error;
      } finally {
        inFlightCount -= 1;
      }
    },
  };
}

export function createApiClient(options: ApiClientOptions = {}): ApiClient {
  const baseUrl = options.baseUrl ?? "/api/v1";
  const request = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);

  return {
    async listRooms(signal) {
      const response = await request(apiUrl(baseUrl, "rooms"), {
        credentials: "same-origin",
        headers: { Accept: "application/json, application/problem+json" },
        signal,
      });

      if (!response.ok) {
        throw await parseProblemResponse(response);
      }

      const rawPayload = await readResponseBodyText(response);
      return parseRoomListText(rawPayload);
    },

    async getRoomSnapshot(roomId, signal) {
      if (!IDENTIFIER_PATTERN.test(roomId)) {
        throw new RangeError("Invalid room identifier");
      }
      const response = await request(apiUrl(baseUrl, `rooms/${roomId}/snapshot`), {
        credentials: "same-origin",
        headers: { Accept: "application/json, application/problem+json" },
        signal,
      });

      if (!response.ok) {
        throw await parseProblemResponse(response);
      }

      const rawPayload = await readResponseBodyText(response);
      return parseRoomSnapshotText(rawPayload, roomId);
    },

    async createSubmission(roomId, submission, signal) {
      if (!IDENTIFIER_PATTERN.test(roomId)) {
        throw new RangeError("Invalid room identifier");
      }
      const response = await request(apiUrl(baseUrl, `rooms/${roomId}/submissions`), {
        method: "POST",
        credentials: "same-origin",
        headers: {
          Accept: "application/json, application/problem+json",
          "Content-Type": "application/json",
        },
        body: JSON.stringify(submission),
        signal,
      });

      if (!response.ok) {
        throw await parseProblemResponse(response);
      }

      const rawPayload = await readResponseBodyText(response);
      return parseSubmissionResultText(rawPayload);
    },

    async updatePreferences(update, signal) {
      const response = await request(apiUrl(baseUrl, "preferences"), {
        method: "PUT",
        credentials: "same-origin",
        headers: {
          Accept: "application/json, application/problem+json",
          "Content-Type": "application/json",
        },
        body: JSON.stringify(update),
        signal,
      });

      if (!response.ok) {
        throw await parseProblemResponse(response);
      }

      const rawPayload = await readResponseBodyText(response);
      return parsePreferencesText(rawPayload);
    },
  };
}
