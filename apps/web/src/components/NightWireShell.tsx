import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { FocusEvent, FocusEventHandler, KeyboardEvent, KeyboardEventHandler } from "react";

import type { MastheadPrivacyTriggerProps } from "../AppPrivacyController";
import type { LastRoomState } from "../hooks/useLastRoom";
import type { ShellAssetState } from "../hooks/useShellAssets";
import { Composer } from "./Composer";
import { DispatchCard } from "./DispatchCard";
import type { DispatchContribution } from "./DispatchCard";
import { ErrorState, PartialLoadNotice } from "./ErrorState";
import { EvidencePanel } from "./EvidencePanel";
import type { EvidenceRecord } from "./EvidencePanel";
import { LoadingState } from "./LoadingState";
import { RoomPanel, VerdictStrip } from "./RoomPanel";
import type {
  BookPanelData,
  LedgerPanelData,
  MandatePanelData,
  RoomPanelError,
  RoomPanelErrors,
  RoomPanelKey,
  RoomRetryingPanels,
  VerdictPanelData,
  WatchlistPanelData,
} from "./RoomPanel";
import { Roster } from "./Roster";
import type { RosterParticipant } from "./Roster";

export type OptionalPanelKey = RoomPanelKey;
export type PanelErrorDescriptor = RoomPanelError;
export type OptionalPanelErrors = RoomPanelErrors;
export type OptionalRetryingPanels = RoomRetryingPanels;

interface ShellCounts {
  readonly participants: number;
  readonly human_participants: number;
  readonly bot_participants: number;
  readonly contributions: number;
  readonly messages: number;
  readonly dispatches: number;
  readonly syntheses: number;
  readonly evidence_items: number;
  readonly dissent_items: number;
}

export interface NightWireRoomSnapshot {
  readonly room: {
    readonly room_id: string;
    readonly title: string;
    readonly profile: string;
    readonly owner_principal_id: string;
    readonly revision: number;
    readonly created_at: string;
  };
  readonly mode: string;
  readonly synthetic: boolean;
  readonly revision: number;
  readonly watermark: {
    readonly event_seq: number;
    readonly captured_at: string;
  };
  readonly participants: readonly unknown[];
  readonly contributions: readonly unknown[];
  readonly artifacts: readonly unknown[];
  readonly evidence: readonly unknown[];
  readonly counts: unknown;
  readonly generated_at: string;
}

export type NightWireShellState =
  | LastRoomState
  | {
      readonly status: "ready";
      readonly roomId: string;
      readonly snapshot: NightWireRoomSnapshot;
      readonly notice: null;
    };

const OPTIONAL_PANEL_LABELS: Readonly<Record<OptionalPanelKey, string>> = {
  mandate: "Mandate",
  book: "The book",
  ledger: "Ledger",
  verdict: "Verdict",
  watchlist: "Watchlist",
};

type JsonRecord = Record<string, unknown>;

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function integer(value: unknown): number | null {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

function record(value: unknown): JsonRecord | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as JsonRecord)
    : null;
}

function stringList(value: unknown): string[] | null {
  return Array.isArray(value) && value.every((item) => typeof item === "string") ? value : null;
}

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcClock(iso: string | null, includeSeconds = false): string {
  if (!iso) {
    return "— UTC";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "— UTC";
  }
  const date = new Date(parsed);
  const hh = pad2(date.getUTCHours());
  const mm = pad2(date.getUTCMinutes());
  return includeSeconds ? `${hh}:${mm}:${pad2(date.getUTCSeconds())} UTC` : `${hh}:${mm} UTC`;
}

function pluralize(count: number, singular: string, plural: string): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

function selectCurrentArtifact(artifacts: readonly unknown[], kind: string): JsonRecord | undefined {
  return artifacts
    .map(record)
    .filter(
      (artifact): artifact is JsonRecord =>
        artifact !== null && artifact.kind === kind && artifact.status === "current",
    )
    .reduce<JsonRecord | undefined>((selected, candidate) => {
      if (!selected) {
        return candidate;
      }
      const cVer = finiteNumber(candidate.version) ?? -1;
      const sVer = finiteNumber(selected.version) ?? -1;
      const cRev = finiteNumber(candidate.revision) ?? -1;
      const sRev = finiteNumber(selected.revision) ?? -1;
      if (cVer !== sVer) {
        return cVer > sVer ? candidate : selected;
      }
      if (cRev !== sRev) {
        return cRev > sRev ? candidate : selected;
      }
      return (text(candidate.artifact_id) ?? "") > (text(selected.artifact_id) ?? "")
        ? candidate
        : selected;
    }, undefined);
}

function toPrincipalSummary(value: unknown): DispatchContribution["author"] | null {
  const e = record(value);
  const id = text(e?.principal_id);
  const name = text(e?.display_name);
  const kind = e?.kind === "human" || e?.kind === "bot" ? e.kind : null;
  const handle = e?.handle === undefined ? undefined : text(e.handle);
  if (!e || !id || !name || !kind || (e.handle !== undefined && handle === null)) {
    return null;
  }
  return handle !== undefined && handle !== null
    ? { principal_id: id, kind, display_name: name, handle }
    : { principal_id: id, kind, display_name: name };
}

