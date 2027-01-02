import type { BotCharacterId } from "./BotAvatar";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { KeyboardEvent, KeyboardEventHandler } from "react";

import {
  BotCapabilityBadge,
  type BadgeBotSummary,
  type BadgeCancelConflictNotice,
  type BadgeRuntimeBotRun,
} from "./BotCapabilityBadge";
import {
  AlertIcon,
  BotIcon,
  CalendarIcon,
  ChevronIcon,
  JournalIcon,
  PanelRightIcon,
  EvidenceIcon,
  OverviewIcon,
  RebriefIcon,
  ReceiptsIcon,
  SearchPinIcon,
} from "./Icons";
import {
  CatalystsPanel,
  type CatalystsPanelProps,
} from "./CatalystsPanel";
import {
  ThesisJournalPanel,
  type ThesisJournalPanelProps,
} from "./ThesisJournalPanel";
import {
  RebriefComparison,
  type RebriefComparisonProps,
} from "./RebriefComparison";
import {
  RoomSearchPinsPanel,
  type RoomSearchPinsPanelProps,
} from "./RoomSearchPinsPanel";

export interface InspectorEvidenceItem {
  readonly evidence_id: string;
  readonly room_id: string;
  readonly source_name: string;
  readonly source_kind: "filing" | "market_data" | "portfolio" | "calculation" | "document";
  readonly title: string;
  readonly locator: string;
  readonly excerpt: string;
  readonly observation_time: string;
  readonly retrieved_at: string;
  readonly visibility?: "private" | "shared" | "restricted" | "deleted";
  readonly redaction_reason?: string | null;
  readonly conflict_group_id?: string | null;
  readonly license_class?:
    | "open_government"
    | "open_reference"
    | "personal_free_tier"
    | "byo_commercial"
    | "user_supplied";
  readonly redistribution_allowed?: boolean;
  readonly attribution_text?: string | null;
}

export interface InspectorClaimLink {
  readonly claim_id: string;
  readonly statement: string;
  readonly contribution_id: string;
  readonly author_display_name?: string;
  readonly recorded_at?: string;
  readonly evidence_ids: readonly string[];
}

export interface InspectorLedgerEntry {
  readonly entry_id: string;
  readonly tag: string;
  readonly text: string;
  readonly status: "ok" | "flag" | "warn";
  readonly recorded_at?: string;
  readonly evidence_ids?: readonly string[];
  readonly label?: string;
  readonly detail?: string;
  readonly amount_display?: string;
}

export interface InspectorLedgerData {
  readonly artifact_id: string;
  readonly source_count?: number;
  readonly conflict_count?: number;
  readonly entries: readonly InspectorLedgerEntry[];
  readonly note?: string;
}

export interface InspectorDissentItem {
  readonly dissent_id: string;
  readonly contributor: {
    readonly principal_id: string;
    readonly kind: "human" | "bot";
    readonly display_name: string;
    readonly handle?: string;
  };
  readonly label: string;
  readonly position: string;
  readonly rationale: string;
  readonly evidence_ids: readonly string[];
}

export interface InspectorVerdictData {
  readonly artifact_id: string;
  readonly verdict: string;
  readonly verdict_code: string;
  readonly confidence_label: string;
  readonly stance_label?: string;
  readonly move_summary?: string;
  readonly window_label?: string;
  readonly foot_note?: string;
  readonly dissent: readonly InspectorDissentItem[];
}

export interface InspectorMissingVoice {
  readonly principal_id: string;
  readonly display_name: string;
  readonly reason: string;
  readonly detail: string;
}

export interface InspectorBriefingContributor {
  readonly principal_id: string;
  readonly display_name: string;
  readonly handle?: string;
}

export interface InspectorBriefingData {
  readonly artifact_id: string;
  readonly title: string;
  readonly lede: string;
  readonly version: number;
  readonly status: "current" | "superseded";
  readonly created_at: string;
  readonly question_title?: string | null;
  readonly question_contribution_id?: string | null;
  readonly mandate_artifact_id?: string | null;
  readonly mandate_version?: number | null;
  readonly mandate_summary?: string | null;
  readonly supersedes?: string | null;
  readonly contributors?: readonly InspectorBriefingContributor[];
  readonly contribution_ids: readonly string[];
  readonly evidence_ids: readonly string[];
}

export interface InspectorBookPosition {
  readonly position_id: string;
  readonly symbol: string;
  readonly name: string;
  readonly weight_pct: number;
  readonly weight_display: string;
  readonly market_value: number;
  readonly market_value_display: string;
  readonly status_label: string;
  readonly last_display?: string;
  readonly change_display?: string;
  readonly flags?: readonly string[];
}

export interface InspectorBookData {
  readonly artifact_id: string;
  readonly as_of: string;
  readonly positions: readonly InspectorBookPosition[];
  readonly totals: {
    readonly market_value: number;
    readonly market_value_display: string;
    readonly position_count: number;
  };
  readonly warnings: readonly string[];
  readonly cap_status?: {
    readonly status: "over" | "inside" | "not_evaluated";
    readonly text: string;
  };
  readonly target_mix_display?: string;
}

export interface InspectorToolReceipt {
  readonly tool_call_id: string;
  readonly run_id: string;
  readonly turn_id: string;
  readonly room_id: string;
  readonly bot_id: string;
  readonly bot_version: number;
  readonly tool_id: string;
  readonly tool_version: string;
  readonly status: string;
  readonly execution_mode: "synthetic" | "live";
  readonly canonical_args_digest: string;
  readonly safe_input_summary: string;
  readonly outcome_summary?: string | null;
  readonly approval_id?: string | null;
  readonly approval_status?: string | null;
  readonly evidence_ids: readonly string[];
  readonly isolation: {
    readonly backend: "synthetic" | "docker" | "podman" | "apple_container";
    readonly network_egress: "none" | "brokered_allowlist";
    readonly read_only_root_fs: true;
    readonly limit_exceeded?: string | null;
    readonly vault_ref?: string | null;
  };
  readonly cost: {
    readonly tokens_used: number;
    readonly duration_ms: number;
    readonly estimated_cost_micros: number;
    readonly currency: string;
    readonly quota_bucket?: string | null;
  };
  readonly post_revocation_redacted: boolean;
  readonly warnings: readonly string[];
  readonly requested_at: string;
  readonly started_at?: string | null;
  readonly completed_at?: string | null;
}

export interface InspectorSelectedMessage {
  readonly contribution_id: string;
  readonly title: string;
  readonly summary: string;
  readonly body: string;
  readonly author_display_name: string;
  readonly created_at: string;
  readonly evidence_ids: readonly string[];
  readonly dissent?: boolean;
}

export type InspectorTab =
  | "overview"
  | "bot_spec"
  | "evidence"
  | "receipts"
  | "rebrief"
  | "search"
  | "catalysts"
  | "theses";

export interface InspectorAlertsBannerProps {
  readonly ledger?: InspectorLedgerData | null;
  readonly missingVoices?: readonly InspectorMissingVoice[];
  readonly inspectorCollapsed?: boolean;
  readonly onInspectConflicts?: () => void;
  readonly onInspectMissingVoices?: () => void;
  readonly onSelectEvidence?: (evidenceId: string) => void;
}

export interface InspectorCitedDocumentState {
  readonly status: "loading" | "ready" | "unavailable";
  readonly documentId: string;
  readonly citationId: string;
  readonly pageOrRow: number;
  readonly filename: string | null;
  readonly scope: "owner_private" | "room_shared" | null;
  readonly licenseClass: string | null;
  readonly locatorLabel: string | null;
  readonly excerptText: string | null;
  readonly unavailableReason: string | null;
}

