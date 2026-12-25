import { useCallback, useEffect, useRef, useState } from "react";

import type { RoomSnapshot as ContractRoomSnapshot } from "../api/client";

export interface DeskParticipant {
  principal_id: string;
  kind: "human" | "bot";
  display_name: string;
  handle?: string;
  role: "owner" | "member" | "bot";
  specialty?: string | null;
  status: "active" | "invited" | "removed";
  joined_at: string;
}

export interface DeskEvidenceItem {
  evidence_id: string;
  room_id: string;
  source_name: string;
  source_kind: "filing" | "market_data" | "portfolio" | "calculation" | "document";
  title: string;
  locator: string;
  excerpt: string;
  observation_time: string;
  retrieved_at: string;
}

export interface DeskContribution {
  contribution_id: string;
  room_id: string;
  order: number;
  author: { principal_id: string; kind: "human" | "bot"; display_name: string; handle?: string };
  kind: "message" | "dispatch" | "synthesis";
  title: string;
  summary: string;
  body: string;
  status: "filing" | "filed" | "superseded";
  stance?: "supports" | "challenges" | "neutral" | null;
  revision: number;
  created_at: string;
  evidence_ids: string[];
  linked_contribution_ids?: string[];
}

export interface DeskBriefingArtifact {
  artifact_id: string;
  room_id: string;
  kind: "briefing";
  revision: number;
  created_at: string;
  title: string;
  lede: string;
  version: number;
  status: "current" | "superseded";
  supersedes?: string | null;
  contribution_ids: string[];
  evidence_ids: string[];
}

export interface DeskMandateArtifact {
  artifact_id: string;
  room_id: string;
  kind: "mandate";
  revision: number;
  created_at: string;
  mandate_text: string;
  risk_band: string;
  cap: { max_weight_pct: number; cap_label: string; cap_status: "within_cap" | "above_cap" | "not_evaluated"; cap_detail: string };
  targets: { target_id: string; label: string; target_pct: number; target_display: string; status_label: string; detail: string }[];
  status: "current" | "superseded";
}

export interface DeskBookArtifact {
  artifact_id: string;
  room_id: string;
  kind: "book";
  revision: number;
  created_at: string;
  as_of: string;
  positions: { position_id: string; symbol: string; name: string; weight_pct: number; weight_display: string; market_value: number; market_value_display: string; status_label: string }[];
  totals: { market_value: number; market_value_display: string; position_count: number };
  warnings: string[];
  status: "current" | "superseded";
}

export interface DeskLedgerArtifact {
  artifact_id: string;
  room_id: string;
  kind: "ledger";
  revision: number;
  created_at: string;
  entries: { entry_id: string; recorded_at: string; label: string; detail: string; status_label: string; amount: number; amount_display: string }[];
  status: "current" | "superseded";
}

export interface DeskVerdictArtifact {
  artifact_id: string;
  room_id: string;
  kind: "verdict";
  revision: number;
  created_at: string;
  verdict: string;
  verdict_code: string;
  confidence_label: string;
  dissent: {
    dissent_id: string;
    contributor: { principal_id: string; kind: "human" | "bot"; display_name: string; handle?: string };
    label: "challenge" | "objection";
    position: string;
    rationale: string;
    evidence_ids: string[];
  }[];
  status: "current" | "superseded";
}

export interface DeskWatchlistArtifact {
  artifact_id: string;
  room_id: string;
  kind: "watchlist";
  revision: number;
  created_at: string;
  items: { item_id: string; symbol: string; label: string; observation_display: string; status_label: string; note: string; observation_time: string; evidence_ids: string[] }[];
  status: "current" | "superseded";
}

export type DeskArtifact =
  | DeskBriefingArtifact
  | DeskMandateArtifact
  | DeskBookArtifact
  | DeskLedgerArtifact
  | DeskVerdictArtifact
  | DeskWatchlistArtifact;

export interface DeskSnapshotCounts {
  participants: number;
  human_participants: number;
  bot_participants: number;
  contributions: number;
  messages: number;
  dispatches: number;
  syntheses: number;
  evidence_items: number;
  dissent_items: number;
}

