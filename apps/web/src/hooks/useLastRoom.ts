import { useEffect, useState } from "react";

const PREFERENCES_PATH = "/api/v1/preferences";
const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const UTC_TIMESTAMP_PATTERN = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/;
const UNAVAILABLE_NOTICE = "The saved room is no longer available.";
const UNAUTHORIZED_NOTICE = "Sign in to reopen your saved room.";
const ERROR_NOTICE = "The saved room could not be restored.";
const PREFERENCE_KEYS = new Set([
  "principal_id",
  "last_selected_room_id",
  "last_selected_status",
  "unavailable_notice",
  "revision",
  "updated_at",
]);
const FILING_KEYS = new Set([
  "submission_id",
  "room_id",
  "status",
  "steps",
  "started_at",
  "completed_at",
  "scope_explanation",
]);
const FILING_STEP_KEYS = new Set([
  "step_id",
  "label",
  "status",
  "started_at",
  "completed_at",
]);

type JsonObject = Record<string, unknown>;

export interface RoomSnapshot extends JsonObject {
  room: JsonObject & {
    room_id: string;
    title: string;
    profile: string;
    owner_principal_id: string;
    revision: number;
    created_at: string;
  };
  mode: string;
  synthetic: boolean;
  revision: number;
  watermark: JsonObject & { event_seq: number; captured_at: string };
  participants: JsonObject[];
  contributions: Array<JsonObject & { room_id: string }>;
  artifacts: Array<JsonObject & { artifact_id: string; room_id: string; kind: string }>;
  evidence: Array<JsonObject & { evidence_id: string; room_id: string }>;
  counts: JsonObject;
  generated_at: string;
  filing?: JsonObject;
}

export type LastRoomState =
  | { status: "loading"; roomId: null; snapshot: null; notice: null }
  | { status: "ready"; roomId: string; snapshot: RoomSnapshot; notice: null }
  | { status: "empty"; roomId: null; snapshot: null; notice: null }
  | { status: "unavailable"; roomId: null; snapshot: null; notice: string }
  | { status: "unauthorized"; roomId: null; snapshot: null; notice: string }
  | { status: "error"; roomId: null; snapshot: null; notice: string };

const LOADING: LastRoomState = {
  status: "loading",
  roomId: null,
  snapshot: null,
  notice: null,
};

function safeState(
  status: "unavailable" | "unauthorized" | "error",
  notice: string,
): LastRoomState {
  return { status, roomId: null, snapshot: null, notice };
}

function isObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasOnlyKeys(value: JsonObject, allowed: ReadonlySet<string>): boolean {
  const keys = Object.keys(value);
  return keys.length === allowed.size && keys.every((key) => allowed.has(key));
}

function hasContractKeys(
  value: JsonObject,
  required: readonly string[],
  optional: readonly string[] = [],
): boolean {
  const allowed = new Set([...required, ...optional]);
  return (
    required.every((key) => Object.prototype.hasOwnProperty.call(value, key)) &&
    Object.keys(value).every((key) => allowed.has(key))
  );
}

function isIdentifier(value: unknown): value is string {
  return typeof value === "string" && IDENTIFIER_PATTERN.test(value);
}

function isTimestamp(value: unknown): value is string {
  return (
    typeof value === "string" &&
    UTC_TIMESTAMP_PATTERN.test(value) &&
    Number.isFinite(Date.parse(value))
  );
}

function isInteger(value: unknown, minimum: number): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= minimum;
}

function hasPreferenceShape(value: unknown): value is JsonObject {
  if (!isObject(value)) {
    return false;
  }
  return (
    hasOnlyKeys(value, PREFERENCE_KEYS) &&
    isIdentifier(value.principal_id) &&
    (value.last_selected_status === "available" ||
      value.last_selected_status === "unavailable" ||
      value.last_selected_status === "none") &&
    isInteger(value.revision, 0) &&
    isTimestamp(value.updated_at)
  );
}

function isNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

function isIdentifierArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every(isIdentifier);
}

function isPrincipalSummary(value: unknown): value is JsonObject {
  return (
    isObject(value) &&
    hasContractKeys(value, ["principal_id", "kind", "display_name"], ["handle"]) &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    (value.handle === undefined || typeof value.handle === "string")
  );
}

