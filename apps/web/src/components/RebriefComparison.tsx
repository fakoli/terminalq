import { useEffect, useId, useRef, useState } from "react";

import type { components } from "../api/schema";

export type RebriefDeltaFieldKey =
  | "mandate"
  | "stance"
  | "move"
  | "window"
  | "cap_breach"
  | "dissent";

export interface RebriefDeltaRow {
  readonly field_key: RebriefDeltaFieldKey;
  readonly field_label: string;
  readonly previous_value: string;
  readonly current_value: string;
  readonly changed: boolean;
  readonly delta_badge?: string | null;
}

export interface RebriefComparisonSummary {
  readonly comparison_id: string;
  readonly room_id: string;
  readonly previous_briefing_artifact_id: string;
  readonly current_briefing_artifact_id: string;
  readonly previous_version: number;
  readonly current_version: number;
  readonly mandate_artifact_id: string;
  readonly rows: readonly RebriefDeltaRow[];
  readonly created_at: string;
}

type AssertRebriefAssignable<Source, Target> = Source extends Target ? true : never;
export type RebriefSchemaContractChecks = readonly [
  AssertRebriefAssignable<components["schemas"]["RebriefDeltaRow"], RebriefDeltaRow>,
  AssertRebriefAssignable<
    components["schemas"]["RebriefComparisonSummary"],
    RebriefComparisonSummary
  >,
];

export interface RebriefDeltaTableProps {
  /** Authoritative server-computed row-aligned delta summary (zero client-side math). */
  readonly summary: RebriefComparisonSummary;
  /** Optional accessible caption/label override for the delta table. */
  readonly ariaLabel?: string;
}

/**
 * Renders a server-computed `RebriefComparisonSummary` (`v(N-1) -> vN`) as a
 * crisp tabular-nums comparison table with `delta_badge` pills for changed rows.
 * Performs zero client-side domain arithmetic.
 */