export interface DeskRoomSnapshot {
  room: { room_id: string; title: string; profile: "night_wire" | "general"; owner_principal_id: string; revision: number; created_at: string };
  mode: "synthetic" | "live";
  synthetic: boolean;
  revision: number;
  watermark: { event_seq: number; captured_at: string };
  participants: DeskParticipant[];
  contributions: DeskContribution[];
  artifacts: DeskArtifact[];
  evidence: DeskEvidenceItem[];
  counts: DeskSnapshotCounts;
  filing?: {
    submission_id: string;
    room_id: string;
    status: "filed" | "unsupported";
    steps: { step_id: string; label: string; status: "pending" | "active" | "complete" | "skipped"; started_at: string | null; completed_at: string | null }[];
    started_at: string;
    completed_at: string | null;
    scope_explanation: string | null;
  };
  generated_at: string;
}

type AssertAssignable<To, From extends To> = [To, From];
type DeskContractParity = readonly [
  AssertAssignable<ContractRoomSnapshot, DeskRoomSnapshot>,
  AssertAssignable<DeskRoomSnapshot, ContractRoomSnapshot>,
];
const DESK_CONTRACT_PARITY: DeskContractParity | null = null;
void DESK_CONTRACT_PARITY;

export type DeskPanelKey = "mandate" | "book" | "ledger" | "verdict" | "watchlist";

export interface DeskPanelError {
  readonly title?: string;
  readonly detail: string;
  readonly code?: string;
  readonly retrying?: boolean;
}

export type DeskPanelErrors = Partial<Record<DeskPanelKey, DeskPanelError>>;

export type DeskSnapshotStatus = "idle" | "loading" | "ready" | "unavailable" | "unauthorized" | "error";

interface DeskSnapshotControls {
  readonly panelErrors: DeskPanelErrors;
  readonly retry: () => void;
  readonly retryPanel: (panel: DeskPanelKey) => void;
}

export type DeskSnapshotState =
  | ({ readonly status: "idle"; readonly roomId: null; readonly snapshot: null; readonly notice: null } & DeskSnapshotControls)
  | ({ readonly status: "loading"; readonly roomId: string; readonly snapshot: null; readonly notice: null } & DeskSnapshotControls)
  | ({ readonly status: "ready"; readonly roomId: string; readonly snapshot: DeskRoomSnapshot; readonly notice: null } & DeskSnapshotControls)
  | ({ readonly status: "unavailable" | "unauthorized" | "error"; readonly roomId: string; readonly snapshot: null; readonly notice: string } & DeskSnapshotControls);

export interface UseDeskSnapshotOptions {
  readonly roomId: string | null;
  readonly baseUrl?: string;
}

type JsonObject = Record<string, unknown>;

const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const UTC_TIMESTAMP_PATTERN = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?Z$/;
const UNAVAILABLE_NOTICE = "The saved room is no longer available.";
const UNAUTHORIZED_NOTICE = "Sign in to reopen your saved room.";
const ERROR_NOTICE = "The room snapshot could not be loaded.";
const PANEL_LABELS: Readonly<Record<DeskPanelKey, string>> = {
  mandate: "Mandate",
  book: "The book",
  ledger: "Ledger",
  verdict: "Verdict",
  watchlist: "Watchlist",
};
const EMPTY_PANEL_ERRORS: DeskPanelErrors = {};

interface InternalDeskState {
  readonly status: DeskSnapshotStatus;
  readonly roomId: string | null;
  readonly snapshot: DeskRoomSnapshot | null;
  readonly notice: string | null;
  readonly panelErrors: DeskPanelErrors;
}

type FetchOutcome =
  | { readonly ok: true; readonly snapshot: DeskRoomSnapshot }
  | { readonly ok: false; readonly status: "unavailable" | "unauthorized" | "error"; readonly notice: string };

const isObject = (v: unknown): v is JsonObject => typeof v === "object" && v !== null && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === "string";
const isId = (v: unknown): v is string => isStr(v) && IDENTIFIER_PATTERN.test(v);
const isInt = (v: unknown, min: number): v is number => typeof v === "number" && Number.isSafeInteger(v) && v >= min;
const isNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isStrArr = (v: unknown): v is string[] => Array.isArray(v) && v.every(isStr);
const isIdArr = (v: unknown): v is string[] => Array.isArray(v) && v.every(isId);

function hasKeys(v: JsonObject, req: readonly string[], opt: readonly string[] = []): boolean {
  const allowed = new Set([...req, ...opt]);
  return req.every((k) => Object.prototype.hasOwnProperty.call(v, k)) && Object.keys(v).every((k) => allowed.has(k));
}