export interface RoomInspectorProps {
  readonly roomProfile: "night_wire" | "general";
  readonly briefing?: InspectorBriefingData | null;
  readonly verdict?: InspectorVerdictData | null;
  readonly selectedMessage?: InspectorSelectedMessage | null;
  readonly claims?: readonly InspectorClaimLink[];
  readonly evidence: readonly InspectorEvidenceItem[];
  readonly ledger?: InspectorLedgerData | null;
  readonly missingVoices?: readonly InspectorMissingVoice[];
  readonly book?: InspectorBookData | null;
  readonly toolReceipts?: readonly InspectorToolReceipt[];
  readonly bots?: readonly BadgeBotSummary[];
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly selectedBotPrincipalId?: string | null;
  readonly activeRuns?: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshRuntimeState?: () => Promise<unknown> | void;
  readonly highlightedEvidenceId?: string | null;
  readonly citedDocument?: InspectorCitedDocumentState | null;
  readonly missingEvidenceId?: string | null;
  readonly citationFocusRequestId?: number;
  readonly activeTab?: InspectorTab;
  readonly onSelectTab?: (tab: InspectorTab) => void;
  readonly onSelectEvidence?: (evidenceId: string) => void;
  readonly onJumpToQuestion?: (contributionId: string) => void;
  readonly rebriefProps?: RebriefComparisonProps | null;
  readonly searchPinsProps?: RoomSearchPinsPanelProps | null;
  readonly catalystsProps?: CatalystsPanelProps | null;
  readonly thesisJournalProps?: ThesisJournalPanelProps | null;
  readonly onClose?: () => void;
  readonly closeLabel?: string;
}

export interface InspectorTabOption {
  readonly id: InspectorTab;
  readonly label: string;
}

export interface RoomInspectorViewProps extends RoomInspectorProps {
  readonly baseId: string;
  readonly uncontrolledTab: InspectorTab;
  readonly internalHighlightedId: string | null;
  readonly expandedEvidenceIds: ReadonlySet<string>;
  readonly expandedReceiptIds: ReadonlySet<string>;
  readonly onRootElement?: (element: HTMLElement | null) => void;
  readonly onTabListElement?: (element: HTMLElement | null) => void;
  readonly onChooseTab: (tab: InspectorTab) => void;
  readonly onTabKeyDown: (
    tabs: readonly InspectorTabOption[],
    resolvedTab: InspectorTab,
  ) => KeyboardEventHandler<HTMLButtonElement>;
  readonly onInspectEvidence: (evidenceId: string) => void;
  readonly onInspectRebriefEvidence: (evidenceId: string) => void;
  readonly onToggleEvidenceExpanded: (evidenceId: string) => void;
  readonly onToggleReceiptExpanded: (toolCallId: string) => void;
}

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcClock(iso: string | null | undefined, includeDate = true): string {
  if (!iso) {
    return "— UTC";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "— UTC";
  }
  const date = new Date(parsed);
  const time = `${pad2(date.getUTCHours())}:${pad2(date.getUTCMinutes())}:${pad2(date.getUTCSeconds())} UTC`;
  if (!includeDate) {
    return time;
  }
  return `${date.getUTCFullYear()}-${pad2(date.getUTCMonth() + 1)}-${pad2(date.getUTCDate())} ${time}`;
}

function formatLocaleReviewDate(iso: string, locale?: string): string {
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return iso;
  }
  try {
    return new Intl.DateTimeFormat(locale, {
      dateStyle: "medium",
      timeStyle: "short",
    }).format(new Date(parsed));
  } catch {
    return iso;
  }
}

function missingReasonWords(reason: string): string {
  switch (reason) {
    case "cancelled":
      return "Cancelled";
    case "failed":
      return "Failed";
    case "timed_out":
      return "Timed out";
    case "removed":
      return "Removed from room";
    case "budget_exceeded":
      return "Budget exceeded";
    case "approval_denied":
      return "Approval denied";
    case "unavailable":
      return "Unavailable";
    default:
      return reason;
  }
}

function ledgerStatusBadgeText(status: InspectorLedgerEntry["status"]): string {
  switch (status) {
    case "flag":
      return "Conflict";
    case "warn":
      return "Warning";
    case "ok":
      return "Verified";
  }
}

function sortLedgerConflictFirst(
  entries: readonly InspectorLedgerEntry[],
): readonly InspectorLedgerEntry[] {
  const rank = (status: InspectorLedgerEntry["status"]) =>
    status === "flag" ? 0 : status === "warn" ? 1 : 2;
  return [...entries].sort((a, b) => rank(a.status) - rank(b.status));
}

function resolveAuthoritativeConflictCount(ledger: InspectorLedgerData | null | undefined): number {
  if (!ledger) {
    return 0;
  }
  if (ledger.conflict_count !== undefined) {
    return ledger.conflict_count;
  }
  return ledger.entries.filter((entry) => entry.status === "flag").length;
}