function toParticipant(value: unknown): RosterParticipant | null {
  const e = record(value);
  const principal = toPrincipalSummary(e);
  const role = e?.role === "owner" || e?.role === "member" || e?.role === "bot" ? e.role : null;
  const status =
    e?.status === "active" || e?.status === "invited" || e?.status === "removed" ? e.status : null;
  const joinedAt = text(e?.joined_at);
  const specialty = e?.specialty === undefined || e?.specialty === null ? e?.specialty : text(e?.specialty);
  if (!e || !principal || !role || !status || !joinedAt || (e.specialty !== undefined && e.specialty !== null && specialty === null)) {
    return null;
  }
  return { ...principal, role, ...(specialty !== undefined ? { specialty } : {}), status, joined_at: joinedAt };
}

function toContribution(value: unknown): DispatchContribution | null {
  const e = record(value);
  const id = text(e?.contribution_id);
  const roomId = text(e?.room_id);
  const order = integer(e?.order);
  const author = toPrincipalSummary(e?.author);
  const kind = e?.kind === "message" || e?.kind === "dispatch" || e?.kind === "synthesis" ? e.kind : null;
  const title = text(e?.title);
  const summary = text(e?.summary);
  const body = text(e?.body);
  const status = e?.status === "filing" || e?.status === "filed" || e?.status === "superseded" ? e.status : null;
  const stance =
    e?.stance === undefined || e?.stance === null || e?.stance === "supports" || e?.stance === "challenges" || e?.stance === "neutral"
      ? e?.stance
      : "invalid";
  const revision = integer(e?.revision);
  const createdAt = text(e?.created_at);
  const evidenceIds = stringList(e?.evidence_ids);
  const linked = e?.linked_contribution_ids === undefined ? undefined : stringList(e?.linked_contribution_ids);
  if (!e || !id || !roomId || order === null || !author || !kind || title === null || summary === null || body === null || !status || stance === "invalid" || revision === null || !createdAt || !evidenceIds || (e.linked_contribution_ids !== undefined && linked === null)) {
    return null;
  }
  return {
    contribution_id: id,
    room_id: roomId,
    order,
    author,
    kind,
    title,
    summary,
    body,
    status,
    ...(stance !== undefined ? { stance } : {}),
    revision,
    created_at: createdAt,
    evidence_ids: evidenceIds,
    ...(linked ? { linked_contribution_ids: linked } : {}),
  };
}

function toEvidenceItem(value: unknown): EvidenceRecord | null {
  const e = record(value);
  const id = text(e?.evidence_id);
  const roomId = text(e?.room_id);
  const sourceName = text(e?.source_name);
  const kind =
    e?.source_kind === "filing" || e?.source_kind === "market_data" || e?.source_kind === "portfolio" || e?.source_kind === "calculation" || e?.source_kind === "document"
      ? e.source_kind
      : null;
  const title = text(e?.title);
  const locator = text(e?.locator);
  const excerpt = text(e?.excerpt);
  const obs = text(e?.observation_time);
  const ret = text(e?.retrieved_at);
  if (!e || !id || !roomId || sourceName === null || !kind || title === null || locator === null || excerpt === null || !obs || !ret) {
    return null;
  }
  return { evidence_id: id, room_id: roomId, source_name: sourceName, source_kind: kind, title, locator, excerpt, observation_time: obs, retrieved_at: ret };
}

function toCounts(value: unknown): ShellCounts | null {
  const e = record(value);
  if (!e) {
    return null;
  }
  const participants = integer(e.participants);
  const humanParticipants = integer(e.human_participants);
  const botParticipants = integer(e.bot_participants);
  const contributions = integer(e.contributions);
  const messages = integer(e.messages);
  const dispatches = integer(e.dispatches);
  const syntheses = integer(e.syntheses);
  const evidenceItems = integer(e.evidence_items);
  const dissentItems = integer(e.dissent_items);
  if (participants === null || humanParticipants === null || botParticipants === null || contributions === null || messages === null || dispatches === null || syntheses === null || evidenceItems === null || dissentItems === null) {
    return null;
  }
  return {
    participants,
    human_participants: humanParticipants,
    bot_participants: botParticipants,
    contributions,
    messages,
    dispatches,
    syntheses,
    evidence_items: evidenceItems,
    dissent_items: dissentItems,
  };
}

interface BriefingPanelData {
  readonly artifact_id: string;
  readonly title: string;
  readonly lede: string;
  readonly evidence_ids: readonly string[];
}

function toBriefingArtifact(value: JsonRecord | undefined): BriefingPanelData | undefined {
  if (!value || value.kind !== "briefing") {
    return undefined;
  }
  const artifactId = text(value.artifact_id);
  const title = text(value.title);
  const lede = text(value.lede);
  const evidenceIds = stringList(value.evidence_ids);
  if (!artifactId || title === null || lede === null || !evidenceIds) {
    return undefined;
  }
  return { artifact_id: artifactId, title, lede, evidence_ids: evidenceIds };
}