function isTs(v: unknown): v is string {
  if (!isStr(v)) return false;
  const m = UTC_TIMESTAMP_PATTERN.exec(v);
  if (!m) return false;
  const [y, mo, d, h, mi, s] = m.slice(1).map(Number);
  const leap = y! % 4 === 0 && (y! % 100 !== 0 || y! % 400 === 0);
  const dim = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  return mo! >= 1 && mo! <= 12 && d! >= 1 && d! <= (dim[mo! - 1] ?? 0) && h! <= 23 && mi! <= 59 && s! <= 59;
}

function isPrincipal(v: unknown): boolean {
  return (
    isObject(v) &&
    hasKeys(v, ["principal_id", "kind", "display_name"], ["handle"]) &&
    isId(v.principal_id) &&
    (v.kind === "human" || v.kind === "bot") &&
    isStr(v.display_name) &&
    (v.handle === undefined || isStr(v.handle))
  );
}

function isParticipant(v: unknown): v is DeskParticipant {
  return (
    isObject(v) &&
    hasKeys(v, ["principal_id", "kind", "display_name", "role", "status", "joined_at"], ["handle", "specialty"]) &&
    isId(v.principal_id) &&
    (v.kind === "human" || v.kind === "bot") &&
    isStr(v.display_name) &&
    (v.handle === undefined || isStr(v.handle)) &&
    (v.role === "owner" || v.role === "member" || v.role === "bot") &&
    (v.specialty === undefined || v.specialty === null || isStr(v.specialty)) &&
    (v.status === "active" || v.status === "invited" || v.status === "removed") &&
    isTs(v.joined_at)
  );
}

function isContribution(v: unknown, roomId: string): v is DeskContribution {
  return (
    isObject(v) &&
    hasKeys(
      v,
      ["contribution_id", "room_id", "order", "author", "kind", "title", "summary", "body", "status", "revision", "created_at", "evidence_ids"],
      ["stance", "linked_contribution_ids"],
    ) &&
    isId(v.contribution_id) &&
    v.room_id === roomId &&
    isInt(v.order, 1) &&
    isPrincipal(v.author) &&
    (v.kind === "message" || v.kind === "dispatch" || v.kind === "synthesis") &&
    isStr(v.title) &&
    isStr(v.summary) &&
    isStr(v.body) &&
    (v.status === "filing" || v.status === "filed" || v.status === "superseded") &&
    (v.stance === undefined || v.stance === null || v.stance === "supports" || v.stance === "challenges" || v.stance === "neutral") &&
    isInt(v.revision, 1) &&
    isTs(v.created_at) &&
    isIdArr(v.evidence_ids) &&
    (v.linked_contribution_ids === undefined || isIdArr(v.linked_contribution_ids))
  );
}