function isRoom(value: unknown, roomId: string): value is RoomSnapshot["room"] {
  return (
    isObject(value) &&
    hasContractKeys(value, [
      "room_id",
      "title",
      "profile",
      "owner_principal_id",
      "revision",
      "created_at",
    ]) &&
    value.room_id === roomId &&
    typeof value.title === "string" &&
    (value.profile === "night_wire" || value.profile === "general") &&
    isIdentifier(value.owner_principal_id) &&
    isInteger(value.revision, 0) &&
    isTimestamp(value.created_at)
  );
}

function isParticipant(value: unknown): value is JsonObject {
  return (
    isObject(value) &&
    hasContractKeys(
      value,
      ["principal_id", "kind", "display_name", "role", "status", "joined_at"],
      ["handle", "specialty"],
    ) &&
    isIdentifier(value.principal_id) &&
    (value.kind === "human" || value.kind === "bot") &&
    typeof value.display_name === "string" &&
    (value.handle === undefined || typeof value.handle === "string") &&
    (value.role === "owner" || value.role === "member" || value.role === "bot") &&
    (value.specialty === undefined || value.specialty === null || typeof value.specialty === "string") &&
    (value.status === "active" || value.status === "invited" || value.status === "removed") &&
    isTimestamp(value.joined_at)
  );
}