function toMandateArtifact(value: JsonRecord | undefined): MandatePanelData | undefined {
  if (!value || value.kind !== "mandate") {
    return undefined;
  }
  const artifactId = text(value.artifact_id);
  const mandateText = text(value.mandate_text);
  const riskBand = text(value.risk_band);
  const cap = record(value.cap);
  const maxWeight = finiteNumber(cap?.max_weight_pct);
  const capLabel = text(cap?.cap_label);
  const capStatus =
    cap?.cap_status === "within_cap" || cap?.cap_status === "above_cap" || cap?.cap_status === "not_evaluated"
      ? cap.cap_status
      : null;
  const capDetail = text(cap?.cap_detail);
  if (!artifactId || mandateText === null || riskBand === null || maxWeight === null || capLabel === null || !capStatus || capDetail === null || !Array.isArray(value.targets)) {
    return undefined;
  }
  const targets: MandatePanelData["targets"][number][] = [];
  for (const item of value.targets) {
    const t = record(item);
    const id = text(t?.target_id);
    const label = text(t?.label);
    const pct = finiteNumber(t?.target_pct);
    const display = text(t?.target_display);
    const statusLabel = text(t?.status_label);
    const detail = text(t?.detail);
    if (!id || label === null || pct === null || display === null || statusLabel === null || detail === null) {
      return undefined;
    }
    targets.push({ target_id: id, label, target_pct: pct, target_display: display, status_label: statusLabel, detail });
  }
  return {
    artifact_id: artifactId,
    mandate_text: mandateText,
    risk_band: riskBand,
    cap: { max_weight_pct: maxWeight, cap_label: capLabel, cap_status: capStatus, cap_detail: capDetail },
    targets,
  };
}

function toBookArtifact(value: JsonRecord | undefined): BookPanelData | undefined {
  if (!value || value.kind !== "book") {
    return undefined;
  }
  const artifactId = text(value.artifact_id);
  const asOf = text(value.as_of);
  const totals = record(value.totals);
  const totalMv = finiteNumber(totals?.market_value);
  const totalDisplay = text(totals?.market_value_display);
  const posCount = integer(totals?.position_count);
  const warnings = stringList(value.warnings);
  if (!artifactId || !asOf || totalMv === null || totalDisplay === null || posCount === null || !warnings || !Array.isArray(value.positions)) {
    return undefined;
  }
  const positions: BookPanelData["positions"][number][] = [];
  for (const item of value.positions) {
    const p = record(item);
    const id = text(p?.position_id);
    const symbol = text(p?.symbol);
    const name = text(p?.name);
    const weightPct = finiteNumber(p?.weight_pct);
    const weightDisplay = text(p?.weight_display);
    const mv = finiteNumber(p?.market_value);
    const mvDisplay = text(p?.market_value_display);
    const statusLabel = text(p?.status_label);
    if (!id || symbol === null || name === null || weightPct === null || weightDisplay === null || mv === null || mvDisplay === null || statusLabel === null) {
      return undefined;
    }
    positions.push({ position_id: id, symbol, name, weight_pct: weightPct, weight_display: weightDisplay, market_value: mv, market_value_display: mvDisplay, status_label: statusLabel });
  }
  return { artifact_id: artifactId, as_of: asOf, positions, totals: { market_value: totalMv, market_value_display: totalDisplay, position_count: posCount }, warnings };
}

function toLedgerArtifact(value: JsonRecord | undefined): LedgerPanelData | undefined {
  if (!value || value.kind !== "ledger") {
    return undefined;
  }
  const artifactId = text(value.artifact_id);
  if (!artifactId || !Array.isArray(value.entries)) {
    return undefined;
  }
  const entries: LedgerPanelData["entries"][number][] = [];
  for (const item of value.entries) {
    const e = record(item);
    const id = text(e?.entry_id);
    const recordedAt = text(e?.recorded_at);
    const label = text(e?.label);
    const detail = text(e?.detail);
    const statusLabel = text(e?.status_label);
    const amount = finiteNumber(e?.amount);
    const amountDisplay = text(e?.amount_display);
    if (!id || !recordedAt || label === null || detail === null || statusLabel === null || amount === null || amountDisplay === null) {
      return undefined;
    }
    entries.push({ entry_id: id, recorded_at: recordedAt, label, detail, status_label: statusLabel, amount, amount_display: amountDisplay });
  }
  return { artifact_id: artifactId, entries };
}

function toVerdictArtifact(value: JsonRecord | undefined): VerdictPanelData | undefined {
  if (!value || value.kind !== "verdict") {
    return undefined;
  }
  const artifactId = text(value.artifact_id);
  const verdict = text(value.verdict);
  const verdictCode = text(value.verdict_code);
  const confidenceLabel = text(value.confidence_label);
  if (!artifactId || verdict === null || verdictCode === null || confidenceLabel === null || !Array.isArray(value.dissent)) {
    return undefined;
  }
  const dissent: VerdictPanelData["dissent"][number][] = [];
  for (const item of value.dissent) {
    const d = record(item);
    const id = text(d?.dissent_id);
    const contributor = toPrincipalSummary(d?.contributor);
    const label = d?.label === "challenge" || d?.label === "objection" ? d.label : null;
    const position = text(d?.position);
    const rationale = text(d?.rationale);
    const evidenceIds = stringList(d?.evidence_ids);
    if (!id || !contributor || !label || position === null || rationale === null || !evidenceIds) {
      return undefined;
    }
    dissent.push({ dissent_id: id, contributor, label, position, rationale, evidence_ids: evidenceIds });
  }
  return { artifact_id: artifactId, verdict, verdict_code: verdictCode, confidence_label: confidenceLabel, dissent };
}