export function InspectorAlertsBanner({
  ledger,
  missingVoices = [],
  inspectorCollapsed = false,
  onInspectConflicts,
  onInspectMissingVoices,
  onSelectEvidence,
}: InspectorAlertsBannerProps) {
  const conflictEntries = (ledger?.entries ?? []).filter((entry) => entry.status === "flag");
  // Always align with server-authoritative conflict_count (F20).
  const conflictCount = resolveAuthoritativeConflictCount(ledger);
  const hasConflictAlert = conflictCount > 0 || conflictEntries.length > 0;

  if (!hasConflictAlert && missingVoices.length === 0) {
    return null;
  }

  return (
    <section
      className="tq-alerts-banner"
      role="region"
      aria-label="Active ledger conflicts and missing voices"
      data-testid="inspector-alerts-banner"
      data-inspector-collapsed={inspectorCollapsed ? "true" : "false"}
    >
      <div className="tq-alerts-banner-head">
        <h2 className="tq-alerts-banner-title">
          <AlertIcon />
          {conflictCount > 0
            ? `${conflictCount} source ${conflictCount === 1 ? "conflict" : "conflicts"}`
            : ""}
          {missingVoices.length > 0
            ? `${hasConflictAlert ? " · " : ""}${missingVoices.length} missing ${missingVoices.length === 1 ? "reply" : "replies"}`
            : ""}
        </h2>
        <div className="tq-chip-row">
          {hasConflictAlert && onInspectConflicts ? (
            <button type="button" className="tq-button" onClick={onInspectConflicts}>
              Inspect conflicts <ChevronIcon />
            </button>
          ) : null}
          {missingVoices.length > 0 && onInspectMissingVoices ? (
            <button type="button" className="tq-button" onClick={onInspectMissingVoices}>
              {missingVoices.length === 1 ? `Inspect ${missingVoices[0]!.display_name}` : "Inspect replies"} <ChevronIcon />
            </button>
          ) : null}
        </div>
      </div>

      <ul className="tq-alerts-list">
        {conflictEntries.map((entry) => (
          <li key={entry.entry_id} className="tq-alert-row" data-conflict-entry-id={entry.entry_id}>
            <span>
              <span className="tq-alert-badge">Conflict</span>
              <strong>{entry.tag}:</strong> {entry.text}
            </span>
            {entry.evidence_ids && entry.evidence_ids.length > 0 && onSelectEvidence ? (
              <button
                type="button"
                className="tq-evidence-chip"
                onClick={() => onSelectEvidence(entry.evidence_ids![0]!)}
              >
                Source {entry.evidence_ids[0]}
              </button>
            ) : null}
          </li>
        ))}

        {missingVoices.map((voice) => (
          <li
            key={`${voice.principal_id}-${voice.reason}`}
            className={onInspectMissingVoices ? "nw-sr-only" : "tq-alert-row"}
            data-missing-voice-id={voice.principal_id}
          >
            <span>
              <span className="tq-alert-badge tq-alert-badge--warn">Missing reply</span>
              <strong>{voice.display_name}</strong> ({missingReasonWords(voice.reason)}):{" "}
              {voice.detail}
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}

export function RoomInspectorView({
  baseId,
  roomProfile,
  briefing = null,
  verdict = null,
  selectedMessage = null,
  claims = [],
  evidence,
  ledger = null,
  missingVoices = [],
  book = null,
  toolReceipts = [],
  bots,
  botAvatarByPrincipalId,
  selectedBotPrincipalId = null,
  activeRuns = [],
  busyRunIds,
  cancelConflictByRunId,
  onCancelRun,
  onRefreshRuntimeState,
  highlightedEvidenceId,
  citedDocument = null,
  missingEvidenceId = null,
  activeTab,
  uncontrolledTab,
  internalHighlightedId,
  expandedEvidenceIds,
  expandedReceiptIds,
  rebriefProps = null,
  searchPinsProps = null,
  catalystsProps = null,
  thesisJournalProps = null,
  closeLabel = "Collapse inspector",
  onRootElement,
  onTabListElement,
  onChooseTab,
  onTabKeyDown,
  onInspectEvidence,
  onInspectRebriefEvidence,
  onToggleEvidenceExpanded,
  onToggleReceiptExpanded,
  onJumpToQuestion,
  onClose,
}: RoomInspectorViewProps) {
  const hasBotSpecTab = bots !== undefined || selectedBotPrincipalId !== null;
  const tabs: InspectorTabOption[] = [
    { id: "overview", label: "Overview" },
    ...(hasBotSpecTab ? [{ id: "bot_spec" as const, label: "Bot details" }] : []),
    { id: "evidence", label: `Evidence (${evidence.length})` },
    { id: "receipts", label: `Receipts (${toolReceipts.length})` },
  ];
  if (rebriefProps) {
    tabs.push({ id: "rebrief", label: "Re-briefs" });
  }
  if (searchPinsProps) {
    tabs.push({ id: "search", label: "Search & Pins" });
  }
  if (catalystsProps) {
    const catalystCount = catalystsProps.data?.total ?? 0;
    tabs.push({
      id: "catalysts",
      label: catalystCount > 0 ? `Catalysts (${catalystCount})` : "Catalysts",
    });
  }
  if (thesisJournalProps) {
    const dueCount = thesisJournalProps.dueCount ?? thesisJournalProps.data?.due_count ?? 0;
    const totalCount = thesisJournalProps.data?.total ?? 0;
    tabs.push({
      id: "theses",
      label:
        dueCount > 0
          ? `Thesis journal (${dueCount} due)`
          : totalCount > 0
            ? `Thesis journal (${totalCount})`
            : "Thesis journal",
    });
  }

  const dueTheses =
    thesisJournalProps?.dueTheses ??
    (thesisJournalProps?.data?.items ?? []).filter((entry) => entry.review_status === "due");
  const dueThesesCount = thesisJournalProps?.dueCount ?? thesisJournalProps?.data?.due_count ?? 0;

  const desiredTab = activeTab ?? uncontrolledTab;
  const resolvedTab: InspectorTab = tabs.some((tab) => tab.id === desiredTab)
    ? desiredTab
    : "overview";

  const evidenceById = new Map<string, InspectorEvidenceItem>();
  for (const item of evidence) {
    evidenceById.set(item.evidence_id, item);
  }

  // Distinguish controlled explicit `null` from omitted uncontrolled prop (F07).
  const effectiveHighlightedId =
    highlightedEvidenceId !== undefined ? highlightedEvidenceId : internalHighlightedId;

  const sortedLedgerEntries = ledger ? sortLedgerConflictFirst(ledger.entries) : [];
  const authoritativeConflictCount = resolveAuthoritativeConflictCount(ledger);
  const showFinanceBookPanel = roomProfile === "night_wire";

  return (
    <aside
      ref={onRootElement}
      className="tq-inspector"
      aria-label="Contextual room inspector"
      data-testid="room-inspector"
      data-room-profile={roomProfile}
    >
      <div className="tq-inspector-header">
        <h2 className="tq-inspector-title">Inspector</h2>
        {onClose ? (
          <button
            type="button"
            className="tq-icon-btn"
            aria-label={closeLabel}
            title={closeLabel}
            data-tooltip={closeLabel}
            onClick={onClose}
          >
            <PanelRightIcon size={18} />
          </button>
        ) : null}
      </div>

      <div
        ref={onTabListElement}
        className="tq-inspector-tabs tq-inspector-tabs--icons"
        role="tablist"
        aria-label="Inspector sections"
      >
        {tabs.map((tab) => {
          const isSelected = resolvedTab === tab.id;
          const badgeCount =
            tab.id === "evidence"
              ? evidence.length
              : tab.id === "receipts"
                ? toolReceipts.length
                : tab.id === "catalysts"
                  ? (catalystsProps?.data?.total ?? 0)
                  : tab.id === "theses"
                    ? (dueThesesCount > 0 ? dueThesesCount : (thesisJournalProps?.data?.total ?? 0))
                    : null;
          const tabIcon =
            tab.id === "overview" ? (
              <OverviewIcon size={18} />
            ) : tab.id === "bot_spec" ? (
              <BotIcon size={19} />
            ) : tab.id === "evidence" ? (
              <EvidenceIcon size={18} />
            ) : tab.id === "receipts" ? (
              <ReceiptsIcon size={18} />
            ) : tab.id === "rebrief" ? (
              <RebriefIcon size={18} />
            ) : tab.id === "catalysts" ? (
              <CalendarIcon size={18} />
            ) : tab.id === "theses" ? (
              <JournalIcon size={18} />
            ) : (
              <SearchPinIcon size={18} />
            );
          return (
            <button
              key={tab.id}
              id={`${baseId}-tab-${tab.id}`}
              type="button"
              role="tab"
              className="tq-inspector-tab tq-inspector-tab--icon"
              data-inspector-tab={tab.id}
              aria-label={tab.label}
              title={tab.label}
              data-tooltip={tab.label}
              aria-selected={isSelected}
              aria-controls={`${baseId}-panel-${tab.id}`}
              tabIndex={isSelected ? 0 : -1}
              onClick={() => onChooseTab(tab.id)}
              onKeyDown={onTabKeyDown(tabs, resolvedTab)}
            >
              {tabIcon}
              {badgeCount !== null && badgeCount > 0 ? (
                <span className="tq-inspector-tab-count" aria-hidden="true">
                  {badgeCount}
                </span>
              ) : null}
            </button>
          );
        })}
      </div>

      {/* Keep panel containers mounted (hidden when inactive) so aria-controls always resolves (F26) */}
      <div
        id={`${baseId}-panel-overview`}
        role="tabpanel"
        aria-labelledby={`${baseId}-tab-overview`}
        className="tq-rebrief"
        hidden={resolvedTab !== "overview"}
      >
        {resolvedTab === "overview" ? (
          <>
            {dueTheses.length > 0 || dueThesesCount > 0 ? (
              <section
                className="tq-inspector-section tq-overview-due-theses"
                aria-label="Theses due for review"
                data-testid="inspector-due-theses"
              >
                <div className="tq-inspector-section-head">
                  <h3 className="tq-inspector-section-title">Due for review</h3>
                  <span className="tq-thesis-status tq-thesis-status--due" data-testid="inspector-due-theses-count">
                    {dueThesesCount} due
                  </span>
                </div>
                {dueTheses.length > 0 ? (
                  <ul className="tq-overview-due-list">
                    {dueTheses.map((entry) => (
                      <li
                        key={entry.thesis_id}
                        className="tq-overview-due-item"
                        data-due-thesis-id={entry.thesis_id}
                      >
                        <div className="tq-thesis-card-head">
                          <div className="tq-thesis-badges">
                            {entry.ticker ? (
                              <span className="tq-thesis-ticker">{entry.ticker}</span>
                            ) : null}
                            <span className="tq-thesis-stance">{entry.stance_label}</span>
                          </div>
                          <span className="tq-thesis-status tq-thesis-status--due">
                            {entry.review_status_label}
                          </span>
                        </div>
                        <p className="tq-overview-due-topic">{entry.topic}</p>
                        <p className="tq-meta-line tq-overview-due-date">
                          Target review:{" "}
                          <time dateTime={entry.target_review_at}>
                            {formatLocaleReviewDate(entry.target_review_at, thesisJournalProps?.locale)}
                          </time>{" "}
                          <span className="tq-thesis-utc-exact">({entry.target_review_at})</span>
                        </p>
                        <p className="tq-meta-line">
                          Invalidation: {entry.invalidation_trigger}
                        </p>
                      </li>
                    ))}
                  </ul>
                ) : null}
                {thesisJournalProps ? (
                  <button
                    type="button"
                    className="tq-button"
                    onClick={() => onChooseTab("theses")}
                    data-testid="inspector-open-thesis-journal"
                  >
                    Open thesis journal
                  </button>
                ) : null}
              </section>
            ) : null}
            {!selectedMessage &&
            !briefing &&
            !missingVoices.length &&
            !ledger &&
            !showFinanceBookPanel &&
            dueTheses.length === 0 &&
            dueThesesCount === 0 ? (
              <section className="tq-inspector-section">
                <h3 className="tq-inspector-section-title">Room overview</h3>
                <p className="tq-status-note">
                  {hasBotSpecTab
                    ? "Inspect a bot or open a source in the conversation to see its details."
                    : "Open a source in the conversation to see its details."}
                </p>
              </section>
            ) : null}
            {selectedMessage ? (
              <section className="tq-inspector-section" aria-label="Inspected dispatch">
                <div className="tq-inspector-section-head">
                  <h3 className="tq-inspector-section-title">Inspected message</h3>
                  <span className="tq-meta-line">
                    {selectedMessage.author_display_name} ·{" "}
                    {formatUtcClock(selectedMessage.created_at)}
                  </span>
                </div>
                <div className="tq-dissent-head">
                  <strong>{selectedMessage.title}</strong>
                  {selectedMessage.dissent ? (
                    <span className="tq-dissent-badge">Dissent</span>
                  ) : null}
                </div>
                <p className="tq-status-note">{selectedMessage.body}</p>
                {selectedMessage.evidence_ids.length > 0 ? (
                  <div className="tq-chip-row" role="group" aria-label="Inspected message evidence">
                    {selectedMessage.evidence_ids.map((evidenceId) => {
                      const matched = evidenceById.get(evidenceId);
                      return (
                        <button
                          key={evidenceId}
                          type="button"
                          className="tq-evidence-chip"
                          aria-pressed={effectiveHighlightedId === evidenceId}
                          onClick={() => onInspectEvidence(evidenceId)}
                        >
                          {matched
                            ? `${matched.source_name} (${formatUtcClock(matched.observation_time, false)})`
                            : `Evidence ${evidenceId}`}
                        </button>
                      );
                    })}
                  </div>
                ) : null}
              </section>
            ) : null}

            {briefing ? (
              <section
                className="tq-synthesis-card"
                aria-labelledby={`${baseId}-briefing-heading`}
                data-briefing-artifact-id={briefing.artifact_id}
              >
                <div className="tq-synthesis-slug">
                  <span>
                    Brief v{briefing.version} ·{" "}
                    {briefing.status === "current" ? "Current" : "Superseded"}
                  </span>
                  <span>{formatUtcClock(briefing.created_at)}</span>
                </div>
                <h3 id={`${baseId}-briefing-heading`} className="tq-synthesis-title">
                  {briefing.title}
                </h3>
                <p className="tq-synthesis-lede">{briefing.lede}</p>

                <div className="tq-synthesis-lineage">
                  {briefing.question_title ? (
                    <span>
                      Question:{" "}
                      {briefing.question_contribution_id && onJumpToQuestion ? (
                        <button
                          type="button"
                          className="tq-evidence-chip"
                          onClick={() => onJumpToQuestion(briefing.question_contribution_id!)}
                        >
                          {briefing.question_title}
                        </button>
                      ) : (
                        briefing.question_title
                      )}
                    </span>
                  ) : null}
                  {briefing.mandate_summary ? (
                    <span>
                      Mandate{briefing.mandate_version ? ` v${briefing.mandate_version}` : ""}:{" "}
                      {briefing.mandate_summary}
                    </span>
                  ) : null}
                  {briefing.contributors && briefing.contributors.length > 0 ? (
                    <span>
                      Contributors:{" "}
                      {briefing.contributors.map((c) => c.display_name).join(", ")}
                    </span>
                  ) : null}
                </div>

                <div className="tq-conclusion-split">
                  {verdict ? (
                    <div
                      className="tq-verdict-box"
                      role="region"
                      aria-label="Server-authored verdict"
                      data-verdict-artifact-id={verdict.artifact_id}
                    >
                      <div className="tq-verdict-grid">
                        <div className="tq-verdict-cell">
                          <span className="tq-verdict-label">Verdict</span>
                          <span className="tq-verdict-value">{verdict.verdict}</span>
                        </div>
                        {verdict.stance_label ? (
                          <div className="tq-verdict-cell">
                            <span className="tq-verdict-label">Stance</span>
                            <span className="tq-verdict-value tq-verdict-value--amber">
                              {verdict.stance_label}
                            </span>
                          </div>
                        ) : null}
                        <div className="tq-verdict-cell">
                          <span className="tq-verdict-label">Code</span>
                          <span className="tq-verdict-value">{verdict.verdict_code}</span>
                        </div>
                        <div className="tq-verdict-cell">
                          <span className="tq-verdict-label">Confidence</span>
                          <span className="tq-verdict-value">{verdict.confidence_label}</span>
                        </div>
                      </div>
                      {verdict.move_summary ? (
                        <p className="tq-meta-line">Move: {verdict.move_summary}</p>
                      ) : null}
                      {verdict.window_label ? (
                        <p className="tq-meta-line">Window: {verdict.window_label}</p>
                      ) : null}
                      {verdict.foot_note ? (
                        <p className="tq-meta-line">{verdict.foot_note}</p>
                      ) : null}
                    </div>
                  ) : null}

                  {verdict && verdict.dissent.length > 0 ? (
                    <ul className="tq-dissent-list" aria-label="Dissent beside conclusion">
                      {verdict.dissent.map((entry) => (
                        <li
                          key={entry.dissent_id}
                          className="tq-dissent-item"
                          data-dissent-id={entry.dissent_id}
                        >
                          <div className="tq-dissent-head">
                            <span className="tq-dissent-badge">Dissent</span>
                            <span className="tq-meta-line">{entry.label}</span>
                            <strong>{entry.contributor.display_name}</strong>
                          </div>
                          <p className="tq-dissent-body">
                            {entry.position} — {entry.rationale}
                          </p>
                          {entry.evidence_ids.length > 0 ? (
                            <div className="tq-chip-row">
                              {entry.evidence_ids.map((evidenceId) => (
                                <button
                                  key={evidenceId}
                                  type="button"
                                  className="tq-evidence-chip"
                                  aria-pressed={effectiveHighlightedId === evidenceId}
                                  onClick={() => onInspectEvidence(evidenceId)}
                                >
                                  Source {evidenceId}
                                </button>
                              ))}
                            </div>
                          ) : null}
                        </li>
                      ))}
                    </ul>
                  ) : null}
                </div>

                {briefing.evidence_ids.length > 0 ? (
                  <div className="tq-chip-row" role="group" aria-label="Synthesis evidence links">
                    {briefing.evidence_ids.map((evidenceId) => {
                      const matched = evidenceById.get(evidenceId);
                      return (
                        <button
                          key={evidenceId}
                          type="button"
                          className="tq-evidence-chip"
                          aria-pressed={effectiveHighlightedId === evidenceId}
                          onClick={() => onInspectEvidence(evidenceId)}
                        >
                          {matched
                            ? `${matched.source_name} · ${formatUtcClock(matched.observation_time, false)}`
                            : `Evidence ${evidenceId}`}
                        </button>
                      );
                    })}
                  </div>
                ) : null}
              </section>
            ) : null}

            {missingVoices.length > 0 ? (
              <section
                className="tq-inspector-section"
                aria-label="Missing replies"
                data-testid="inspector-missing-voices"
              >
                <div className="tq-inspector-section-head">
                  <h3 className="tq-inspector-section-title">
                    {missingVoices.length === 1 ? "Missing reply" : "Missing replies"}
                  </h3>
                </div>
                <ul className="tq-inspector-list">
                  {missingVoices.map((voice) => (
                    <li
                      key={`${voice.principal_id}-${voice.reason}`}
                      className="tq-claim-card"
                      data-missing-voice={voice.principal_id}
                    >
                      <div className="tq-inspector-section-head">
                        <strong>{voice.display_name}</strong>
                        <span className="tq-alert-badge tq-alert-badge--warn">
                          {missingReasonWords(voice.reason)}
                        </span>
                      </div>
                      <p className="tq-status-note">{voice.detail}</p>
                    </li>
                  ))}
                </ul>
              </section>
            ) : null}

            {ledger ? (
              <section
                className="tq-inspector-section"
                aria-label="Provenance and conflict ledger"
                data-testid="inspector-ledger"
              >
                <div className="tq-inspector-section-head">
                  <h3 className="tq-inspector-section-title">Provenance ledger</h3>
                  <span className="tq-meta-line">
                    {ledger.source_count ?? sortedLedgerEntries.length} sources ·{" "}
                    {authoritativeConflictCount}{" "}
                    {authoritativeConflictCount === 1 ? "conflict" : "conflicts"}
                  </span>
                </div>
                {sortedLedgerEntries.length === 0 ? (
                  <p className="tq-status-note">No ledger rows recorded.</p>
                ) : (
                  <ul className="tq-inspector-list">
                    {sortedLedgerEntries.map((entry) => (
                      <li
                        key={entry.entry_id}
                        className={`tq-ledger-card tq-ledger-card--${entry.status}`}
                        data-ledger-entry-id={entry.entry_id}
                        data-ledger-status={entry.status}
                      >
                        <div className="tq-inspector-section-head">
                          <strong>{entry.tag}</strong>
                          <span
                            className={`tq-alert-badge${
                              entry.status === "warn"
                                ? " tq-alert-badge--warn"
                                : entry.status === "ok"
                                  ? " tq-alert-badge--ok"
                                  : ""
                            }`}
                          >
                            {ledgerStatusBadgeText(entry.status)}
                          </span>
                        </div>
                        <p className="tq-status-note">
                          {entry.text}
                          {entry.amount_display ? ` (${entry.amount_display})` : ""}
                        </p>
                        {entry.recorded_at ? (
                          <span className="tq-meta-line">
                            Recorded {formatUtcClock(entry.recorded_at)}
                          </span>
                        ) : null}
                        {entry.evidence_ids && entry.evidence_ids.length > 0 ? (
                          <div className="tq-chip-row">
                            {entry.evidence_ids.map((evidenceId) => (
                              <button
                                key={evidenceId}
                                type="button"
                                className="tq-evidence-chip"
                                onClick={() => onInspectEvidence(evidenceId)}
                              >
                                Source {evidenceId}
                              </button>
                            ))}
                          </div>
                        ) : null}
                      </li>
                    ))}
                  </ul>
                )}
                {ledger.note ? <p className="tq-meta-line">{ledger.note}</p> : null}
              </section>
            ) : null}

            {showFinanceBookPanel ? (
              <section
                className="tq-inspector-section"
                aria-label="Authorized book snapshot"
                data-testid="inspector-book-panel"
              >
                <div className="tq-inspector-section-head">
                  <h3 className="tq-inspector-section-title">Portfolio (Night Wire)</h3>
                  {book ? (
                    <span className="tq-meta-line">
                      as of {formatUtcClock(book.as_of)} · {book.totals.market_value_display}
                    </span>
                  ) : (
                    <span className="tq-meta-line">No portfolio</span>
                  )}
                </div>

                {book ? (
                  <>
                    {book.cap_status ? (
                      <p className="tq-meta-line" data-cap-status={book.cap_status.status}>
                        {book.cap_status.text}
                      </p>
                    ) : null}
                    {book.target_mix_display ? (
                      <p className="tq-meta-line">{book.target_mix_display}</p>
                    ) : null}

                    <div className="tq-book-table-wrap">
                      <table className="tq-book-table">
                        <caption className="nw-sr-only">Authorized portfolio book snapshot</caption>
                        <thead>
                          <tr>
                            <th scope="col">Symbol</th>
                            <th scope="col" className="tq-book-num">
                              Weight
                            </th>
                            <th scope="col" className="tq-book-num">
                              Value
                            </th>
                            <th scope="col">Status</th>
                          </tr>
                        </thead>
                        <tbody>
                          {book.positions.map((pos) => (
                            <tr key={pos.position_id} data-position-id={pos.position_id}>
                              <td>
                                <strong>{pos.symbol}</strong>
                                <span className="nw-sr-only"> {pos.name}</span>
                                {pos.last_display ? (
                                  <div className="tq-meta-line">
                                    {pos.last_display}
                                    {pos.change_display ? ` (${pos.change_display})` : ""}
                                  </div>
                                ) : null}
                              </td>
                              <td className="tq-book-num">{pos.weight_display}</td>
                              <td className="tq-book-num">{pos.market_value_display}</td>
                              <td>
                                {pos.status_label}
                                {pos.flags && pos.flags.length > 0
                                  ? ` [${pos.flags.join(", ")}]`
                                  : ""}
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>

                    <p className="tq-meta-line">
                      {book.totals.position_count}{" "}
                      {book.totals.position_count === 1 ? "position" : "positions"} · Total{" "}
                      {book.totals.market_value_display}
                    </p>

                    {book.warnings.length > 0 ? (
                      <ul className="tq-inspector-list" aria-label="Book warnings">
                        {book.warnings.map((warning, idx) => (
                          <li key={`${idx}-${warning}`} className="tq-meta-line">
                            Warning: {warning}
                          </li>
                        ))}
                      </ul>
                    ) : null}
                  </>
                ) : (
                  <p className="tq-status-note">No portfolio is available to you here.</p>
                )}
              </section>
            ) : null}
          </>
        ) : null}
      </div>

      {hasBotSpecTab ? (
        <div
          id={`${baseId}-panel-bot_spec`}
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-bot_spec`}
          className="tq-rebrief"
          hidden={resolvedTab !== "bot_spec"}
        >
          {resolvedTab === "bot_spec" ? (
            <section
              className="tq-inspector-section"
              aria-label="Bot capability specification"
              data-testid="inspector-bot-spec-panel"
            >
              <div className="nw-sr-only">
                <h3 className="tq-inspector-section-title">Bot details</h3>
                <span className="tq-meta-line">
                  {(bots ?? []).length} {(bots ?? []).length === 1 ? "bot" : "bots"}
                </span>
              </div>
              {(() => {
                const availableBots = bots ?? [];
                const focusedBots = selectedBotPrincipalId
                  ? availableBots.filter(
                      (bot) =>
                        bot.principal_id === selectedBotPrincipalId ||
                        bot.bot_id === selectedBotPrincipalId,
                    )
                  : availableBots;
                const displayBots = focusedBots.length ? availableBots : [];

                if (displayBots.length === 0) {
                  return (
                    <p className="tq-status-note">
                      {selectedBotPrincipalId
                        ? `Permissions unavailable for this bot.`
                        : "No bot details available for this room."}
                    </p>
                  );
                }

                return (
                  <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)", minWidth: 0 }}>
                    {displayBots.map((bot) => (
                      <BotCapabilityBadge
                        key={bot.bot_id + "-" + (selectedBotPrincipalId ?? "list")}
                        bot={bot}
                        characterId={botAvatarByPrincipalId?.[bot.principal_id]}
                        activeRuns={activeRuns}
                        busyRunIds={busyRunIds}
                        cancelConflictByRunId={cancelConflictByRunId}
                        defaultExpanded={selectedBotPrincipalId === bot.principal_id || selectedBotPrincipalId === bot.bot_id}
                        onCancelRun={onCancelRun}
                        onRefreshState={onRefreshRuntimeState}
                      />
                    ))}
                  </div>
                );
              })()}
            </section>
          ) : null}
        </div>
      ) : null}

      <div
        id={`${baseId}-panel-evidence`}
        role="tabpanel"
        aria-labelledby={`${baseId}-tab-evidence`}
        className="tq-rebrief"
        hidden={resolvedTab !== "evidence"}
      >
        {resolvedTab === "evidence" ? (
          <>
            {citedDocument ? (
              <section
                className="tq-inspector-section"
                aria-label="Cited document excerpt"
              >
                <div className="tq-inspector-section-head">
                  <h3 className="tq-inspector-section-title">Cited document</h3>
                  <span className="tq-meta-line">{citedDocument.citationId}</span>
                </div>
                <div
                  tabIndex={-1}
                  data-testid="inspector-cited-document"
                  data-citation-id={citedDocument.citationId}
                  data-citation-status={citedDocument.status}
                  className={
                    citedDocument.status === "unavailable"
                      ? "tq-cited-doc-card tq-cited-doc-unavailable"
                      : "tq-cited-doc-card"
                  }
                  role={citedDocument.status === "unavailable" ? "status" : undefined}
                >
                  {citedDocument.status === "loading" ? (
                    <p className="tq-status-note">Loading cited document excerpt…</p>
                  ) : citedDocument.status === "unavailable" ? (
                    <>
                      <strong>Source unavailable</strong>
                      <p className="tq-status-note">
                        {citedDocument.unavailableReason ??
                          "This cited document is no longer available in this room."}
                      </p>
                    </>
                  ) : (
                    <>
                      <div className="tq-inspector-section-head">
                        <strong>{citedDocument.filename ?? citedDocument.documentId}</strong>
                        {citedDocument.locatorLabel ? (
                          <span className="tq-meta-line">{citedDocument.locatorLabel}</span>
                        ) : null}
                      </div>
                      <p className="tq-status-note" style={{ color: "var(--nw-copy)" }}>
                        {citedDocument.excerptText}
                      </p>
                      <div className="tq-license-meta">
                        {citedDocument.scope ? (
                          <span className="tq-doc-badge">
                            {citedDocument.scope === "owner_private"
                              ? "Owner private"
                              : "Shared in room"}
                          </span>
                        ) : null}
                        {citedDocument.licenseClass ? (
                          <span
                            className="tq-license-badge"
                            data-license-class={citedDocument.licenseClass}
                          >
                            {citedDocument.licenseClass}
                          </span>
                        ) : null}
                      </div>
                      {(ledger?.entries ?? [])
                        .filter((entry) =>
                          entry.evidence_ids?.some(
                            (id) =>
                              id === citedDocument.citationId ||
                              id === citedDocument.documentId,
                          ),
                        )
                        .map((entry) => (
                          <div
                            key={entry.entry_id}
                            className="tq-alert-badge"
                            data-testid="inspector-cited-conflict-row"
                          >
                            {entry.tag}: {entry.text}
                          </div>
                        ))}
                    </>
                  )}
                </div>
              </section>
            ) : null}

            {missingEvidenceId && !evidenceById.has(missingEvidenceId) ? (
              <section
                className="tq-inspector-section"
                aria-label="Unavailable citation"
              >
                <div
                  tabIndex={-1}
                  role="status"
                  data-testid="inspector-missing-evidence"
                  data-evidence-id={missingEvidenceId}
                  className="tq-cited-doc-card tq-cited-doc-unavailable"
                >
                  <strong>Source unavailable</strong>
                  <p className="tq-status-note">
                    Evidence {missingEvidenceId} is unavailable, revoked, or outside your visible room history.
                  </p>
                </div>
              </section>
            ) : null}

            {/* Strictly render only supplied analytical claim links without inventing attribution (F21) */}
            <section className="tq-inspector-section" aria-label="Analytical claims linked to evidence">
              <div className="tq-inspector-section-head">
                <h3 className="tq-inspector-section-title">Analytical claims</h3>
                <span className="tq-meta-line">{claims.length} linked</span>
              </div>
              {claims.length === 0 ? (
                <p className="tq-status-note">
                  No sources are linked to individual claims in this selection.
                </p>
              ) : (
                <ul className="tq-inspector-list">
                  {claims.map((claim) => (
                    <li
                      key={claim.claim_id}
                      className="tq-claim-card"
                      data-claim-id={claim.claim_id}
                    >
                      <p className="tq-status-note" style={{ color: "var(--nw-ink)" }}>
                        {claim.statement}
                      </p>
                      {claim.author_display_name || claim.recorded_at ? (
                        <span className="tq-meta-line">
                          {claim.author_display_name ?? "Synthesis"}
                          {claim.recorded_at ? ` · ${formatUtcClock(claim.recorded_at)}` : ""}
                        </span>
                      ) : null}
                      <div className="tq-chip-row">
                        {claim.evidence_ids.map((evidenceId) => {
                          const matched = evidenceById.get(evidenceId);
                          return (
                            <button
                              key={evidenceId}
                              type="button"
                              className="tq-evidence-chip"
                              aria-pressed={effectiveHighlightedId === evidenceId}
                              onClick={() => onInspectEvidence(evidenceId)}
                            >
                              {matched
                                ? `${matched.source_name} · ${formatUtcClock(matched.observation_time, false)}`
                                : `Evidence ${evidenceId}`}
                            </button>
                          );
                        })}
                      </div>
                    </li>
                  ))}
                </ul>
              )}
            </section>

            <section className="tq-inspector-section" aria-label="Timestamped evidence records">
              <div className="tq-inspector-section-head">
                <h3 className="tq-inspector-section-title">Timestamped evidence</h3>
                <span className="tq-meta-line">{evidence.length} records</span>
              </div>
              {evidence.length === 0 ? (
                <p className="tq-status-note">No sources are available to you here.</p>
              ) : (
                <ul className="tq-inspector-list">
                  {evidence.map((item) => {
                    const isHighlighted = effectiveHighlightedId === item.evidence_id;
                    const isExpanded = expandedEvidenceIds.has(item.evidence_id);
                    return (
                      <li
                        key={item.evidence_id}
                        tabIndex={-1}
                        className={`tq-evidence-card${
                          isHighlighted ? " tq-evidence-card--highlighted" : ""
                        }`}
                        data-evidence-id={item.evidence_id}
                        data-highlighted={isHighlighted ? "true" : "false"}
                      >
                        <div className="tq-inspector-section-head">
                          <strong>{item.title}</strong>
                          <button
                            type="button"
                            className="tq-button"
                            aria-expanded={isExpanded}
                            onClick={() => onToggleEvidenceExpanded(item.evidence_id)}
                          >
                            {isExpanded ? "Hide provenance" : "Provenance"}
                          </button>
                        </div>
                        <p className="tq-status-note" style={{ color: "var(--nw-copy)" }}>
                          {item.excerpt}
                        </p>
                        <span className="tq-meta-line">
                          {item.source_name}, {item.source_kind}, observed{" "}
                          {formatUtcClock(item.observation_time)}
                        </span>
                        {item.license_class ||
                        item.attribution_text ||
                        item.redistribution_allowed !== undefined ? (
                          <div className="tq-license-meta">
                            {item.license_class ? (
                              <span
                                className="tq-license-badge"
                                data-license-class={item.license_class}
                              >
                                {item.license_class}
                              </span>
                            ) : null}
                            {item.redistribution_allowed !== undefined ? (
                              <span
                                className="tq-license-badge"
                                data-redistribution-allowed={String(item.redistribution_allowed)}
                              >
                                redistribution_allowed: {String(item.redistribution_allowed)}
                              </span>
                            ) : null}
                            {item.attribution_text ? (
                              <span className="tq-license-attribution">
                                {item.attribution_text}
                              </span>
                            ) : null}
                          </div>
                        ) : null}
                        {item.conflict_group_id ? (
                          <span className="tq-alert-badge">
                            Cross-provider conflict group: {item.conflict_group_id}
                          </span>
                        ) : null}
                        {item.redaction_reason ? (
                          <span className="tq-alert-badge tq-alert-badge--warn">
                            Redacted: {item.redaction_reason}
                          </span>
                        ) : null}
                        {isExpanded ? (
                          <dl className="tq-detail-dl">
                            <div className="tq-detail-row">
                              <dt>Evidence ID</dt>
                              <dd>{item.evidence_id}</dd>
                            </div>
                            <div className="tq-detail-row">
                              <dt>Locator</dt>
                              <dd>{item.locator}</dd>
                            </div>
                            <div className="tq-detail-row">
                              <dt>Observed</dt>
                              <dd>{item.observation_time}</dd>
                            </div>
                            <div className="tq-detail-row">
                              <dt>Retrieved</dt>
                              <dd>{item.retrieved_at}</dd>
                            </div>
                            {item.visibility ? (
                              <div className="tq-detail-row">
                                <dt>Visibility</dt>
                                <dd>{item.visibility}</dd>
                              </div>
                            ) : null}
                            {item.license_class ? (
                              <div className="tq-detail-row">
                                <dt>License class</dt>
                                <dd>{item.license_class}</dd>
                              </div>
                            ) : null}
                            {item.redistribution_allowed !== undefined ? (
                              <div className="tq-detail-row">
                                <dt>Redistribution allowed</dt>
                                <dd>{String(item.redistribution_allowed)}</dd>
                              </div>
                            ) : null}
                            {item.attribution_text ? (
                              <div className="tq-detail-row">
                                <dt>Attribution</dt>
                                <dd>{item.attribution_text}</dd>
                              </div>
                            ) : null}
                          </dl>
                        ) : null}
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>
          </>
        ) : null}
      </div>

      <div
        id={`${baseId}-panel-receipts`}
        role="tabpanel"
        aria-labelledby={`${baseId}-tab-receipts`}
        className="tq-rebrief"
        hidden={resolvedTab !== "receipts"}
      >
        {resolvedTab === "receipts" ? (
          <section
            className="tq-inspector-section"
            aria-label="Sanitized activity receipts"
            data-testid="inspector-receipts-panel"
          >
            <div className="tq-inspector-section-head">
              <h3 className="tq-inspector-section-title">Sanitized activity receipts</h3>
              <span className="tq-meta-line">{toolReceipts.length} receipts</span>
            </div>
            {toolReceipts.length === 0 ? (
              <p className="tq-status-note">No tool receipts to show.</p>
            ) : (
              <ul className="tq-inspector-list">
                {toolReceipts.map((receipt) => {
                  const isExpanded = expandedReceiptIds.has(receipt.tool_call_id);
                  return (
                    <li
                      key={receipt.tool_call_id}
                      className="tq-receipt-card"
                      data-receipt-id={receipt.tool_call_id}
                      data-receipt-status={receipt.status}
                    >
                      <div className="tq-inspector-section-head">
                        <strong>
                          {receipt.tool_id}@{receipt.tool_version}
                        </strong>
                        <span className="tq-pin-scope-badge">{receipt.status}</span>
                      </div>
                      <p className="tq-status-note" style={{ color: "var(--nw-ink)" }}>
                        Input: {receipt.safe_input_summary}
                      </p>
                      {receipt.outcome_summary ? (
                        <p className="tq-status-note">Outcome: {receipt.outcome_summary}</p>
                      ) : null}
                      <span className="tq-meta-line">
                        Bot {receipt.bot_id} v{receipt.bot_version}, {receipt.execution_mode},{" "}
                        {receipt.cost.duration_ms} ms, {receipt.cost.tokens_used} tokens
                      </span>
                      {receipt.post_revocation_redacted ? (
                        <span className="tq-alert-badge tq-alert-badge--warn">
                          Details redacted after evidence revocation
                        </span>
                      ) : null}
                      {receipt.warnings.length > 0 ? (
                        <p className="tq-meta-line">Warnings: {receipt.warnings.join(" · ")}</p>
                      ) : null}
                      <div className="tq-chip-row">
                        <button
                          type="button"
                          className="tq-button"
                          aria-expanded={isExpanded}
                          onClick={() => onToggleReceiptExpanded(receipt.tool_call_id)}
                        >
                          {isExpanded ? "Hide receipt metadata" : "Receipt metadata"}
                        </button>
                        {receipt.evidence_ids.map((evidenceId) => (
                          <button
                            key={evidenceId}
                            type="button"
                            className="tq-evidence-chip"
                            onClick={() => onInspectEvidence(evidenceId)}
                          >
                            Evidence {evidenceId}
                          </button>
                        ))}
                      </div>
                      {isExpanded ? (
                        <dl className="tq-detail-dl">
                          <div className="tq-detail-row">
                            <dt>Receipt ID</dt>
                            <dd>{receipt.tool_call_id}</dd>
                          </div>
                          <div className="tq-detail-row">
                            <dt>Args digest</dt>
                            <dd>{receipt.canonical_args_digest}</dd>
                          </div>
                          <div className="tq-detail-row">
                            <dt>Isolation</dt>
                            <dd>
                              {receipt.isolation.backend} · egress: {receipt.isolation.network_egress} ·
                              read-only rootfs
                              {receipt.isolation.limit_exceeded
                                ? ` · limit exceeded: ${receipt.isolation.limit_exceeded}`
                                : ""}
                            </dd>
                          </div>
                          {receipt.approval_status ? (
                            <div className="tq-detail-row">
                              <dt>Approval</dt>
                              <dd>{receipt.approval_status}</dd>
                            </div>
                          ) : null}
                          <div className="tq-detail-row">
                            <dt>Requested</dt>
                            <dd>{formatUtcClock(receipt.requested_at)}</dd>
                          </div>
                          {receipt.completed_at ? (
                            <div className="tq-detail-row">
                              <dt>Completed</dt>
                              <dd>{formatUtcClock(receipt.completed_at)}</dd>
                            </div>
                          ) : null}
                        </dl>
                      ) : null}
                    </li>
                  );
                })}
              </ul>
            )}
          </section>
        ) : null}
      </div>

      {/* Keep RebriefComparison and RoomSearchPinsPanel mounted inside hidden tabpanels to preserve retry/pagination state across tab switches (F19, F31) */}
      {rebriefProps ? (
        <div
          id={`${baseId}-panel-rebrief`}
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-rebrief`}
          hidden={resolvedTab !== "rebrief"}
        >
          <RebriefComparison {...rebriefProps} onSelectEvidence={onInspectRebriefEvidence} />
        </div>
      ) : null}

      {searchPinsProps ? (
        <div
          id={`${baseId}-panel-search`}
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-search`}
          hidden={resolvedTab !== "search"}
        >
          <RoomSearchPinsPanel {...searchPinsProps} />
        </div>
      ) : null}

      {catalystsProps ? (
        <div
          id={`${baseId}-panel-catalysts`}
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-catalysts`}
          hidden={resolvedTab !== "catalysts"}
        >
          {resolvedTab === "catalysts" ? <CatalystsPanel {...catalystsProps} /> : null}
        </div>
      ) : null}

      {thesisJournalProps ? (
        <div
          id={`${baseId}-panel-theses`}
          role="tabpanel"
          aria-labelledby={`${baseId}-tab-theses`}
          hidden={resolvedTab !== "theses"}
        >
          {resolvedTab === "theses" ? <ThesisJournalPanel {...thesisJournalProps} /> : null}
        </div>
      ) : null}
    </aside>
  );
}

export function RoomInspector(props: RoomInspectorProps) {
  const baseId = useId();
  const [uncontrolledTab, setUncontrolledTab] = useState<InspectorTab>("overview");
  const [internalHighlightedId, setInternalHighlightedId] = useState<string | null>(
    props.highlightedEvidenceId ?? null,
  );
  const [expandedEvidenceIds, setExpandedEvidenceIds] = useState<ReadonlySet<string>>(
    () => new Set(props.highlightedEvidenceId ? [props.highlightedEvidenceId] : []),
  );
  const [expandedReceiptIds, setExpandedReceiptIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const rootRef = useRef<HTMLElement | null>(null);
  const tabListRef = useRef<HTMLElement | null>(null);
  const pendingFocusEvidenceIdRef = useRef<string | null>(null);
  const lastCitationFocusReqRef = useRef<number>(0);

  const handleRootElement = (element: HTMLElement | null) => {
    rootRef.current = element;
  };

  const handleTabListElement = (element: HTMLElement | null) => {
    tabListRef.current = element;
  };

  // Sync controlled highlight including explicit null clearing (F07).
  useEffect(() => {
    if (props.highlightedEvidenceId === undefined) {
      return;
    }
    setInternalHighlightedId(props.highlightedEvidenceId);
    if (props.highlightedEvidenceId !== null) {
      const targetId = props.highlightedEvidenceId;
      setExpandedEvidenceIds((prev) => {
        if (prev.has(targetId)) {
          return prev;
        }
        const next = new Set(prev);
        next.add(targetId);
        return next;
      });
    }
  }, [props.highlightedEvidenceId]);

  // Transfer focus to the target evidence card only after explicit user evidence navigation (F05).
  useLayoutEffect(() => {
    const root = rootRef.current;
    if (!root) {
      return;
    }
    const citationReqId = props.citationFocusRequestId ?? 0;
    if (citationReqId > 0 && citationReqId !== lastCitationFocusReqRef.current) {
      const citedEl = root.querySelector<HTMLElement>('[data-testid="inspector-cited-document"]');
      if (citedEl) {
        lastCitationFocusReqRef.current = citationReqId;
        citedEl.scrollIntoView?.({ block: "nearest" });
        citedEl.focus();
        return;
      }
      const missingEl = root.querySelector<HTMLElement>('[data-testid="inspector-missing-evidence"]');
      if (missingEl) {
        lastCitationFocusReqRef.current = citationReqId;
        missingEl.scrollIntoView?.({ block: "nearest" });
        missingEl.focus();
        return;
      }
      const hiId = props.highlightedEvidenceId;
      if (hiId) {
        const card = Array.from(
          root.querySelectorAll<HTMLElement>("li[data-evidence-id]"),
        ).find((el) => el.dataset.evidenceId === hiId);
        if (card) {
          lastCitationFocusReqRef.current = citationReqId;
          card.scrollIntoView?.({ block: "nearest" });
          card.focus();
          return;
        }
      }
    }
    const targetId = pendingFocusEvidenceIdRef.current;
    if (!targetId) {
      return;
    }
    const evidenceCard = Array.from(
      root.querySelectorAll<HTMLElement>("li[data-evidence-id]"),
    ).find((el) => el.dataset.evidenceId === targetId);
    if (evidenceCard) {
      pendingFocusEvidenceIdRef.current = null;
      evidenceCard.scrollIntoView?.({ block: "nearest" });
      evidenceCard.focus();
      return;
    }
    const evidenceTab = tabListRef.current?.querySelector<HTMLButtonElement>(
      'button[data-inspector-tab="evidence"]',
    );
    if (evidenceTab) {
      pendingFocusEvidenceIdRef.current = null;
      evidenceTab.focus();
    }
  });

  const handleChooseTab = (tab: InspectorTab) => {
    if (props.onSelectTab) {
      props.onSelectTab(tab);
    } else {
      setUncontrolledTab(tab);
    }
  };

  const handleTabKeyDown =
    (
      tabs: readonly InspectorTabOption[],
      resolvedTab: InspectorTab,
    ): KeyboardEventHandler<HTMLButtonElement> =>
    (event: KeyboardEvent<HTMLButtonElement>) => {
      const currentIndex = tabs.findIndex((tab) => tab.id === resolvedTab);
      if (currentIndex === -1) {
        return;
      }
      let nextIndex: number | null = null;
      if (event.key === "ArrowRight" || event.key === "ArrowDown") {
        nextIndex = (currentIndex + 1) % tabs.length;
      } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
        nextIndex = (currentIndex - 1 + tabs.length) % tabs.length;
      } else if (event.key === "Home") {
        nextIndex = 0;
      } else if (event.key === "End") {
        nextIndex = tabs.length - 1;
      }
      if (nextIndex !== null) {
        event.preventDefault();
        const targetTab = tabs[nextIndex];
        if (targetTab) {
          handleChooseTab(targetTab.id);
          const button = tabListRef.current?.querySelector<HTMLButtonElement>(
            `button[data-inspector-tab="${targetTab.id}"]`,
          );
          button?.focus();
        }
      }
    };

  const handleInspectEvidence = (evidenceId: string) => {
    pendingFocusEvidenceIdRef.current = evidenceId;
    setInternalHighlightedId(evidenceId);
    setExpandedEvidenceIds((prev) => {
      const next = new Set(prev);
      next.add(evidenceId);
      return next;
    });
    handleChooseTab("evidence");
    props.onSelectEvidence?.(evidenceId);
  };

  // Compose nested re-brief evidence callback with inspector navigation (F24).
  const handleInspectRebriefEvidence = (evidenceId: string) => {
    const nested = props.rebriefProps?.onSelectEvidence;
    if (nested && nested !== props.onSelectEvidence) {
      nested(evidenceId);
    }
    handleInspectEvidence(evidenceId);
  };

  const toggleEvidenceExpanded = (evidenceId: string) => {
    setExpandedEvidenceIds((prev) => {
      const next = new Set(prev);
      if (next.has(evidenceId)) {
        next.delete(evidenceId);
      } else {
        next.add(evidenceId);
      }
      return next;
    });
  };

  const toggleReceiptExpanded = (toolCallId: string) => {
    setExpandedReceiptIds((prev) => {
      const next = new Set(prev);
      if (next.has(toolCallId)) {
        next.delete(toolCallId);
      } else {
        next.add(toolCallId);
      }
      return next;
    });
  };

  return (
    <RoomInspectorView
      {...props}
      baseId={baseId}
      uncontrolledTab={uncontrolledTab}
      internalHighlightedId={internalHighlightedId}
      expandedEvidenceIds={expandedEvidenceIds}
      expandedReceiptIds={expandedReceiptIds}
      onRootElement={handleRootElement}
      onTabListElement={handleTabListElement}
      onChooseTab={handleChooseTab}
      onTabKeyDown={handleTabKeyDown}
      onInspectEvidence={handleInspectEvidence}
      onInspectRebriefEvidence={handleInspectRebriefEvidence}
      onToggleEvidenceExpanded={toggleEvidenceExpanded}
      onToggleReceiptExpanded={toggleReceiptExpanded}
    />
  );
}