function isArtifact(v: unknown, roomId: string): v is DeskArtifact {
  if (!isObject(v) || !isId(v.artifact_id) || v.room_id !== roomId || !isStr(v.kind) || !isInt(v.revision, 1) || !isTs(v.created_at) || (v.status !== "current" && v.status !== "superseded")) {
    return false;
  }
  switch (v.kind) {
    case "briefing":
      return hasKeys(v, ["artifact_id", "room_id", "kind", "revision", "created_at", "title", "lede", "version", "status", "contribution_ids", "evidence_ids"], ["supersedes"]) &&
        isStr(v.title) && isStr(v.lede) && isInt(v.version, 1) && (v.supersedes === undefined || v.supersedes === null || isId(v.supersedes)) && isIdArr(v.contribution_ids) && isIdArr(v.evidence_ids);
    case "mandate":
      return hasKeys(v, ["artifact_id", "room_id", "kind", "revision", "created_at", "mandate_text", "risk_band", "cap", "targets", "status"]) &&
        isStr(v.mandate_text) && isStr(v.risk_band) && isObject(v.cap) &&
        hasKeys(v.cap, ["max_weight_pct", "cap_label", "cap_status", "cap_detail"]) &&
        isNum(v.cap.max_weight_pct) && isStr(v.cap.cap_label) && (v.cap.cap_status === "within_cap" || v.cap.cap_status === "above_cap" || v.cap.cap_status === "not_evaluated") && isStr(v.cap.cap_detail) &&
        Array.isArray(v.targets) && v.targets.every((t) => isObject(t) && hasKeys(t, ["target_id", "label", "target_pct", "target_display", "status_label", "detail"]) && isId(t.target_id) && isStr(t.label) && isNum(t.target_pct) && isStr(t.target_display) && isStr(t.status_label) && isStr(t.detail));
    case "book":
      return hasKeys(v, ["artifact_id", "room_id", "kind", "revision", "created_at", "as_of", "positions", "totals", "warnings", "status"]) &&
        isTs(v.as_of) && Array.isArray(v.positions) &&
        v.positions.every((p) => isObject(p) && hasKeys(p, ["position_id", "symbol", "name", "weight_pct", "weight_display", "market_value", "market_value_display", "status_label"]) && isId(p.position_id) && isStr(p.symbol) && isStr(p.name) && isNum(p.weight_pct) && isStr(p.weight_display) && isNum(p.market_value) && isStr(p.market_value_display) && isStr(p.status_label)) &&
        isObject(v.totals) && hasKeys(v.totals, ["market_value", "market_value_display", "position_count"]) && isNum(v.totals.market_value) && isStr(v.totals.market_value_display) && isInt(v.totals.position_count, 0) && isStrArr(v.warnings);
    case "ledger":
      return hasKeys(v, ["artifact_id", "room_id", "kind", "revision", "created_at", "entries", "status"]) &&
        Array.isArray(v.entries) && v.entries.every((e) => isObject(e) && hasKeys(e, ["entry_id", "recorded_at", "label", "detail", "status_label", "amount", "amount_display"]) && isId(e.entry_id) && isTs(e.recorded_at) && isStr(e.label) && isStr(e.detail) && isStr(e.status_label) && isNum(e.amount) && isStr(e.amount_display));
    case "verdict":
      return hasKeys(v, ["artifact_id", "room_id", "kind", "revision", "created_at", "verdict", "verdict_code", "confidence_label", "dissent", "status"]) &&
        isStr(v.verdict) && isStr(v.verdict_code) && isStr(v.confidence_label) && Array.isArray(v.dissent) &&
        v.dissent.every((d) => isObject(d) && hasKeys(d, ["dissent_id", "contributor", "label", "position", "rationale", "evidence_ids"]) && isId(d.dissent_id) && isPrincipal(d.contributor) && (d.label === "challenge" || d.label === "objection") && isStr(d.position) && isStr(d.rationale) && isIdArr(d.evidence_ids));
    case "watchlist":
      return hasKeys(v, ["artifact_id", "room_id", "kind", "revision", "created_at", "items", "status"]) &&
        Array.isArray(v.items) && v.items.every((i) => isObject(i) && hasKeys(i, ["item_id", "symbol", "label", "observation_display", "status_label", "note", "observation_time", "evidence_ids"]) && isId(i.item_id) && isStr(i.symbol) && isStr(i.label) && isStr(i.observation_display) && isStr(i.status_label) && isStr(i.note) && isTs(i.observation_time) && isIdArr(i.evidence_ids));
    default:
      return false;
  }
}

function isEvidenceItem(v: unknown, roomId: string): v is DeskEvidenceItem {
  return (
    isObject(v) &&
    hasKeys(v, ["evidence_id", "room_id", "source_name", "source_kind", "title", "locator", "excerpt", "observation_time", "retrieved_at"]) &&
    isId(v.evidence_id) && v.room_id === roomId && isStr(v.source_name) &&
    (v.source_kind === "filing" || v.source_kind === "market_data" || v.source_kind === "portfolio" || v.source_kind === "calculation" || v.source_kind === "document") &&
    isStr(v.title) && isStr(v.locator) && isStr(v.excerpt) && isTs(v.observation_time) && isTs(v.retrieved_at)
  );
}

function isCounts(v: unknown): v is DeskSnapshotCounts {
  return (
    isObject(v) &&
    hasKeys(v, ["participants", "human_participants", "bot_participants", "contributions", "messages", "dispatches", "syntheses", "evidence_items", "dissent_items"]) &&
    isInt(v.participants, 0) && isInt(v.human_participants, 0) && isInt(v.bot_participants, 0) &&
    isInt(v.contributions, 0) && isInt(v.messages, 0) && isInt(v.dispatches, 0) &&
    isInt(v.syntheses, 0) && isInt(v.evidence_items, 0) && isInt(v.dissent_items, 0)
  );
}