function toWatchlistArtifact(value: JsonRecord | undefined): WatchlistPanelData | undefined {
  if (!value || value.kind !== "watchlist") {
    return undefined;
  }
  const artifactId = text(value.artifact_id);
  if (!artifactId || !Array.isArray(value.items)) {
    return undefined;
  }
  const items: WatchlistPanelData["items"][number][] = [];
  for (const raw of value.items) {
    const w = record(raw);
    const id = text(w?.item_id);
    const symbol = text(w?.symbol);
    const label = text(w?.label);
    const obsDisplay = text(w?.observation_display);
    const statusLabel = text(w?.status_label);
    const note = text(w?.note);
    const obsTime = text(w?.observation_time);
    const evidenceIds = stringList(w?.evidence_ids);
    if (!id || symbol === null || label === null || obsDisplay === null || statusLabel === null || note === null || !obsTime || !evidenceIds) {
      return undefined;
    }
    items.push({ item_id: id, symbol, label, observation_display: obsDisplay, status_label: statusLabel, note, observation_time: obsTime, evidence_ids: evidenceIds });
  }
  return { artifact_id: artifactId, items };
}

export interface NightWireShellViewProps {
  readonly productName: string;
  readonly state: NightWireShellState;
  readonly assetState?: ShellAssetState;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly panelErrors?: OptionalPanelErrors;
  readonly retryingPanels?: OptionalRetryingPanels;
  readonly selectedPrincipalId: string | null;
  readonly selectedPrincipalRoomId?: string | null;
  readonly highlightedEvidenceId?: string | null;
  readonly highlightedEvidenceRoomId?: string | null;
  readonly dismissedAssetKey: string | null;
  readonly hasInteractedWithFilter?: boolean;
  readonly onMainElement?: (element: HTMLElement | null) => void;
  readonly onMainFocus?: FocusEventHandler<HTMLElement>;
  readonly onMainBlur?: FocusEventHandler<HTMLElement>;
  readonly onSkipToWire?: () => void;
  readonly onAskInputElement: (element: HTMLInputElement | null) => void;
  readonly onSubmitDraft?: (draft: string) => void;
  readonly onSelectPrincipal: (principalId: string | null) => void;
  readonly onInspectEvidence?: (evidenceId: string | null) => void;
  readonly onClearEvidence?: (evidenceId: string) => void;
  readonly onDismissAssetNotice: (assetKey: string) => void;
  readonly onShellKeyDown: KeyboardEventHandler<HTMLElement>;
  readonly onRetry?: () => void;
  readonly onRetryPanel?: (panel: OptionalPanelKey) => void;
}

