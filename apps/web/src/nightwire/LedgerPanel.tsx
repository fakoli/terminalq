import { AlertIcon, CheckIcon, ChevronIcon } from "../components/Icons";
import { useEffect, useState } from "react";

import type { components } from "../api/schema";
import type { WireProblem } from "./mentions";

const PANEL_TITLE = "Sources";

export type LedgerProblemView = WireProblem;

export interface ProvenanceLedgerEntryView {
  readonly entry_id: string;
  readonly tag: string;
  readonly text: string;
  readonly status: "ok" | "flag" | "warn";
  readonly recorded_at?: string;
  readonly evidence_ids?: readonly string[];
}

export interface LegacyLedgerEntryView {
  readonly entry_id: string;
  readonly recorded_at: string;
  readonly label: string;
  readonly detail: string;
  readonly status_label: string;
  readonly amount: number;
  readonly amount_display: string;
}

export interface LedgerArtifactView {
  readonly artifact_id: string;
  readonly room_id: string;
  readonly kind: "ledger";
  readonly revision: number;
  readonly created_at: string;
  readonly entries: readonly LegacyLedgerEntryView[];
  readonly status: "current" | "superseded";
  readonly source_count?: number;
  readonly conflict_count?: number;
  readonly provenance_entries?: readonly ProvenanceLedgerEntryView[];
  readonly note?: string;
}

// Compile-time schema alignment checks against generated OpenAPI types.
type AssertAssignable<Source, Target> = Source extends Target ? true : never;
export type LedgerSchemaContractChecks = readonly [
  AssertAssignable<components["schemas"]["LedgerArtifact"], LedgerArtifactView>,
  AssertAssignable<components["schemas"]["ProvenanceLedgerEntry"], ProvenanceLedgerEntryView>,
  AssertAssignable<components["schemas"]["Problem"], WireProblem>,
];

export interface LedgerPanelProps {
  /** Authoritative LedgerArtifact from the server (null while convening, loading, or failed). */
  readonly ledger: LedgerArtifactView | null;
  /** True while the desk is convening and the thread ledger has not arrived yet. */
  readonly isPending?: boolean;
  /** True during first-paint skeleton loading when `ledger === null`. */
  readonly isLoading?: boolean;
  /** Optional RFC 9457 Problem rendered when the ledger failed to load. */
  readonly error?: WireProblem | null;
  /** Optional retry callback shown when `ledger === null` and `error` is present. */
  readonly onRetry?: () => void;
  /** Optional prefix scoping list and heading IDs. */
  readonly idPrefix?: string;
}

export interface LedgerPanelViewProps {
  readonly ledger: LedgerArtifactView | null;
  readonly isPending: boolean;
  readonly isLoading: boolean;
  readonly error: WireProblem | null;
  readonly expanded: boolean;
  readonly headingId: string;
  readonly listId: string;
  readonly onToggleExpanded: () => void;
  readonly onRetry?: () => void;
}

const DEFAULT_COLLAPSED_ROWS = 3;

/** Format `{source_count} sources · {conflict_count} conflict(s)` with exact pluralization. */
export function formatLedgerHeaderCounts(
  sourceCount: number,
  conflictCount: number,
): string {
  const sourceWord = sourceCount === 1 ? "source" : "sources";
  const conflictWord = conflictCount === 1 ? "conflict" : "conflicts";
  return `${sourceCount} ${sourceWord} · ${conflictCount} ${conflictWord}`;
}

/**
 * Guarantee conflict-first visibility: if every `status === "flag"` entry is
 * already within the first 3 rows, preserve exact server order; otherwise
 * promote `flag` entries to the front while preserving relative order.
 */
export function orderLedgerConflictFirst(
  entries: readonly ProvenanceLedgerEntryView[],
): readonly ProvenanceLedgerEntryView[] {
  const hasFlagOutsideTopThree = entries.some(
    (entry, index) => index >= DEFAULT_COLLAPSED_ROWS && entry.status === "flag",
  );
  if (!hasFlagOutsideTopThree) {
    return entries;
  }
  const flagged: ProvenanceLedgerEntryView[] = [];
  const rest: ProvenanceLedgerEntryView[] = [];
  for (const entry of entries) {
    if (entry.status === "flag") {
      flagged.push(entry);
    } else {
      rest.push(entry);
    }
  }
  return [...flagged, ...rest];
}

function resolveTagClass(status: ProvenanceLedgerEntryView["status"]): string {
  if (status === "flag") {
    return "nightwire-ledger-tag is-flag";
  }
  if (status === "warn") {
    return "nightwire-ledger-tag is-warn";
  }
  return "nightwire-ledger-tag is-ok";
}

function resolveStatusAnnouncement(status: ProvenanceLedgerEntryView["status"]): string {
  if (status === "flag") {
    return "conflict";
  }
  if (status === "warn") {
    return "warning";
  }
  return "verified";
}