function isFiling(v: unknown, roomId: string): boolean {
  return (
    isObject(v) &&
    hasKeys(v, ["submission_id", "room_id", "status", "steps", "started_at", "completed_at", "scope_explanation"]) &&
    isId(v.submission_id) && v.room_id === roomId && (v.status === "filed" || v.status === "unsupported") &&
    Array.isArray(v.steps) &&
    v.steps.every((s) => isObject(s) && hasKeys(s, ["step_id", "label", "status", "started_at", "completed_at"]) && isId(s.step_id) && isStr(s.label) && (s.status === "pending" || s.status === "active" || s.status === "complete" || s.status === "skipped") && (s.started_at === null || isTs(s.started_at)) && (s.completed_at === null || isTs(s.completed_at))) &&
    isTs(v.started_at) && (v.completed_at === null || isTs(v.completed_at)) &&
    ((v.status === "filed" && v.scope_explanation === null) || (v.status === "unsupported" && isStr(v.scope_explanation) && v.scope_explanation.length > 0))
  );
}

function isRoomSnapshot(v: unknown, roomId: string): v is DeskRoomSnapshot {
  if (
    !isObject(v) ||
    !hasKeys(v, ["room", "mode", "synthetic", "revision", "watermark", "participants", "contributions", "artifacts", "evidence", "counts", "generated_at"], ["filing"]) ||
    !isObject(v.room) ||
    !hasKeys(v.room, ["room_id", "title", "profile", "owner_principal_id", "revision", "created_at"]) ||
    v.room.room_id !== roomId || !isStr(v.room.title) || (v.room.profile !== "night_wire" && v.room.profile !== "general") ||
    !isId(v.room.owner_principal_id) || !isInt(v.room.revision, 0) || !isTs(v.room.created_at)
  ) {
    return false;
  }
  return (
    (v.mode === "synthetic" || v.mode === "live") &&
    typeof v.synthetic === "boolean" && v.synthetic === (v.mode === "synthetic") &&
    isInt(v.revision, 0) &&
    isObject(v.watermark) && hasKeys(v.watermark, ["event_seq", "captured_at"]) && isInt(v.watermark.event_seq, 0) && isTs(v.watermark.captured_at) &&
    Array.isArray(v.participants) && v.participants.every(isParticipant) &&
    Array.isArray(v.contributions) && v.contributions.every((c) => isContribution(c, roomId)) &&
    Array.isArray(v.artifacts) && v.artifacts.every((a) => isArtifact(a, roomId)) &&
    Array.isArray(v.evidence) && v.evidence.every((e) => isEvidenceItem(e, roomId)) &&
    isCounts(v.counts) &&
    (v.filing === undefined || isFiling(v.filing, roomId)) &&
    isTs(v.generated_at)
  );
}

async function fetchDeskSnapshot(baseUrl: string, roomId: string, signal: AbortSignal): Promise<FetchOutcome> {
  if (!isId(roomId)) {
    return { ok: false, status: "unavailable", notice: UNAVAILABLE_NOTICE };
  }
  try {
    const response = await fetch(`${baseUrl.replace(/\/$/, "")}/rooms/${encodeURIComponent(roomId)}/snapshot`, {
      method: "GET",
      credentials: "same-origin",
      headers: { Accept: "application/json" },
      signal,
    });
    if (response.status === 401) return { ok: false, status: "unauthorized", notice: UNAUTHORIZED_NOTICE };
    if (response.status === 403 || response.status === 404) return { ok: false, status: "unavailable", notice: UNAVAILABLE_NOTICE };
    if (!response.ok) return { ok: false, status: "error", notice: ERROR_NOTICE };
    const payload: unknown = await response.json();
    if (!isRoomSnapshot(payload, roomId)) return { ok: false, status: "unavailable", notice: UNAVAILABLE_NOTICE };
    return { ok: true, snapshot: payload };
  } catch {
    return { ok: false, status: "error", notice: ERROR_NOTICE };
  }
}

function initialInternalState(roomId: string | null): InternalDeskState {
  return roomId === null
    ? { status: "idle", roomId: null, snapshot: null, notice: null, panelErrors: EMPTY_PANEL_ERRORS }
    : { status: "loading", roomId, snapshot: null, notice: null, panelErrors: EMPTY_PANEL_ERRORS };
}

function omitPanelError(errors: DeskPanelErrors, panel: DeskPanelKey): DeskPanelErrors {
  if (!Object.prototype.hasOwnProperty.call(errors, panel)) return errors;
  const next: Partial<Record<DeskPanelKey, DeskPanelError>> = { ...errors };
  delete next[panel];
  return next;
}