export function NightWireShellView({
  productName,
  state,
  assetState,
  privacyTrigger,
  panelErrors,
  retryingPanels,
  selectedPrincipalId,
  selectedPrincipalRoomId,
  highlightedEvidenceId = null,
  highlightedEvidenceRoomId,
  dismissedAssetKey,
  hasInteractedWithFilter = false,
  onMainElement,
  onMainFocus,
  onMainBlur,
  onSkipToWire,
  onAskInputElement,
  onSubmitDraft,
  onSelectPrincipal,
  onInspectEvidence,
  onClearEvidence,
  onDismissAssetNotice,
  onShellKeyDown,
  onRetry,
  onRetryPanel,
}: NightWireShellViewProps) {
  const snapshot: NightWireRoomSnapshot | null = state.status === "ready" ? state.snapshot : null;
  const isLoading = state.status === "loading";

  const failedPanelKeys: OptionalPanelKey[] = [];
  if (snapshot) {
    for (const key of ["mandate", "book", "watchlist", "ledger", "verdict"] as const) {
      if (panelErrors?.[key]) {
        failedPanelKeys.push(key);
      }
    }
  }
  const failedPanelLabels = failedPanelKeys.map((key) => OPTIONAL_PANEL_LABELS[key]);
  const isPartial = snapshot !== null && failedPanelKeys.length > 0;
  const anyPanelRetrying = failedPanelKeys.some((key) =>
    Boolean(panelErrors?.[key]?.retrying || retryingPanels?.[key]),
  );
  const roomStateAttr = isPartial ? "partial" : state.status;

  const briefing = snapshot ? toBriefingArtifact(selectCurrentArtifact(snapshot.artifacts, "briefing")) : undefined;
  const mandate = snapshot ? toMandateArtifact(selectCurrentArtifact(snapshot.artifacts, "mandate")) : undefined;
  const book = snapshot ? toBookArtifact(selectCurrentArtifact(snapshot.artifacts, "book")) : undefined;
  const ledger = snapshot ? toLedgerArtifact(selectCurrentArtifact(snapshot.artifacts, "ledger")) : undefined;
  const verdict = snapshot ? toVerdictArtifact(selectCurrentArtifact(snapshot.artifacts, "verdict")) : undefined;
  const watchlist = snapshot ? toWatchlistArtifact(selectCurrentArtifact(snapshot.artifacts, "watchlist")) : undefined;

  const participants = snapshot
    ? snapshot.participants.map(toParticipant).filter((p): p is RosterParticipant => p !== null)
    : [];
  const contributions = snapshot
    ? snapshot.contributions
        .map(toContribution)
        .filter((c): c is DispatchContribution => c !== null)
        .sort((left, right) => left.order - right.order)
    : [];
  const evidenceItems = snapshot
    ? snapshot.evidence.map(toEvidenceItem).filter((e): e is EvidenceRecord => e !== null)
    : [];
  const counts = snapshot ? toCounts(snapshot.counts) : null;

  const briefingId = briefing?.artifact_id ?? null;
  const briefingLede = briefing?.lede ?? null;
  const briefingEvidenceIds = briefing?.evidence_ids ?? [];

  const currentRoomId = state.status === "ready" ? state.roomId : null;
  const scopedSelectedPrincipalId =
    selectedPrincipalRoomId === undefined || selectedPrincipalRoomId === currentRoomId
      ? selectedPrincipalId
      : null;
  const scopedHighlightedEvidenceId =
    highlightedEvidenceRoomId === undefined || highlightedEvidenceRoomId === currentRoomId
      ? highlightedEvidenceId
      : null;

  const activeParticipant = scopedSelectedPrincipalId
    ? participants.find((p) => p.principal_id === scopedSelectedPrincipalId) ?? null
    : null;
  const activeFilterPrincipalId = activeParticipant ? scopedSelectedPrincipalId : null;
  const activeFilterName = activeParticipant ? activeParticipant.display_name : null;

  const visibleContributions = activeFilterPrincipalId
    ? contributions.filter((c) => c.author.principal_id === activeFilterPrincipalId)
    : contributions;

  const assetFailures = assetState?.status === "degraded" ? assetState.failures : [];
  const assetSignature = assetFailures.map((f) => `${f.kind}:${f.name}`).join("|");
  const showAssetNotice = assetFailures.length > 0 && dismissedAssetKey !== assetSignature;

  const modeBadgeLabel = snapshot ? (snapshot.synthetic ? "SYNTHETIC DEMO" : "LIVE") : "NIGHT WIRE";
  const mastheadClockLabel = snapshot
    ? `opened ${formatUtcClock(snapshot.room.created_at)}`
    : isLoading
      ? "opening wire…"
      : "standby · UTC";

  const participantCount = counts ? counts.participants : null;
  const contributionCount = counts ? counts.contributions : null;
  const dissentCount = counts ? counts.dissent_items : null;
  const roomEvidenceCount = counts ? counts.evidence_items : null;
  const firstQuestion = contributions.find((c) => c.kind === "message");
  const liveAnnouncement = activeFilterName
    ? `Showing contributions from ${activeFilterName}.`
    : hasInteractedWithFilter
      ? "Showing contributions from all participants."
      : "";
  const composerStatusLabel = snapshot
    ? snapshot.synthetic
      ? "synthetic demo"
      : "live desk"
    : isLoading
      ? "initializing shell"
      : "standby";

  return (
    <div className="nw-shell" data-theme="night-wire" onKeyDown={onShellKeyDown}>
      <a className="nw-skip-link" href="#night-wire-main" onClick={onSkipToWire}>
        Skip to the wire
      </a>

      <header className="nw-masthead">
        <div className="nw-masthead-brand">
          <h1 className="nw-wordmark">{productName}</h1>
          <span className="nw-masthead-sub">PRIVATE WIRE</span>
        </div>

        <div className="nw-masthead-meta">
          <span className="nw-mode-badge">{modeBadgeLabel}</span>
          {privacyTrigger ? (
            <button
              ref={privacyTrigger.buttonRef}
              type="button"
              className="nw-masthead-privacy"
              data-testid="masthead-privacy-button"
              aria-haspopup="dialog"
              aria-expanded={privacyTrigger.open}
              aria-controls={privacyTrigger.open ? privacyTrigger.controlsId : undefined}
              onClick={privacyTrigger.onToggle}
            >
              <span>PRIVACY</span>{" "}
              <span
                className={`nw-masthead-privacy-count${privacyTrigger.pendingCount === 0 ? " is-zero" : ""}`}
                data-testid="masthead-privacy-count"
                aria-label={
                  privacyTrigger.pendingCount === 1
                    ? "1 pending item"
                    : `${privacyTrigger.pendingCount} pending items`
                }
              >
                {privacyTrigger.pendingCount}
              </span>
            </button>
          ) : null}
          {snapshot ? (
            <span className="nw-mast-session">ROOM {snapshot.room.room_id}</span>
          ) : (
            <span className="nw-mast-session">{isLoading ? "RESTORING…" : "NO ACTIVE ROOM"}</span>
          )}
          <span className="nw-mast-clock">
            <span className="nw-clock-mark" aria-hidden="true" />
            <span>{mastheadClockLabel}</span>
          </span>
        </div>
      </header>

      {showAssetNotice ? (
        <section
          className="nw-asset-notice"
          role="status"
          aria-label="Shell asset notice"
          data-asset-status="degraded"
        >
          <div className="nw-asset-notice-body">
            <span className="nw-asset-tag">ASSET FALLBACK</span>
            <span>
              Fallback shell styling or typography is active because the following assets failed to
              load: {assetFailures.map((f) => f.name).join(", ")}. The reading surface remains usable.
            </span>
          </div>
          <button
            type="button"
            className="nw-asset-dismiss"
            onClick={() => onDismissAssetNotice(assetSignature)}
          >
            Dismiss
          </button>
        </section>
      ) : null}

      <div className="nw-grid">
        <Roster
          participants={participants}
          counts={counts}
          selectedPrincipalId={activeFilterPrincipalId}
          onSelectPrincipal={onSelectPrincipal}
          loading={isLoading}
          roomId={snapshot ? snapshot.room.room_id : null}
          watermarkSeq={snapshot ? snapshot.watermark.event_seq : null}
        />

        <main
          ref={onMainElement}
          id="night-wire-main"
          tabIndex={-1}
          className="nw-wire"
          aria-label="The wire"
          aria-busy={isLoading || undefined}
          data-room-state={roomStateAttr}
          data-room-id={snapshot ? state.roomId : undefined}
          onFocus={onMainFocus}
          onBlur={onMainBlur}
        >
          <div className="nw-wire-top">
            <div className="nw-wire-top-left">
              <span className="nw-micro">THE WIRE</span>
              <span className="nw-wire-thread-id">
                {snapshot ? (
                  <>
                    <span>PROFILE {snapshot.room.profile}</span>
                    <span aria-hidden="true"> · </span>
                    <span className="nw-wire-rev">REV {snapshot.revision}</span>
                  </>
                ) : isLoading ? (
                  "FIRST PAINT"
                ) : (
                  "STANDBY"
                )}
              </span>
            </div>
            <span className="nw-wire-filter-label">
              {activeFilterName
                ? `Participant filter · ${activeFilterName}`
                : "Filter · All participants"}
            </span>
          </div>

          {isPartial ? (
            <PartialLoadNotice
              failedPanels={failedPanelLabels}
              retrying={anyPanelRetrying}
              onRetryAll={
                onRetryPanel
                  ? () => {
                      for (const key of failedPanelKeys) {
                        onRetryPanel(key);
                      }
                    }
                  : undefined
              }
            />
          ) : null}

          <div className="nw-sr-only" aria-live="polite" aria-atomic="true">
            {liveAnnouncement}
          </div>

          <div className="nw-wire-scroll">
            {isLoading ? (
              <LoadingState variant="wire" />
            ) : state.status === "empty" ? (
              <ErrorState kind="empty" onRetry={onRetry} />
            ) : state.status !== "ready" ? (
              <ErrorState
                kind={state.status === "error" ? "interrupted" : state.status}
                detail={state.notice}
                onRetry={onRetry}
              />
            ) : !snapshot ? (
              <ErrorState kind="interrupted" onRetry={onRetry} />
            ) : (
              <>
                <header className="nw-room-header">
                  <div className="nw-room-title-row">
                    <h2 className="nw-room-title">{snapshot.room.title}</h2>
                    <code className="nw-room-code">{snapshot.room.room_id}</code>
                  </div>
                  {firstQuestion ? <p className="nw-question-text">{firstQuestion.body}</p> : null}
                  <span className="nw-question-meta">
                    captured {formatUtcClock(snapshot.watermark.captured_at, true)} ·{" "}
                    {participantCount !== null
                      ? pluralize(participantCount, "participant", "participants")
                      : "room ready"}
                    {dissentCount !== null ? ` · ${pluralize(dissentCount, "dissent", "dissents")}` : ""}
                  </span>
                </header>

                <section className="nw-lede-card" aria-labelledby="saved-briefing-heading">
                  <div className="nw-lede-slug">
                    <div className="nw-lede-slug-left">
                      <h3 id="saved-briefing-heading" className="nw-lede-heading">
                        Saved briefing
                      </h3>
                      <span className="nw-slug-sep" aria-hidden="true">
                        ·
                      </span>
                      <span className="nw-slug-italic">the lede</span>
                    </div>
                    {briefingId ? <code className="nw-room-code">{briefingId}</code> : null}
                  </div>

                  {briefing ? (
                    <article data-artifact-id={briefingId ?? undefined}>
                      <h4 className="nw-lede-headline">{briefing.title}</h4>
                      <p className="nw-lede-body">{briefingLede}</p>
                    </article>
                  ) : (
                    <p className="nw-state-copy">No saved briefing is available.</p>
                  )}

                  <VerdictStrip
                    verdict={verdict}
                    hasSnapshot={snapshot !== null}
                    error={panelErrors?.verdict}
                    retrying={Boolean(retryingPanels?.verdict)}
                    onRetry={onRetryPanel ? () => onRetryPanel("verdict") : undefined}
                  />
                </section>

                <section className="nw-dispatch-section" aria-labelledby="dispatches-heading">
                  <div className="nw-section-head">
                    <h3 id="dispatches-heading" className="nw-section-heading">
                      Dispatches filed
                    </h3>
                    <span className="nw-micro">
                      {contributionCount !== null ? `${contributionCount} filed` : "0 filed"} ·{" "}
                      {dissentCount !== null ? pluralize(dissentCount, "dissent", "dissents") : "0 dissents"}
                    </span>
                  </div>

                  {visibleContributions.length === 0 ? (
                    <p className="nw-desk-empty">
                      No dispatches match the current participant filter.
                    </p>
                  ) : (
                    <div className="nw-dispatch-stack">
                      {visibleContributions.map((contribution) => (
                        <DispatchCard
                          key={`${currentRoomId ?? "none"}:${contribution.contribution_id}`}
                          contribution={contribution}
                          evidenceItems={evidenceItems}
                          suppressDuplicateSummary={briefingLede}
                          onInspectEvidence={onInspectEvidence}
                          onClearEvidence={onClearEvidence}
                        />
                      ))}
                    </div>
                  )}
                </section>

                <EvidencePanel
                  key={currentRoomId ?? "none"}
                  evidence={evidenceItems}
                  citedEvidenceIds={briefingEvidenceIds}
                  roomEvidenceCount={roomEvidenceCount}
                  highlightedEvidenceId={scopedHighlightedEvidenceId}
                />
              </>
            )}
          </div>

          <Composer
            disabled={!snapshot}
            statusLabel={composerStatusLabel}
            roomId={currentRoomId}
            onInputElement={onAskInputElement}
            onSubmitDraft={onSubmitDraft}
          />
        </main>

        <RoomPanel
          mandate={mandate}
          book={book}
          ledger={ledger}
          watchlist={watchlist}
          loading={isLoading}
          hasSnapshot={snapshot !== null}
          synthetic={snapshot ? snapshot.synthetic : false}
          panelErrors={panelErrors}
          retryingPanels={retryingPanels}
          onRetryPanel={onRetryPanel}
        />
      </div>
    </div>
  );
}