export function RebriefDeltaTable({ summary, ariaLabel }: RebriefDeltaTableProps) {
  const tableLabel =
    ariaLabel ??
    `Mandate re-brief delta v${summary.previous_version} to v${summary.current_version}`;

  return (
    <div
      className="nightwire-rebrief-delta-wrap"
      data-rebrief-comparison-id={summary.comparison_id}
      data-previous-version={summary.previous_version}
      data-current-version={summary.current_version}
    >
      <table
        className="nightwire-delta-table delta-table"
        aria-label={tableLabel}
        style={{ fontVariantNumeric: "tabular-nums" }}
      >
        <thead>
          <tr>
            <th scope="col">Field</th>
            <th scope="col">v{summary.previous_version} (Preserved)</th>
            <th scope="col">v{summary.current_version} (Re-briefed)</th>
            <th scope="col" aria-label="Delta">
              Δ
            </th>
          </tr>
        </thead>
        <tbody>
          {summary.rows.map((row) => {
            const badgeText =
              row.delta_badge && row.delta_badge.trim().length > 0
                ? row.delta_badge.trim()
                : row.changed
                  ? "CHG"
                  : null;
            return (
              <tr
                key={row.field_key}
                className={row.changed ? "is-changed" : "is-unchanged"}
                data-delta-field={row.field_key}
                data-delta-changed={row.changed ? "true" : "false"}
              >
                <th scope="row" className="nightwire-delta-key delta-key">
                  {row.field_label}
                </th>
                <td className={row.changed ? "nightwire-delta-old delta-old" : "nightwire-delta-new delta-new"}>
                  {row.previous_value}
                </td>
                <td
                  className={
                    row.changed
                      ? "nightwire-delta-new delta-new is-amber"
                      : "nightwire-delta-new delta-new"
                  }
                >
                  {row.current_value}
                </td>
                <td className="nightwire-delta-badge-cell">
                  {badgeText ? (
                    <span
                      className="nightwire-delta-flag delta-flag"
                      data-delta-badge={badgeText}
                    >
                      {badgeText}
                    </span>
                  ) : (
                    <span className="nightwire-delta-unchanged" aria-label="Unchanged">
                      —
                    </span>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

export interface RebriefMandateVersion {
  readonly artifact_id: string;
  readonly version: number;
  readonly revision: number;
  readonly status: "current" | "superseded";
  readonly risk_band: string;
  readonly horizon?: string | null;
  readonly coverage?: string | null;
  readonly summary: string;
  readonly supersedes_artifact_id?: string | null;
  readonly linked_briefing_artifact_id?: string | null;
  readonly changed_fields: readonly string[];
  readonly created_at: string;
}

export interface RebriefDissentRecord {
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

export interface RebriefVerdictRecord {
  readonly artifact_id: string;
  readonly verdict: string;
  readonly verdict_code: string;
  readonly confidence_label: string;
  readonly stance_label?: string;
  readonly move_summary?: string;
  readonly window_label?: string;
  readonly foot_note?: string;
  readonly dissent: readonly RebriefDissentRecord[];
}

export interface RebriefMissingVoiceRecord {
  readonly principal_id: string;
  readonly display_name: string;
  readonly reason: string;
  readonly detail: string;
}

export interface RebriefSynthesisSnapshot {
  readonly artifact_id: string;
  readonly version: number;
  readonly status: "current" | "superseded";
  readonly title: string;
  readonly lede: string;
  readonly created_at: string;
  readonly mandate_artifact_id?: string | null;
  readonly supersedes?: string | null;
  readonly contribution_ids: readonly string[];
  readonly evidence_ids: readonly string[];
  readonly verdict?: RebriefVerdictRecord | null;
  readonly missing_voices?: readonly RebriefMissingVoiceRecord[];
}

export interface RebriefActionRequest {
  readonly sourceBriefingArtifactId: string;
  readonly mandateArtifactId: string;
  readonly expectedRevision?: number;
  readonly idempotencyKey: string;
}

export interface RebriefPairComparisonSummary {
  readonly originalArtifactId: string;
  readonly revisedArtifactId: string;
  readonly changedInputs?: readonly string[];
  readonly conclusionStatus?: "changed" | "unchanged" | null;
}

export interface RebriefArtifactFocusRequest {
  readonly artifactId: string;
  readonly requestId: number;
}

export interface RebriefPendingRetryKey {
  readonly signature: string;
  readonly key: string;
}

export interface RebriefComparisonProps {
  readonly mandateVersions: readonly RebriefMandateVersion[];
  readonly syntheses: readonly RebriefSynthesisSnapshot[];
  /** Server-computed row-aligned v(N-1) -> vN comparison table (zero client-side math). */
  readonly deltaSummary?: RebriefComparisonSummary | null;
  readonly roomRevision?: number;
  readonly roomReadOnly?: boolean;
  readonly canTriggerRebrief?: boolean;
  readonly rebriefPending?: boolean;
  readonly rebriefError?: string | null;
  readonly comparisonSummary?: RebriefPairComparisonSummary | null;
  readonly focusedArtifactRequest?: RebriefArtifactFocusRequest | null;
  readonly onConsumeFocusedArtifactRequest?: (requestId: number) => void;
  readonly pendingRetryKey?: RebriefPendingRetryKey | null;
  readonly onPendingRetryKeyChange?: (
    entry: RebriefPendingRetryKey | null,
    clearedKey?: string,
  ) => void;
  readonly onTriggerRebrief?: (request: RebriefActionRequest) => Promise<void> | void;
  readonly onSelectEvidence?: (evidenceId: string) => void;
  readonly onSelectMandateVersion?: (artifactId: string) => void;
}

export interface RebriefComparisonViewProps extends RebriefComparisonProps {
  readonly originalSelectId: string;
  readonly revisedSelectId: string;
  readonly selectedOriginalId: string | null;
  readonly selectedRevisedId: string | null;
  readonly localPending: boolean;
  readonly localError: string | null;
  readonly onSelectOriginalId: (artifactId: string) => void;
  readonly onSelectRevisedId: (artifactId: string) => void;
  readonly onRequestRebrief: (
    sourceBriefingArtifactId: string,
    mandateArtifactId: string,
  ) => void;
}

interface MandateFieldDiff {
  readonly field: string;
  readonly label: string;
  readonly before: string;
  readonly after: string;
}

// Module-scoped monotonic nonce prevents idempotency key collisions across remounts (F19).
let globalRebriefNonce = 0;

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcTimestamp(iso: string | null | undefined): string {
  if (!iso) {
    return "— UTC";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "— UTC";
  }
  const date = new Date(parsed);
  return `${date.getUTCFullYear()}-${pad2(date.getUTCMonth() + 1)}-${pad2(date.getUTCDate())} ${pad2(date.getUTCHours())}:${pad2(date.getUTCMinutes())} UTC`;
}

function stableShortDigest(input: string): string {
  let h1 = 0x811c9dc5;
  let h2 = 0x01000193;
  for (let idx = 0; idx < input.length; idx += 1) {
    const ch = input.charCodeAt(idx);
    h1 ^= ch;
    h1 = Math.imul(h1, 0x01000193) >>> 0;
    h2 ^= ch + idx;
    h2 = Math.imul(h2, 0x85ebca6b) >>> 0;
  }
  return `${h1.toString(16).padStart(8, "0")}${h2.toString(16).padStart(8, "0")}`;
}

function nextBoundedIdempotencyKey(signature: string): string {
  globalRebriefNonce += 1;
  const epochToken = Date.now().toString(36);
  return `idem_rb_${epochToken}_${globalRebriefNonce}_${stableShortDigest(signature)}`;
}

function resolveFocusedSynthesisId(
  focusedArtifactId: string | null | undefined,
  mandateVersions: readonly RebriefMandateVersion[],
  syntheses: readonly RebriefSynthesisSnapshot[],
): string | null {
  if (!focusedArtifactId) {
    return null;
  }
  const direct = syntheses.find((item) => item.artifact_id === focusedArtifactId);
  if (direct) {
    return direct.artifact_id;
  }
  const matchedMandate = mandateVersions.find((m) => m.artifact_id === focusedArtifactId);
  if (matchedMandate?.linked_briefing_artifact_id) {
    const linked = syntheses.find(
      (item) => item.artifact_id === matchedMandate.linked_briefing_artifact_id,
    );
    if (linked) {
      return linked.artifact_id;
    }
  }
  const byMandateRef = syntheses.find((item) => item.mandate_artifact_id === focusedArtifactId);
  return byMandateRef?.artifact_id ?? null;
}

function computeFieldDiffs(
  original: RebriefMandateVersion | null,
  revised: RebriefMandateVersion | null,
): readonly MandateFieldDiff[] {
  if (!original || !revised || original.artifact_id === revised.artifact_id) {
    return [];
  }
  const diffs: MandateFieldDiff[] = [];
  if (original.risk_band !== revised.risk_band) {
    diffs.push({
      field: "risk_band",
      label: "Risk band",
      before: original.risk_band,
      after: revised.risk_band,
    });
  }
  const origHorizon = original.horizon ?? "—";
  const nextHorizon = revised.horizon ?? "—";
  if (origHorizon !== nextHorizon) {
    diffs.push({
      field: "horizon",
      label: "Horizon",
      before: origHorizon,
      after: nextHorizon,
    });
  }
  const origCoverage = original.coverage ?? "—";
  const nextCoverage = revised.coverage ?? "—";
  if (origCoverage !== nextCoverage) {
    diffs.push({
      field: "coverage",
      label: "Coverage",
      before: origCoverage,
      after: nextCoverage,
    });
  }
  if (diffs.length === 0 && original.summary !== revised.summary) {
    diffs.push({
      field: "summary",
      label: "Mandate summary",
      before: original.summary,
      after: revised.summary,
    });
  }
  return diffs;
}

function renderVerdictSummary(
  verdict: RebriefVerdictRecord | null | undefined,
  onSelectEvidence?: (evidenceId: string) => void,
) {
  if (!verdict) {
    return <p className="tq-status-note">No server-authored verdict attached to this version.</p>;
  }
  return (
    <div className="tq-verdict-box" data-verdict-artifact-id={verdict.artifact_id}>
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
      {verdict.foot_note ? <p className="tq-meta-line">{verdict.foot_note}</p> : null}

      {verdict.dissent.length > 0 ? (
        <ul className="tq-dissent-list" aria-label="Linked dissent">
          {verdict.dissent.map((entry) => (
            <li key={entry.dissent_id} className="tq-dissent-item">
              <div className="tq-dissent-head">
                <span className="tq-dissent-badge">DISSENT</span>
                <span className="tq-meta-line">{entry.label}</span>
                <strong>{entry.contributor.display_name}</strong>
              </div>
              <p className="tq-dissent-body">
                {entry.position} — {entry.rationale}
              </p>
              {entry.evidence_ids.length > 0 && onSelectEvidence ? (
                <div className="tq-chip-row">
                  {entry.evidence_ids.map((evidenceId) => (
                    <button
                      key={evidenceId}
                      type="button"
                      className="tq-evidence-chip"
                      onClick={() => onSelectEvidence(evidenceId)}
                    >
                      Evidence {evidenceId}
                    </button>
                  ))}
                </div>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

export function RebriefComparisonView({
  mandateVersions = [],
  syntheses = [],
  deltaSummary = null,
  roomReadOnly = false,
  canTriggerRebrief = true,
  rebriefPending = false,
  rebriefError = null,
  comparisonSummary = null,
  onTriggerRebrief,
  onSelectEvidence,
  onSelectMandateVersion,
  originalSelectId,
  revisedSelectId,
  selectedOriginalId,
  selectedRevisedId,
  localPending,
  localError,
  onSelectOriginalId,
  onSelectRevisedId,
  onRequestRebrief,
}: RebriefComparisonViewProps) {
  const sortedMandates = [...mandateVersions].sort(
    (a, b) => b.version - a.version || b.revision - a.revision,
  );
  const sortedSyntheses = [...syntheses].sort((a, b) => b.version - a.version);

  const mandateById = new Map<string, RebriefMandateVersion>();
  const mandateByBriefingId = new Map<string, RebriefMandateVersion>();
  for (const version of sortedMandates) {
    mandateById.set(version.artifact_id, version);
    if (version.linked_briefing_artifact_id) {
      mandateByBriefingId.set(version.linked_briefing_artifact_id, version);
    }
  }

  // Strictly require an explicit current mandate before allowing current-mandate re-brief (F16).
  const currentMandate =
    sortedMandates.find((version) => version.status === "current") ?? null;

  const defaultRevisedId =
    sortedSyntheses.find((item) => item.status === "current")?.artifact_id ??
    sortedSyntheses[0]?.artifact_id ??
    "";
  const defaultOriginalId =
    sortedSyntheses.find((item) => item.artifact_id !== defaultRevisedId)?.artifact_id ??
    defaultRevisedId;

  const originalSynthesis =
    sortedSyntheses.find((item) => item.artifact_id === (selectedOriginalId ?? defaultOriginalId)) ??
    sortedSyntheses.find((item) => item.artifact_id === defaultOriginalId) ??
    null;

  const revisedSynthesis =
    sortedSyntheses.find((item) => item.artifact_id === (selectedRevisedId ?? defaultRevisedId)) ??
    sortedSyntheses.find((item) => item.artifact_id === defaultRevisedId) ??
    null;

  // Strictly resolve mandate lineage by explicit ID or verified reverse link only (F15).
  const resolveVerifiedMandate = (
    synthesis: RebriefSynthesisSnapshot | null,
  ): RebriefMandateVersion | null => {
    if (!synthesis) {
      return null;
    }
    if (synthesis.mandate_artifact_id) {
      return mandateById.get(synthesis.mandate_artifact_id) ?? null;
    }
    return mandateByBriefingId.get(synthesis.artifact_id) ?? null;
  };

  const originalMandate = resolveVerifiedMandate(originalSynthesis);
  const revisedMandate = resolveVerifiedMandate(revisedSynthesis);

  const isComparingDistinctPair =
    originalSynthesis !== null &&
    revisedSynthesis !== null &&
    originalSynthesis.artifact_id !== revisedSynthesis.artifact_id;

  const matchedServerComparison =
    isComparingDistinctPair &&
    comparisonSummary &&
    comparisonSummary.originalArtifactId === originalSynthesis.artifact_id &&
    comparisonSummary.revisedArtifactId === revisedSynthesis.artifact_id
      ? comparisonSummary
      : null;

  const fieldDiffs = isComparingDistinctPair
    ? computeFieldDiffs(originalMandate, revisedMandate)
    : [];

  // Preserve ALL server-reported changed inputs for the selected pair without suppression (F17).
  const diffFieldKeys = new Set(fieldDiffs.map((diff) => diff.field));
  const extraServerChangedInputs: string[] = [];
  const seenExtra = new Set<string>();
  if (isComparingDistinctPair) {
    for (const input of matchedServerComparison?.changedInputs ?? []) {
      if (!diffFieldKeys.has(input) && !seenExtra.has(input)) {
        seenExtra.add(input);
        extraServerChangedInputs.push(input);
      }
    }
    if (
      revisedMandate &&
      originalMandate &&
      revisedMandate.artifact_id !== originalMandate.artifact_id &&
      revisedMandate.supersedes_artifact_id === originalMandate.artifact_id
    ) {
      for (const field of revisedMandate.changed_fields) {
        if (!diffFieldKeys.has(field) && !seenExtra.has(field)) {
          seenExtra.add(field);
          extraServerChangedInputs.push(field);
        }
      }
    }
  }

  const effectivePending = rebriefPending || localPending;
  const displayedError = rebriefError ?? localError;
  const canStartRebrief =
    Boolean(onTriggerRebrief) &&
    canTriggerRebrief &&
    !roomReadOnly &&
    !effectivePending &&
    originalSynthesis !== null &&
    currentMandate !== null;

  if (sortedMandates.length === 0 && sortedSyntheses.length === 0) {
    if (deltaSummary) {
      return (
        <section
          className="tq-rebrief nightwire-rebrief-bar rebrief-bar"
          aria-label={`Mandate re-brief comparison v${deltaSummary.previous_version} to v${deltaSummary.current_version}`}
          data-testid="rebrief-comparison"
        >
          <RebriefDeltaTable summary={deltaSummary} />
        </section>
      );
    }
    return (
      <section className="tq-inspector-section" aria-label="Versioned re-brief comparison">
        <h3 className="tq-inspector-section-title">Mandate versions &amp; re-briefs</h3>
        <p className="tq-status-note">No mandate versions or syntheses recorded in this room.</p>
      </section>
    );
  }

  return (
    <section
      className="tq-rebrief"
      aria-labelledby="rebrief-comparison-heading"
      data-testid="rebrief-comparison"
    >
      <div className="tq-inspector-section">
        <div className="tq-inspector-section-head">
          <h3 id="rebrief-comparison-heading" className="tq-inspector-section-title">
            Mandate versions &amp; non-destructive re-brief
          </h3>
          <span className="tq-meta-line">
            {sortedMandates.length} mandate {sortedMandates.length === 1 ? "version" : "versions"}
          </span>
        </div>

        <p className="tq-status-note">
          Effective mandate edits create immutable versions. Re-briefing starts a linked turn under
          the new mandate without rewriting prior mandate, evidence or verdict records.
        </p>

        {sortedMandates.length > 0 ? (
          <ul className="tq-inspector-list" aria-label="Immutable mandate versions">
            {sortedMandates.map((version) => (
              <li
                key={version.artifact_id}
                className="tq-claim-card"
                data-mandate-version={version.version}
                data-mandate-status={version.status}
                data-immutable-record="true"
              >
                <div className="tq-inspector-section-head">
                  <strong>
                    Mandate v{version.version} ·{" "}
                    {version.status === "current" ? "Current" : "Superseded (preserved)"}
                  </strong>
                  <span className="tq-meta-line">{formatUtcTimestamp(version.created_at)}</span>
                </div>
                <p className="tq-status-note">{version.summary}</p>
                {version.changed_fields.length > 0 ? (
                  <span className="tq-meta-line">
                    Changed inputs: {version.changed_fields.join(", ")}
                  </span>
                ) : null}
                {onSelectMandateVersion ? (
                  <div>
                    <button
                      type="button"
                      className="tq-button"
                      onClick={() => onSelectMandateVersion(version.artifact_id)}
                    >
                      Inspect v{version.version}
                    </button>
                  </div>
                ) : null}
              </li>
            ))}
          </ul>
        ) : null}

        {onTriggerRebrief && originalSynthesis ? (
          <div>
            {currentMandate ? (
              <button
                type="button"
                className="tq-button tq-button--primary"
                disabled={!canStartRebrief}
                aria-busy={effectivePending || undefined}
                onClick={() =>
                  onRequestRebrief(originalSynthesis.artifact_id, currentMandate.artifact_id)
                }
              >
                {effectivePending
                  ? "Starting linked re-brief…"
                  : `Re-brief v${originalSynthesis.version} under current mandate (v${currentMandate.version})`}
              </button>
            ) : (
              <p className="tq-status-note" data-testid="no-current-mandate-notice">
                No active current mandate version is available to start a new re-brief.
              </p>
            )}
            {roomReadOnly ? (
              <p className="tq-status-note">
                Room is read-only; historical versions remain inspectable but new re-briefs are disabled.
              </p>
            ) : null}
          </div>
        ) : null}

        {displayedError ? (
          <div className="tq-error-alert" role="alert">
            {displayedError}
          </div>
        ) : null}
      </div>

      {sortedSyntheses.length > 0 ? (
        <div className="tq-inspector-section">
          <div className="tq-inspector-section-head">
            <h4 className="tq-inspector-section-title">Side-by-side synthesis comparison</h4>
            {matchedServerComparison?.conclusionStatus === "changed" ? (
              <span className="tq-alert-badge tq-alert-badge--warn">Conclusion updated</span>
            ) : matchedServerComparison?.conclusionStatus === "unchanged" ? (
              <span className="tq-alert-badge tq-alert-badge--ok">Conclusion unchanged</span>
            ) : null}
          </div>

          {sortedSyntheses.length > 1 ? (
            <div className="tq-rebrief-controls">
              <div className="tq-field">
                <label htmlFor={originalSelectId}>Original synthesis</label>
                <select
                  id={originalSelectId}
                  className="tq-select"
                  value={originalSynthesis?.artifact_id ?? ""}
                  onChange={(event) => onSelectOriginalId(event.target.value)}
                >
                  {sortedSyntheses.map((item) => (
                    <option key={item.artifact_id} value={item.artifact_id}>
                      v{item.version} · {item.status} · {item.title}
                    </option>
                  ))}
                </select>
              </div>
              <div className="tq-field">
                <label htmlFor={revisedSelectId}>Re-briefed synthesis</label>
                <select
                  id={revisedSelectId}
                  className="tq-select"
                  value={revisedSynthesis?.artifact_id ?? ""}
                  onChange={(event) => onSelectRevisedId(event.target.value)}
                >
                  {sortedSyntheses.map((item) => (
                    <option key={item.artifact_id} value={item.artifact_id}>
                      v{item.version} · {item.status} · {item.title}
                    </option>
                  ))}
                </select>
              </div>
            </div>
          ) : null}

          {deltaSummary ? (
            <div className="nightwire-rebrief-bar rebrief-bar">
              <RebriefDeltaTable summary={deltaSummary} />
            </div>
          ) : null}

          {fieldDiffs.length > 0 || extraServerChangedInputs.length > 0 ? (
            <div aria-label="Changed mandate inputs">
              <span className="tq-verdict-label">Changed inputs</span>
              <ul className="tq-rebrief-diff-list">
                {fieldDiffs.map((diff) => (
                  <li
                    key={diff.field}
                    className="tq-rebrief-diff-item"
                    data-changed-field={diff.field}
                  >
                    <strong>{diff.label}:</strong> {diff.before} → {diff.after}
                  </li>
                ))}
                {extraServerChangedInputs.map((input) => (
                  <li
                    key={input}
                    className="tq-rebrief-diff-item"
                    data-changed-field={input}
                  >
                    <strong>Changed input:</strong> {input}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}

          <div className="tq-rebrief-columns">
            {originalSynthesis ? (
              <article
                className="tq-rebrief-column"
                aria-label={`Original synthesis v${originalSynthesis.version}`}
                data-comparison-side="original"
                data-briefing-artifact-id={originalSynthesis.artifact_id}
                data-immutable-record="true"
              >
                <div className="tq-inspector-section-head">
                  <strong>
                    Original · v{originalSynthesis.version} (
                    {originalSynthesis.status === "superseded" ? "Preserved" : "Current"})
                  </strong>
                  <span className="tq-meta-line">
                    {formatUtcTimestamp(originalSynthesis.created_at)}
                  </span>
                </div>
                {originalMandate ? (
                  <p className="tq-meta-line" data-original-mandate-id={originalMandate.artifact_id}>
                    Mandate v{originalMandate.version}: {originalMandate.summary}
                  </p>
                ) : (
                  <p className="tq-meta-line" data-mandate-lineage="unavailable">
                    Mandate lineage unavailable for this synthesis version.
                  </p>
                )}
                <h5 className="tq-synthesis-title">{originalSynthesis.title}</h5>
                <p className="tq-synthesis-lede">{originalSynthesis.lede}</p>
                {renderVerdictSummary(originalSynthesis.verdict, onSelectEvidence)}
                <div className="tq-chip-row" aria-label="Original evidence links">
                  {originalSynthesis.evidence_ids.map((evidenceId) => (
                    <button
                      key={evidenceId}
                      type="button"
                      className="tq-evidence-chip"
                      onClick={() => onSelectEvidence?.(evidenceId)}
                    >
                      Evidence {evidenceId}
                    </button>
                  ))}
                </div>
              </article>
            ) : null}

            {revisedSynthesis && revisedSynthesis.artifact_id !== originalSynthesis?.artifact_id ? (
              <article
                className="tq-rebrief-column tq-rebrief-column--current"
                aria-label={`Re-briefed synthesis v${revisedSynthesis.version}`}
                data-comparison-side="rebriefed"
                data-briefing-artifact-id={revisedSynthesis.artifact_id}
              >
                <div className="tq-inspector-section-head">
                  <strong>
                    Re-briefed · v{revisedSynthesis.version} (
                    {revisedSynthesis.status === "current" ? "Current" : "Superseded"})
                  </strong>
                  <span className="tq-meta-line">
                    {formatUtcTimestamp(revisedSynthesis.created_at)}
                  </span>
                </div>
                {revisedMandate ? (
                  <p className="tq-meta-line" data-rebrief-mandate-id={revisedMandate.artifact_id}>
                    Mandate v{revisedMandate.version}: {revisedMandate.summary}
                  </p>
                ) : (
                  <p className="tq-meta-line" data-mandate-lineage="unavailable">
                    Mandate lineage unavailable for this synthesis version.
                  </p>
                )}
                <h5 className="tq-synthesis-title">{revisedSynthesis.title}</h5>
                <p className="tq-synthesis-lede">{revisedSynthesis.lede}</p>
                {renderVerdictSummary(revisedSynthesis.verdict, onSelectEvidence)}
                <div className="tq-chip-row" aria-label="Re-briefed evidence links">
                  {revisedSynthesis.evidence_ids.map((evidenceId) => (
                    <button
                      key={evidenceId}
                      type="button"
                      className="tq-evidence-chip"
                      onClick={() => onSelectEvidence?.(evidenceId)}
                    >
                      Evidence {evidenceId}
                    </button>
                  ))}
                </div>
              </article>
            ) : null}
          </div>
        </div>
      ) : null}
    </section>
  );
}

export function RebriefComparison(props: RebriefComparisonProps) {
  const originalSelectId = useId();
  const revisedSelectId = useId();
  const pendingKeyRef = useRef<RebriefPendingRetryKey | null>(props.pendingRetryKey ?? null);
  const lastConsumedFocusRequestIdRef = useRef<number | null>(null);
  const inFlightRef = useRef(false);
  const [selectedOriginalId, setSelectedOriginalId] = useState<string | null>(null);
  const [selectedRevisedId, setSelectedRevisedId] = useState<string | null>(null);
  const [localPending, setLocalPending] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  // Sync lifted retry key from room/principal-scoped parent state when supplied (F19).
  useEffect(() => {
    if (props.pendingRetryKey !== undefined) {
      pendingKeyRef.current = props.pendingRetryKey;
    }
  }, [props.pendingRetryKey]);

  // Consume each explicit artifact jump request at most once so refreshes keep manual selections (F34, F35).
  useEffect(() => {
    const request = props.focusedArtifactRequest ?? null;
    if (!request || lastConsumedFocusRequestIdRef.current === request.requestId) {
      return;
    }
    const mandates = props.mandateVersions ?? [];
    const synthesisList = props.syntheses ?? [];
    const resolvedId = resolveFocusedSynthesisId(request.artifactId, mandates, synthesisList);
    if (!resolvedId) {
      return;
    }
    const matched = synthesisList.find((item) => item.artifact_id === resolvedId);
    if (!matched) {
      return;
    }
    lastConsumedFocusRequestIdRef.current = request.requestId;
    props.onConsumeFocusedArtifactRequest?.(request.requestId);
    if (matched.status === "current") {
      setSelectedRevisedId(matched.artifact_id);
    } else {
      setSelectedOriginalId(matched.artifact_id);
    }
  }, [props.focusedArtifactRequest, props.mandateVersions, props.syntheses]);

  const handleRequestRebrief = (
    sourceBriefingArtifactId: string,
    mandateArtifactId: string,
  ) => {
    if (!props.onTriggerRebrief || inFlightRef.current || props.rebriefPending) {
      return;
    }
    const signature = `${sourceBriefingArtifactId}|${mandateArtifactId}|${props.roomRevision ?? ""}`;
    const currentPending =
      props.pendingRetryKey !== undefined ? props.pendingRetryKey : pendingKeyRef.current;
    let idempotencyKey: string;
    if (currentPending?.signature === signature) {
      // Reuse identical bounded opaque key across uncertain retries, including after inspector close/reopen (F19).
      idempotencyKey = currentPending.key;
    } else {
      idempotencyKey = nextBoundedIdempotencyKey(signature);
      const nextEntry: RebriefPendingRetryKey = { signature, key: idempotencyKey };
      pendingKeyRef.current = nextEntry;
      props.onPendingRetryKeyChange?.(nextEntry);
    }

    inFlightRef.current = true;
    setLocalPending(true);
    setLocalError(null);

    void (async () => {
      try {
        await props.onTriggerRebrief?.({
          sourceBriefingArtifactId,
          mandateArtifactId,
          ...(props.roomRevision !== undefined ? { expectedRevision: props.roomRevision } : {}),
          idempotencyKey,
        });
        if (pendingKeyRef.current?.key === idempotencyKey) {
          pendingKeyRef.current = null;
        }
        // Pass the completed key so workspace state clears only a matching pending entry (F36).
        props.onPendingRetryKeyChange?.(null, idempotencyKey);
      } catch (error: unknown) {
        setLocalError(
          error instanceof Error && error.message.trim()
            ? error.message
            : "Could not start linked re-brief.",
        );
      } finally {
        inFlightRef.current = false;
        setLocalPending(false);
      }
    })();
  };

  return (
    <RebriefComparisonView
      {...props}
      originalSelectId={originalSelectId}
      revisedSelectId={revisedSelectId}
      selectedOriginalId={selectedOriginalId}
      selectedRevisedId={selectedRevisedId}
      localPending={localPending}
      localError={localError}
      onSelectOriginalId={setSelectedOriginalId}
      onSelectRevisedId={setSelectedRevisedId}
      onRequestRebrief={handleRequestRebrief}
    />
  );
}