export function useDeskSnapshot({ roomId, baseUrl = "/api/v1" }: UseDeskSnapshotOptions): DeskSnapshotState {
  const [state, setState] = useState<InternalDeskState>(() => initialInternalState(roomId));
  const [reloadNonce, setReloadNonce] = useState(0);
  const activeRoomIdRef = useRef<string | null>(roomId);
  const panelControllersRef = useRef<Map<DeskPanelKey, AbortController>>(new Map());
  activeRoomIdRef.current = roomId;

  useEffect(() => {
    const controllers = panelControllersRef.current;
    for (const controller of controllers.values()) controller.abort();
    controllers.clear();

    if (roomId === null) {
      setState(initialInternalState(null));
      return;
    }

    const controller = new AbortController();
    let active = true;
    setState(initialInternalState(roomId));

    void fetchDeskSnapshot(baseUrl, roomId, controller.signal).then((outcome) => {
      if (!active || controller.signal.aborted) return;
      setState(
        outcome.ok
          ? { status: "ready", roomId, snapshot: outcome.snapshot, notice: null, panelErrors: EMPTY_PANEL_ERRORS }
          : { status: outcome.status, roomId, snapshot: null, notice: outcome.notice, panelErrors: EMPTY_PANEL_ERRORS },
      );
    });

    return () => {
      active = false;
      controller.abort();
      for (const panelController of controllers.values()) panelController.abort();
      controllers.clear();
    };
  }, [roomId, baseUrl, reloadNonce]);

  const retry = useCallback(() => {
    if (activeRoomIdRef.current !== null) setReloadNonce((count) => count + 1);
  }, []);

  const retryPanel = useCallback(
    (panel: DeskPanelKey) => {
      const targetRoomId = activeRoomIdRef.current;
      if (targetRoomId === null) return;

      panelControllersRef.current.get(panel)?.abort();
      const controller = new AbortController();
      panelControllersRef.current.set(panel, controller);

      const panelLabel = PANEL_LABELS[panel];
      setState((current) => {
        if (current.roomId !== targetRoomId || current.status !== "ready") return current;
        const existing = current.panelErrors[panel];
        return {
          ...current,
          panelErrors: {
            ...current.panelErrors,
            [panel]: {
              title: existing?.title ?? `${panelLabel} unavailable`,
              detail: existing?.detail ?? `Refreshing ${panelLabel.toLowerCase()} from server.`,
              code: existing?.code ?? "PANEL RETRYING",
              retrying: true,
            },
          },
        };
      });

      void fetchDeskSnapshot(baseUrl, targetRoomId, controller.signal).then((outcome) => {
        if (controller.signal.aborted || activeRoomIdRef.current !== targetRoomId) return;
        panelControllersRef.current.delete(panel);
        if (outcome.ok) {
          setState((current) =>
            current.roomId !== targetRoomId
              ? current
              : { status: "ready", roomId: targetRoomId, snapshot: outcome.snapshot, notice: null, panelErrors: omitPanelError(current.panelErrors, panel) },
          );
          return;
        }
        setState((current) => {
          if (current.roomId !== targetRoomId || current.status !== "ready") return current;
          return {
            ...current,
            panelErrors: {
              ...current.panelErrors,
              [panel]: {
                title: `${panelLabel} unavailable`,
                detail: outcome.notice,
                code: outcome.status === "unauthorized" ? "UNAUTHORIZED" : "PANEL UNAVAILABLE",
                retrying: false,
              },
            },
          };
        });
      });
    },
    [baseUrl],
  );

  const effective = state.roomId === roomId ? state : initialInternalState(roomId);
  if (effective.status === "idle") {
    return { status: "idle", roomId: null, snapshot: null, notice: null, panelErrors: effective.panelErrors, retry, retryPanel };
  }
  if (effective.status === "loading") {
    return { status: "loading", roomId: effective.roomId ?? "", snapshot: null, notice: null, panelErrors: effective.panelErrors, retry, retryPanel };
  }
  if (effective.status === "ready" && effective.snapshot !== null) {
    return { status: "ready", roomId: effective.roomId ?? effective.snapshot.room.room_id, snapshot: effective.snapshot, notice: null, panelErrors: effective.panelErrors, retry, retryPanel };
  }
  return {
    status: effective.status === "ready" ? "error" : effective.status,
    roomId: effective.roomId ?? "",
    snapshot: null,
    notice: effective.notice ?? ERROR_NOTICE,
    panelErrors: effective.panelErrors,
    retry,
    retryPanel,
  };
}