function hasActiveParticipantFilter(
  state: NightWireShellState,
  currentRoomId: string | null,
  selectedFilter: { readonly roomId: string | null; readonly principalId: string | null },
): boolean {
  return (
    selectedFilter.roomId === currentRoomId &&
    selectedFilter.principalId !== null &&
    state.status === "ready" &&
    state.snapshot.participants.some(
      (participant) => toParticipant(participant)?.principal_id === selectedFilter.principalId,
    )
  );
}

function handleNightWireShortcut(params: {
  readonly key: string;
  readonly target: EventTarget | null;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly altKey: boolean;
  readonly preventDefault: () => void;
  readonly hasActiveFilter: boolean;
  readonly onClearFilter: () => void;
  readonly askInput: HTMLInputElement | null;
}): void {
  const element = params.target instanceof HTMLElement ? params.target : null;
  const tag = element?.tagName ?? "";
  const isTyping =
    tag === "INPUT" ||
    tag === "TEXTAREA" ||
    tag === "SELECT" ||
    Boolean(element?.isContentEditable);

  if (params.key === "Escape" && params.hasActiveFilter) {
    params.preventDefault();
    params.onClearFilter();
    return;
  }

  if (
    params.key === "/" &&
    !isTyping &&
    !params.ctrlKey &&
    !params.metaKey &&
    !params.altKey &&
    params.askInput &&
    !params.askInput.disabled
  ) {
    params.preventDefault();
    params.askInput.focus();
  }
}