function isContribution(value: unknown, roomId: string): value is JsonObject & { room_id: string } {
  return (
    isObject(value) &&
    hasContractKeys(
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
    isInteger(value.order, 1) &&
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
    isInteger(value.revision, 1) &&
    isTimestamp(value.created_at) &&
    isIdentifierArray(value.evidence_ids) &&
    (value.linked_contribution_ids === undefined || isIdentifierArray(value.linked_contribution_ids))
  );
}

function hasArtifactBase(
  value: unknown,
  roomId: string,
): value is JsonObject & { artifact_id: string; room_id: string; kind: string } {
  return (
    isObject(value) &&
    isIdentifier(value.artifact_id) &&
    value.room_id === roomId &&
    typeof value.kind === "string" &&
    isInteger(value.revision, 1) &&
    isTimestamp(value.created_at) &&
    (value.status === "current" || value.status === "superseded")
  );
}

function isBriefingArtifact(value: JsonObject): boolean {
  return (
    hasContractKeys(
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
    isInteger(value.version, 1) &&
    (value.supersedes === undefined || value.supersedes === null || isIdentifier(value.supersedes)) &&
    isIdentifierArray(value.contribution_ids) &&
    isIdentifierArray(value.evidence_ids)
  );
}

function isMandateArtifact(value: JsonObject): boolean {
  const cap = value.cap;
  const targets = value.targets;
  return (
    hasContractKeys(value, [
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
    isObject(cap) &&
    hasContractKeys(cap, ["max_weight_pct", "cap_label", "cap_status", "cap_detail"]) &&
    isNumber(cap.max_weight_pct) &&
    typeof cap.cap_label === "string" &&
    (cap.cap_status === "within_cap" ||
      cap.cap_status === "above_cap" ||
      cap.cap_status === "not_evaluated") &&
    typeof cap.cap_detail === "string" &&
    Array.isArray(targets) &&
    targets.every(
      (target) =>
        isObject(target) &&
        hasContractKeys(target, [
          "target_id",
          "label",
          "target_pct",
          "target_display",
          "status_label",
          "detail",
        ]) &&
        isIdentifier(target.target_id) &&
        typeof target.label === "string" &&
        isNumber(target.target_pct) &&
        typeof target.target_display === "string" &&
        typeof target.status_label === "string" &&
        typeof target.detail === "string",
    )
  );
}

function isBookArtifact(value: JsonObject): boolean {
  const totals = value.totals;
  return (
    hasContractKeys(value, [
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
    isTimestamp(value.as_of) &&
    Array.isArray(value.positions) &&
    value.positions.every(
      (position) =>
        isObject(position) &&
        hasContractKeys(position, [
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
        isNumber(position.weight_pct) &&
        typeof position.weight_display === "string" &&
        isNumber(position.market_value) &&
        typeof position.market_value_display === "string" &&
        typeof position.status_label === "string",
    ) &&
    isObject(totals) &&
    hasContractKeys(totals, ["market_value", "market_value_display", "position_count"]) &&
    isNumber(totals.market_value) &&
    typeof totals.market_value_display === "string" &&
    isInteger(totals.position_count, 0) &&
    isStringArray(value.warnings)
  );
}

function isLedgerArtifact(value: JsonObject): boolean {
  return (
    hasContractKeys(value, [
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
        isObject(entry) &&
        hasContractKeys(entry, [
          "entry_id",
          "recorded_at",
          "label",
          "detail",
          "status_label",
          "amount",
          "amount_display",
        ]) &&
        isIdentifier(entry.entry_id) &&
        isTimestamp(entry.recorded_at) &&
        typeof entry.label === "string" &&
        typeof entry.detail === "string" &&
        typeof entry.status_label === "string" &&
        isNumber(entry.amount) &&
        typeof entry.amount_display === "string",
    )
  );
}

function isDissent(value: unknown): value is JsonObject {
  return (
    isObject(value) &&
    hasContractKeys(value, [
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

function isVerdictArtifact(value: JsonObject): boolean {
  return (
    hasContractKeys(value, [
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
    value.dissent.every(isDissent)
  );
}

function isWatchlistArtifact(value: JsonObject): boolean {
  return (
    hasContractKeys(value, [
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
        isObject(item) &&
        hasContractKeys(item, [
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
        isTimestamp(item.observation_time) &&
        isIdentifierArray(item.evidence_ids),
    )
  );
}

function isArtifact(
  value: unknown,
  roomId: string,
): value is JsonObject & { artifact_id: string; room_id: string; kind: string } {
  if (!hasArtifactBase(value, roomId)) {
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

function isEvidence(value: unknown, roomId: string): value is JsonObject & {
  evidence_id: string;
  room_id: string;
} {
  return (
    isObject(value) &&
    hasContractKeys(value, [
      "evidence_id",
      "room_id",
      "source_name",
      "source_kind",
      "title",
      "locator",
      "excerpt",
      "observation_time",
      "retrieved_at",
    ]) &&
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
    isTimestamp(value.observation_time) &&
    isTimestamp(value.retrieved_at)
  );
}

function isCounts(value: unknown): value is JsonObject {
  return (
    isObject(value) &&
    hasContractKeys(value, [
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
    isInteger(value.participants, 0) &&
    isInteger(value.human_participants, 0) &&
    isInteger(value.bot_participants, 0) &&
    isInteger(value.contributions, 0) &&
    isInteger(value.messages, 0) &&
    isInteger(value.dispatches, 0) &&
    isInteger(value.syntheses, 0) &&
    isInteger(value.evidence_items, 0) &&
    isInteger(value.dissent_items, 0)
  );
}

function isFiling(value: unknown, roomId: string): value is JsonObject {
  return (
    isObject(value) &&
    hasOnlyKeys(value, FILING_KEYS) &&
    isIdentifier(value.submission_id) &&
    value.room_id === roomId &&
    (value.status === "filed" || value.status === "unsupported") &&
    Array.isArray(value.steps) &&
    value.steps.every(
      (step) =>
        isObject(step) &&
        hasOnlyKeys(step, FILING_STEP_KEYS) &&
        isIdentifier(step.step_id) &&
        typeof step.label === "string" &&
        (step.status === "pending" ||
          step.status === "active" ||
          step.status === "complete" ||
          step.status === "skipped") &&
        (step.started_at === null || isTimestamp(step.started_at)) &&
        (step.completed_at === null || isTimestamp(step.completed_at)),
    ) &&
    isTimestamp(value.started_at) &&
    (value.completed_at === null || isTimestamp(value.completed_at)) &&
    ((value.status === "filed" && value.scope_explanation === null) ||
      (value.status === "unsupported" &&
        typeof value.scope_explanation === "string" &&
        value.scope_explanation.length > 0))
  );
}

function isSnapshot(value: unknown, roomId: string): value is RoomSnapshot {
  if (
    !isObject(value) ||
    !hasContractKeys(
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
    !isRoom(value.room, roomId)
  ) {
    return false;
  }
  return (
    (value.mode === "synthetic" || value.mode === "live") &&
    typeof value.synthetic === "boolean" &&
    value.synthetic === (value.mode === "synthetic") &&
    isInteger(value.revision, 0) &&
    isObject(value.watermark) &&
    hasContractKeys(value.watermark, ["event_seq", "captured_at"]) &&
    isInteger(value.watermark.event_seq, 0) &&
    isTimestamp(value.watermark.captured_at) &&
    Array.isArray(value.participants) &&
    value.participants.every(isParticipant) &&
    Array.isArray(value.contributions) &&
    value.contributions.every((contribution) => isContribution(contribution, roomId)) &&
    Array.isArray(value.artifacts) &&
    value.artifacts.every((artifact) => isArtifact(artifact, roomId)) &&
    Array.isArray(value.evidence) &&
    value.evidence.every((evidence) => isEvidence(evidence, roomId)) &&
    isCounts(value.counts) &&
    (value.filing === undefined || isFiling(value.filing, roomId)) &&
    isTimestamp(value.generated_at)
  );
}

async function get(path: string, signal: AbortSignal): Promise<Response> {
  return fetch(path, {
    method: "GET",
    credentials: "same-origin",
    headers: { Accept: "application/json" },
    signal,
  });
}

async function restoreLastRoom(signal: AbortSignal): Promise<LastRoomState> {
  try {
    const preferencesResponse = await get(PREFERENCES_PATH, signal);
    if (preferencesResponse.status === 401 || preferencesResponse.status === 403) {
      return safeState("unauthorized", UNAUTHORIZED_NOTICE);
    }
    if (!preferencesResponse.ok) {
      return safeState("error", ERROR_NOTICE);
    }

    const preferences: unknown = await preferencesResponse.json();
    if (!hasPreferenceShape(preferences)) {
      return safeState("error", ERROR_NOTICE);
    }

    if (
      preferences.last_selected_status === "none" &&
      preferences.last_selected_room_id === null &&
      preferences.unavailable_notice === null
    ) {
      return { status: "empty", roomId: null, snapshot: null, notice: null };
    }

    if (preferences.last_selected_status === "unavailable") {
      const unavailableRoomId = preferences.last_selected_room_id;
      const notice = preferences.unavailable_notice;
      if (!isIdentifier(unavailableRoomId)) {
        return safeState("unavailable", UNAVAILABLE_NOTICE);
      }
      if (typeof notice !== "string" || notice.length === 0) {
        return safeState("error", ERROR_NOTICE);
      }
      return safeState("unavailable", notice);
    }

    const roomId = preferences.last_selected_room_id;
    if (
      preferences.last_selected_status !== "available" ||
      !isIdentifier(roomId) ||
      preferences.unavailable_notice !== null
    ) {
      return safeState("error", ERROR_NOTICE);
    }

    const snapshotResponse = await get(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/snapshot`,
      signal,
    );
    if (snapshotResponse.status === 401) {
      return safeState("unauthorized", UNAUTHORIZED_NOTICE);
    }
    if (snapshotResponse.status === 403 || snapshotResponse.status === 404) {
      return safeState("unavailable", UNAVAILABLE_NOTICE);
    }
    if (!snapshotResponse.ok) {
      return safeState("error", ERROR_NOTICE);
    }

    const snapshot: unknown = await snapshotResponse.json();
    if (!isSnapshot(snapshot, roomId)) {
      return safeState("unavailable", UNAVAILABLE_NOTICE);
    }
    return { status: "ready", roomId, snapshot, notice: null };
  } catch {
    return safeState("error", ERROR_NOTICE);
  }
}

export function useLastRoom(): LastRoomState {
  const [state, setState] = useState<LastRoomState>(LOADING);

  useEffect(() => {
    const controller = new AbortController();
    let active = true;

    void restoreLastRoom(controller.signal).then((nextState) => {
      if (active) {
        setState(nextState);
      }
    });

    return () => {
      active = false;
      controller.abort();
    };
  }, []);

  return state;
}