export function LedgerPanelView({
  ledger,
  isPending,
  isLoading,
  error,
  expanded,
  headingId,
  listId,
  onToggleExpanded,
  onRetry,
}: LedgerPanelViewProps) {
  if (!ledger) {
    return (
      <section
        className="nightwire-panel nightwire-panel-ledger"
        aria-label={PANEL_TITLE}
        aria-busy={isLoading || isPending || undefined}
      >
        <div className="nightwire-panel-head">
          <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
            {PANEL_TITLE}
          </h2>
        </div>
        {isPending ? (
          <p className="nightwire-panel-empty">Waiting for sources…</p>
        ) : isLoading ? (
          <div className="nightwire-side-skeleton" aria-hidden="true">
            <div className="nightwire-side-skeleton-bar nightwire-side-skeleton-bar-wide" />
            <div className="nightwire-side-skeleton-bar nightwire-side-skeleton-bar-mid" />
          </div>
        ) : error ? (
          <div className="nightwire-side-problem" role="status">
            <span className="nightwire-side-problem-title">
              {error.title || "Ledger unavailable"}
            </span>
            <span className="nightwire-side-problem-detail">{error.detail}</span>
            {onRetry ? (
              <div>
                <button type="button" className="nightwire-side-retry" onClick={onRetry}>
                  Retry
                </button>
              </div>
            ) : null}
          </div>
        ) : (
          <p className="nightwire-panel-empty">No sources recorded.</p>
        )}
      </section>
    );
  }

  const orderedEntries = orderLedgerConflictFirst(ledger.provenance_entries ?? []);
  const flagEntryCount = orderedEntries.filter((entry) => entry.status === "flag").length;
  const collapsedRowCount = Math.max(DEFAULT_COLLAPSED_ROWS, flagEntryCount);
  const hasExtraRows = orderedEntries.length > collapsedRowCount;
  const visibleEntries = expanded ? orderedEntries : orderedEntries.slice(0, collapsedRowCount);

  const hasCounts =
    typeof ledger.source_count === "number" && typeof ledger.conflict_count === "number";
  const countsLabel = hasCounts
    ? formatLedgerHeaderCounts(ledger.source_count!, ledger.conflict_count!)
    : null;
  const noteText = ledger.note && ledger.note.trim().length > 0 ? ledger.note : null;

  return (
    <section
      className="nightwire-panel nightwire-panel-ledger"
      aria-label={PANEL_TITLE}
      data-ledger-id={ledger.artifact_id}
      data-ledger-revision={ledger.revision}
    >
      <div className="nightwire-panel-head">
        <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
          {PANEL_TITLE}
        </h2>
        {countsLabel ? (
          <span className="nightwire-micro nightwire-panel-meta">{countsLabel}</span>
        ) : null}
      </div>

      {orderedEntries.length === 0 ? (
        <p className="nightwire-panel-empty">No sources recorded.</p>
      ) : (
        <ul id={listId} className="nightwire-ledger-list">
          {visibleEntries.map((entry) => (
            <li
              key={entry.entry_id}
              className="nightwire-ledger-row"
              data-entry-id={entry.entry_id}
              data-status={entry.status}
            >
              <span className={resolveTagClass(entry.status)}>
                {entry.status === "ok" ? <CheckIcon size={14} /> : <AlertIcon size={14} />}
                {entry.tag}
              </span>
              <span className="nightwire-ledger-text">
                <span className="nightwire-sr-only">
                  {resolveStatusAnnouncement(entry.status)}{" "}
                </span>
                <span>{entry.text}</span>
              </span>
            </li>
          ))}
        </ul>
      )}

      {hasExtraRows ? (
        <button
          type="button"
          className="nightwire-ledger-toggle"
          aria-expanded={expanded}
          aria-controls={listId}
          onClick={onToggleExpanded}
        >
          {expanded ? "Collapse ledger" : "Show full ledger"} <ChevronIcon direction={expanded ? "up" : "down"} />
        </button>
      ) : null}

      {noteText ? <p className="nightwire-synth-note">{noteText}</p> : null}
    </section>
  );
}

export function LedgerPanel({
  ledger,
  isPending = false,
  isLoading = false,
  error = null,
  onRetry,
  idPrefix = "nightwire",
}: LedgerPanelProps) {
  const headingId = `${idPrefix}-ledger-heading`;
  const listId = `${idPrefix}-ledger-list`;

  const [expanded, setExpanded] = useState(false);

  // Reset expansion state whenever a different ledger artifact (e.g. new thread) becomes active.
  const artifactKey = ledger?.artifact_id ?? null;
  useEffect(() => {
    setExpanded(false);
  }, [artifactKey]);

  const handleToggleExpanded = () => {
    setExpanded((previous) => !previous);
  };

  return (
    <LedgerPanelView
      ledger={ledger}
      isPending={isPending}
      isLoading={isLoading}
      error={error}
      expanded={expanded}
      headingId={headingId}
      listId={listId}
      onToggleExpanded={handleToggleExpanded}
      onRetry={onRetry}
    />
  );
}