export interface NightWireShellProps {
  readonly productName: string;
  readonly state: NightWireShellState;
  readonly assetState?: ShellAssetState;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly panelErrors?: OptionalPanelErrors;
  readonly retryingPanels?: OptionalRetryingPanels;
  readonly onSubmitDraft?: (draft: string) => void;
  readonly onRetry?: () => void;
  readonly onRetryPanel?: (panel: OptionalPanelKey) => void;
}

export function NightWireShell({
  productName,
  state,
  assetState,
  privacyTrigger,
  panelErrors,
  retryingPanels,
  onSubmitDraft,
  onRetry,
  onRetryPanel,
}: NightWireShellProps) {
  const currentRoomId = state.status === "ready" ? state.roomId : null;
  const [selectedPrincipalId, setSelectedPrincipalId] = useState<string | null>(null);
  const [selectedPrincipalRoomId, setSelectedPrincipalRoomId] = useState<string | null>(null);
  const [highlightedEvidenceId, setHighlightedEvidenceId] = useState<string | null>(null);
  const [highlightedEvidenceRoomId, setHighlightedEvidenceRoomId] = useState<string | null>(null);
  const [dismissedAssetKey, setDismissedAssetKey] = useState<string | null>(null);
  const [hasInteractedWithFilter, setHasInteractedWithFilter] = useState(false);
  const askInputRef = useRef<HTMLInputElement>(null);
  const mainRef = useRef<HTMLElement | null>(null);
  const prevRoomIdRef = useRef<string | null>(currentRoomId);
  const selectedFilterRef = useRef<{ roomId: string | null; principalId: string | null }>({
    roomId: null,
    principalId: null,
  });
  const focusedContributionRef = useRef<{ contributionId: string; index: number } | null>(null);
  const prevContributionIdsRef = useRef<readonly string[]>([]);

  useEffect(() => {
    selectedFilterRef.current = { roomId: null, principalId: null };
    setSelectedPrincipalId(null);
    setSelectedPrincipalRoomId(null);
    setHighlightedEvidenceId(null);
    setHighlightedEvidenceRoomId(null);
    setHasInteractedWithFilter(false);
    focusedContributionRef.current = null;
  }, [currentRoomId]);

  const handleSelectPrincipal = useCallback(
    (principalId: string | null) => {
      selectedFilterRef.current = { roomId: currentRoomId, principalId };
      setSelectedPrincipalRoomId(currentRoomId);
      setSelectedPrincipalId(principalId);
      setHasInteractedWithFilter(true);
    },
    [currentRoomId],
  );

  const handleInspectEvidence = useCallback(
    (evidenceId: string | null) => {
      setHighlightedEvidenceRoomId(currentRoomId);
      setHighlightedEvidenceId(evidenceId);
    },
    [currentRoomId],
  );

  const handleClearEvidence = useCallback(
    (evidenceId: string) => {
      setHighlightedEvidenceId((current) => (current === evidenceId ? null : current));
    },
    [],
  );

  const handleAskInputElement = useCallback((element: HTMLInputElement | null) => {
    askInputRef.current = element;
  }, []);

  const handleMainElement = useCallback((element: HTMLElement | null) => {
    mainRef.current = element;
  }, []);

  const handleSkipToWire = useCallback(() => {
    mainRef.current?.focus();
  }, []);

  const handleMainFocus = useCallback((event: FocusEvent<HTMLElement>) => {
    const main = mainRef.current;
    const card =
      event.target instanceof HTMLElement
        ? event.target.closest<HTMLElement>("[data-contribution-id]")
        : null;
    const contributionId = card?.getAttribute("data-contribution-id");
    if (!contributionId || !main) {
      focusedContributionRef.current = null;
      return;
    }
    const cards = Array.from(main.querySelectorAll<HTMLElement>("article[data-contribution-id]"));
    focusedContributionRef.current = {
      contributionId,
      index: cards.findIndex((item) => item.getAttribute("data-contribution-id") === contributionId),
    };
  }, []);

  const handleMainBlur = useCallback((event: FocusEvent<HTMLElement>) => {
    const main = mainRef.current;
    const next = event.relatedTarget;
    const blurredToWhitespace =
      next === null &&
      event.target instanceof Node &&
      event.target.isConnected &&
      document.hasFocus();
    if (blurredToWhitespace || (next instanceof Node && main && !main.contains(next))) {
      focusedContributionRef.current = null;
    }
  }, []);

  useLayoutEffect(() => {
    const main = mainRef.current;
    const cards = main
      ? Array.from(main.querySelectorAll<HTMLElement>("article[data-contribution-id]"))
      : [];
    const currentIds = cards
      .map((item) => item.getAttribute("data-contribution-id") ?? "")
      .filter(Boolean);

    if (prevRoomIdRef.current !== currentRoomId || state.status !== "ready") {
      prevRoomIdRef.current = currentRoomId;
      focusedContributionRef.current = null;
      prevContributionIdsRef.current = currentIds;
      return;
    }

    const prevIds = prevContributionIdsRef.current;
    prevContributionIdsRef.current = currentIds;

    const tracked = focusedContributionRef.current;
    if (!tracked || !main) {
      return;
    }
    const wasPresent = prevIds.includes(tracked.contributionId);
    const isStillPresent = currentIds.includes(tracked.contributionId);
    if (!wasPresent || isStillPresent) {
      return;
    }

    const active = document.activeElement;
    const focusDropped = !active || active === document.body || !main.contains(active);
    if (!focusDropped) {
      return;
    }

    if (cards.length > 0) {
      const fallbackIndex = Math.min(Math.max(tracked.index, 0), cards.length - 1);
      const fallbackCard = cards[fallbackIndex] ?? cards[0];
      if (fallbackCard) {
        const nextId = fallbackCard.getAttribute("data-contribution-id") ?? "";
        focusedContributionRef.current = nextId
          ? { contributionId: nextId, index: fallbackIndex }
          : null;
        fallbackCard.focus();
        return;
      }
    }

    focusedContributionRef.current = null;
    main.focus();
  }, [currentRoomId, state]);

  const handleShellKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.defaultPrevented) {
      return;
    }
    handleNightWireShortcut({
      key: event.key,
      target: event.target,
      ctrlKey: event.ctrlKey,
      metaKey: event.metaKey,
      altKey: event.altKey,
      preventDefault: () => event.preventDefault(),
      hasActiveFilter: hasActiveParticipantFilter(state, currentRoomId, selectedFilterRef.current),
      onClearFilter: () => handleSelectPrincipal(null),
      askInput: askInputRef.current,
    });
  };

  useEffect(() => {
    const onDocumentKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.target !== document.body && event.target !== document.documentElement) {
        return;
      }
      handleNightWireShortcut({
        key: event.key,
        target: event.target,
        ctrlKey: event.ctrlKey,
        metaKey: event.metaKey,
        altKey: event.altKey,
        preventDefault: () => event.preventDefault(),
        hasActiveFilter: hasActiveParticipantFilter(state, currentRoomId, selectedFilterRef.current),
        onClearFilter: () => handleSelectPrincipal(null),
        askInput: askInputRef.current,
      });
    };
    document.addEventListener("keydown", onDocumentKeyDown);
    return () => document.removeEventListener("keydown", onDocumentKeyDown);
  }, [currentRoomId, state]);

  return (
    <NightWireShellView
      productName={productName}
      state={state}
      assetState={assetState}
      privacyTrigger={privacyTrigger}
      panelErrors={panelErrors}
      retryingPanels={retryingPanels}
      selectedPrincipalId={selectedPrincipalId}
      selectedPrincipalRoomId={selectedPrincipalRoomId}
      highlightedEvidenceId={highlightedEvidenceId}
      highlightedEvidenceRoomId={highlightedEvidenceRoomId}
      dismissedAssetKey={dismissedAssetKey}
      hasInteractedWithFilter={hasInteractedWithFilter}
      onMainElement={handleMainElement}
      onMainFocus={handleMainFocus}
      onMainBlur={handleMainBlur}
      onSkipToWire={handleSkipToWire}
      onAskInputElement={handleAskInputElement}
      onSubmitDraft={onSubmitDraft}
      onSelectPrincipal={handleSelectPrincipal}
      onInspectEvidence={handleInspectEvidence}
      onClearEvidence={handleClearEvidence}
      onDismissAssetNotice={setDismissedAssetKey}
      onShellKeyDown={handleShellKeyDown}
      onRetry={onRetry}
      onRetryPanel={onRetryPanel}
    />
  );
}
