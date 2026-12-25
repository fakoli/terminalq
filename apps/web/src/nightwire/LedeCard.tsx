import { useState, type ReactNode } from "react";

import {
  formatWireUtcTimestamp,
  resolveEvidenceForIds,
  type WireBriefingArtifact,
  type WireDissentItem,
  type WireEvidenceItem,
  type WireFilingProgress,
  type WireParticipant,
  type WireProblem,
  type WireVerdictArtifact,
} from "./mentions";

export type {
  WireBriefingArtifact,
  WireDissentItem,
  WireEvidenceItem,
  WireFilingProgress,
  WireParticipant,
  WireProblem,
  WireVerdictArtifact,
};

export interface WireTopBarProps {
  /** Thread or room session handle rendered as `THREAD {threadId}`. */
  readonly threadId: string;
  /** Active presentation filter label (e.g. `VIGIL`); null/empty displays `Filter · All agents`. */
  readonly activeFilterLabel?: string | null;
}

export function WireTopBar({ threadId, activeFilterLabel }: WireTopBarProps) {
  const normalizedThread = threadId.trim();
  const normalizedFilter = activeFilterLabel?.trim() ?? "";

  return (
    <div className="nightwire-wire-top">
      <div className="nightwire-wire-top-left">
        <span className="nightwire-micro">The wire</span>
        <span className="nightwire-thread-id">
          {normalizedThread ? `THREAD ${normalizedThread}` : "THREAD —"}
        </span>
      </div>
      <div className="nightwire-wire-top-right">
        <span className="nightwire-micro">
          {normalizedFilter ? `Agent filter · ${normalizedFilter}` : "Filter · All agents"}
        </span>
      </div>
    </div>
  );
}

export interface QuestionBlockProps {
  /** Reader question text rendered in Spectral italic. */
  readonly question: string;
  /** RFC 3339 timestamp when the question was filed. */
  readonly filedAt?: string | null;
  /** Server-reported specialist count for the meta line. */
  readonly agentCount?: number;
  /** Server-reported total convening duration in milliseconds. */
  readonly convenedMs?: number | null;
  /** Thread lifecycle state controlling the meta suffix. */
  readonly status?: "idle" | "convening" | "ready" | "rebriefing" | "unsupported" | "failed";
  /** Optional mandate label appended when re-briefed (e.g. `conservative`). */
  readonly rebriefedMandateLabel?: string | null;
  /** Optional explicit server-authored meta line rendered verbatim. */
  readonly metaText?: string | null;
  /** Optional prefix scoping the section heading ID. */
  readonly idPrefix?: string;
}

export function QuestionBlock({
  question,
  filedAt,
  agentCount,
  convenedMs,
  status = "ready",
  rebriefedMandateLabel,
  metaText,
  idPrefix = "nightwire",
}: QuestionBlockProps) {
  const labelId = `${idPrefix}-question-label`;
  const formattedTime = formatWireUtcTimestamp(filedAt);

  let resolvedMeta = metaText?.trim() ?? "";
  if (!resolvedMeta) {
    const parts: string[] = [];
    if (formattedTime !== "—") {
      parts.push(`filed ${formattedTime}`);
    }
    if (status === "idle") {
      // Idle state has no convened-agents metadata.
    } else if (status === "failed") {
      parts.push("filing failed");
    } else if (status === "convening") {
      parts.push(
        agentCount !== undefined
          ? `${agentCount} agents convening…`
          : "agents convening…",
      );
    } else if (status === "unsupported") {
      parts.push(
        agentCount !== undefined
          ? `${agentCount} agents · scope sheet`
          : "scope sheet",
      );
    } else if (status === "rebriefing") {
      parts.push(
        rebriefedMandateLabel
          ? `re-briefing for ${rebriefedMandateLabel.toLowerCase()} mandate…`
          : "re-briefing…",
      );
    } else {
      if (rebriefedMandateLabel) {
        parts.push(`re-briefed for ${rebriefedMandateLabel.toLowerCase()} mandate`);
      } else if (agentCount !== undefined) {
        parts.push(`${agentCount} agents convened`);
      }
      if (convenedMs != null && Number.isFinite(convenedMs) && convenedMs >= 0) {
        parts.push(`${(convenedMs / 1000).toFixed(1)}s`);
      }
    }
    resolvedMeta = parts.join(" · ");
  }

  return (
    <section className="nightwire-question" aria-labelledby={labelId}>
      <div className="nightwire-micro nightwire-question-label" id={labelId}>
        The question
      </div>
      <div className="nightwire-question-text">{question}</div>
      {resolvedMeta ? <div className="nightwire-question-meta">{resolvedMeta}</div> : null}
    </section>
  );
}

export interface SourceChipsViewProps {
  readonly items: readonly WireEvidenceItem[];
  readonly missingIds?: readonly string[];
  readonly expandedIds: ReadonlySet<string>;
  readonly onToggleChip: (evidenceId: string) => void;
  readonly idPrefix: string;
  readonly trailing?: ReactNode;
  readonly rowClassName: string;
}

export function SourceChipsView({
  items,
  missingIds = [],
  expandedIds,
  onToggleChip,
  idPrefix,
  trailing,
  rowClassName,
}: SourceChipsViewProps) {
  const expandedItems = items.filter((item) => expandedIds.has(item.evidence_id));

  return (
    <>
      <div className={rowClassName}>
        {items.map((item) => {
          const isOpen = expandedIds.has(item.evidence_id);
          const detailId = `${idPrefix}-src-${item.evidence_id}`;
          return (
            <button
              key={item.evidence_id}
              type="button"
              className="nightwire-src-chip"
              aria-expanded={isOpen}
              aria-controls={isOpen ? detailId : undefined}
              onClick={() => onToggleChip(item.evidence_id)}
            >
              {item.source_name}
            </button>
          );
        })}
        {missingIds.map((missingId) => (
          <span
            key={`missing-${missingId}`}
            className="nightwire-src-missing"
            data-missing-evidence-id={missingId}
          >
            Missing source · {missingId}
          </span>
        ))}
        {trailing}
      </div>

      {expandedItems.length > 0 ? (
        <div className="nightwire-src-details-group">
          {expandedItems.map((item) => {
            const detailId = `${idPrefix}-src-${item.evidence_id}`;
            const lines = item.excerpt
              .split(" · ")
              .map((line) => line.trim())
              .filter((line) => line.length > 0);
            return (
              <div key={item.evidence_id} id={detailId} className="nightwire-src-details">
                <div className="nightwire-src-details-source">{item.source_name}</div>
                {lines.length > 0 ? (
                  lines.map((line, index) => (
                    <div key={`${item.evidence_id}-${index}`} className="nightwire-src-details-line">
                      {line}
                    </div>
                  ))
                ) : (
                  <div className="nightwire-src-details-line">{item.title}</div>
                )}
              </div>
            );
          })}
        </div>
      ) : null}
    </>
  );
}

export interface SourceChipsProps {
  /** Resolved server evidence items rendered as expandable blue-ruled chips. */
  readonly items: readonly WireEvidenceItem[];
  /** Referenced evidence IDs missing from the snapshot evidence catalog, surfaced explicitly. */
  readonly missingIds?: readonly string[];
  /** Optional prefix scoping detail element IDs. */
  readonly idPrefix?: string;
  /** Optional slot rendered after the chip buttons inside the same flex row (e.g. foot_note or query toggle). */
  readonly trailing?: ReactNode;
  /** Optional className for the chip container row. */
  readonly rowClassName?: string;
}

export function SourceChips({
  items,
  missingIds = [],
  idPrefix = "nightwire",
  trailing,
  rowClassName = "nightwire-lede-foot",
}: SourceChipsProps) {
  const [expandedIds, setExpandedIds] = useState<ReadonlySet<string>>(() => new Set());

  const handleToggleChip = (evidenceId: string) => {
    setExpandedIds((previous) => {
      const next = new Set(previous);
      if (next.has(evidenceId)) {
        next.delete(evidenceId);
      } else {
        next.add(evidenceId);
      }
      return next;
    });
  };

  return (
    <SourceChipsView
      items={items}
      missingIds={missingIds}
      expandedIds={expandedIds}
      onToggleChip={handleToggleChip}
      idPrefix={idPrefix}
      trailing={trailing}
      rowClassName={rowClassName}
    />
  );
}

export interface VerdictStripProps {
  readonly verdict: WireVerdictArtifact;
}

export function VerdictStrip({ verdict }: VerdictStripProps) {
  const stanceText = verdict.stance_label ?? verdict.verdict;
  const moveText = verdict.move_summary ?? "—";
  const windowText = verdict.window_label ?? "—";

  return (
    <div className="nightwire-verdict" role="group" aria-label="Verdict summary">
      <div className="nightwire-verdict-cell">
        <span className="nightwire-micro nightwire-verdict-label">Stance</span>
        <span className="nightwire-verdict-value">{stanceText}</span>
      </div>
      <div className="nightwire-verdict-cell">
        <span className="nightwire-micro nightwire-verdict-label">The move</span>
        <span className="nightwire-verdict-value nightwire-verdict-value-move">{moveText}</span>
      </div>
      <div className="nightwire-verdict-cell">
        <span className="nightwire-micro nightwire-verdict-label">Window</span>
        <span className="nightwire-verdict-value">{windowText}</span>
      </div>
    </div>
  );
}

function resolveContributorCallsign(
  item: WireDissentItem,
  participants: readonly WireParticipant[],
): string {
  const matched = participants.find(
    (participant) => participant.principal_id === item.contributor.principal_id,
  );
  if (matched?.callsign) {
    return matched.callsign.toUpperCase();
  }
  return item.contributor.display_name.toUpperCase();
}

function formatDissentLine(
  item: WireDissentItem,
  participants: readonly WireParticipant[],
): string {
  const speaker = resolveContributorCallsign(item, participants);
  const position = item.position.trim();
  const rationale = item.rationale.trim();
  const combined =
    rationale && !position.includes(rationale) ? `${position} ${rationale}` : position || rationale;
  return `${speaker} dissents — ${combined}`;
}

function pickVerdictForBriefing(
  briefing: WireBriefingArtifact,
  verdicts: readonly WireVerdictArtifact[],
  fallbackVerdict: WireVerdictArtifact | null | undefined,
): WireVerdictArtifact | null {
  if (briefing.artifact_id.startsWith("brief_")) {
    const pairedVerdictId = `verdict_${briefing.artifact_id.slice("brief_".length)}`;
    const byId = verdicts.find(
      (v) => v.artifact_id === pairedVerdictId && v.status === briefing.status,
    );
    if (byId) {
      return byId;
    }
  }
  const byTimestamp = verdicts.find(
    (v) =>
      v.status === briefing.status &&
      v.revision === briefing.revision &&
      v.created_at === briefing.created_at,
  );
  if (byTimestamp) {
    return byTimestamp;
  }
  const byRevision = verdicts.filter(
    (v) => v.status === briefing.status && v.revision === briefing.revision,
  );
  if (byRevision.length === 1) {
    return byRevision[0]!;
  }
  if (briefing.status === "current") {
    const currentVerdict = verdicts.find((v) => v.status === "current");
    if (currentVerdict) {
      return currentVerdict;
    }
    return fallbackVerdict?.status === "current" ? fallbackVerdict : null;
  }
  // Never project a current verdict or an unrelated superseded verdict onto an archived briefing.
  return null;
}

export interface LedeCardProps {
  /** Authoritative current briefing artifact (nullable while convening, idle, or unsupported). */
  readonly briefing: WireBriefingArtifact | null;
  /** All preserved briefing versions for this thread/room (current + superseded) for version inspection/comparison. */
  readonly briefings?: readonly WireBriefingArtifact[];
  /** Authoritative verdict artifact for the current briefing. */
  readonly verdict: WireVerdictArtifact | null;
  /** Optional historical verdict artifacts aligned by revision/status when comparing preserved briefings. */
  readonly verdicts?: readonly WireVerdictArtifact[];
  /** Room evidence catalog used to resolve `briefing.evidence_ids`. */
  readonly evidence?: readonly WireEvidenceItem[];
  /** Room participants used to resolve desk chief / dissent contributor metadata. */
  readonly participants?: readonly WireParticipant[];
  /** Optional filing progress for unsupported synthetic scope sheets (D007). */
  readonly filing?: WireFilingProgress | null;
  /** Optional RFC 9457 Problem when a thread failed. */
  readonly error?: WireProblem | null;
  /** Controlled selected briefing artifact_id; defaults to the current briefing when omitted. */
  readonly selectedBriefingId?: string | null;
  /** Optional callback invoked when the reader selects a briefing version. */
  readonly onSelectBriefing?: (artifactId: string) => void;
  /** True while the desk is convening on a fresh question before the lede arrives. */
  readonly isConvening?: boolean;
  /** True when the lede just re-briefed after a mandate change to trigger the <=2px fade/blur animation. */
  readonly isRebriefing?: boolean;
}

export interface LedeCardViewProps extends LedeCardProps {
  readonly localSelectedId: string | null;
  readonly comparing: boolean;
  readonly onSelectVersion: (artifactId: string) => void;
  readonly onToggleCompare: () => void;
}

export function LedeCardView({
  briefing,
  briefings,
  verdict,
  verdicts,
  evidence = [],
  participants = [],
  filing = null,
  error = null,
  selectedBriefingId,
  isConvening = false,
  isRebriefing = false,
  localSelectedId,
  comparing,
  onSelectVersion,
  onToggleCompare,
}: LedeCardViewProps) {
  const allBriefings: readonly WireBriefingArtifact[] =
    briefings && briefings.length > 0 ? briefings : briefing ? [briefing] : [];
  const sortedBriefings = [...allBriefings].sort((a, b) => {
    if (b.version !== a.version) {
      return b.version - a.version;
    }
    return b.revision - a.revision;
  });

  const defaultBriefing =
    sortedBriefings.find((item) => item.status === "current") ??
    briefing ??
    sortedBriefings[0] ??
    null;

  const effectiveSelectedId = selectedBriefingId ?? localSelectedId;
  const activeBriefing =
    (effectiveSelectedId
      ? sortedBriefings.find((item) => item.artifact_id === effectiveSelectedId)
      : null) ?? defaultBriefing;

  // Resolve desk chief label from participants (fallback Atlas / desk chief).
  const chief = participants.find(
    (participant) =>
      participant.kind === "bot" &&
      (participant.callsign?.toUpperCase() === "ATLAS" ||
        participant.handle?.toLowerCase() === "@atlas"),
  );
  const chiefName = chief?.display_name ?? "Atlas";
  const chiefRole = chief?.specialty ?? "desk chief";

  // Error state when no briefing is available.
  if (error && !activeBriefing) {
    return (
      <section className="nightwire-lede" role="alert">
        <div className="nightwire-lede-slug">
          <span className="nightwire-lede-who">Desk error</span>
          <span className="nightwire-lede-sep" aria-hidden="true">
            ·
          </span>
          <span className="nightwire-lede-role">{error.code}</span>
        </div>
        <h2 className="nightwire-lede-head">{error.title}</h2>
        <p className="nightwire-lede-body">{error.detail}</p>
        <div className="nightwire-lede-foot">
          <span className="nightwire-foot-note">
            Ask the question again, or adjust the mandate.
          </span>
        </div>
      </section>
    );
  }

  // Unsupported synthetic prompt scope sheet (D007).
  if (filing?.status === "unsupported" && !activeBriefing) {
    return (
      <section className="nightwire-lede" aria-live="polite" data-lede-kind="scope-sheet">
        <div className="nightwire-lede-slug">
          <span className="nightwire-lede-who">{chiefName}</span>
          <span className="nightwire-lede-sep" aria-hidden="true">
            ·
          </span>
          <span className="nightwire-lede-role">{chiefRole}</span>
          <span className="nightwire-lede-sep" aria-hidden="true">
            ·
          </span>
          <span className="nightwire-lede-role">scope sheet</span>
          <span className="nightwire-lede-stamp">
            {formatWireUtcTimestamp(filing.completed_at ?? filing.started_at)}
          </span>
        </div>
        <h2 className="nightwire-lede-head">The desk is on it.</h2>
        <p className="nightwire-lede-body">
          {filing.scope_explanation ??
            "This synthetic desk files full dispatches for its authored demo scenarios."}
        </p>
        <div className="nightwire-lede-foot">
          <span className="nightwire-foot-note">
            scope sheet · no market claims made · synthetic demo
          </span>
        </div>
      </section>
    );
  }

  // Convening skeleton state.
  if (isConvening && !activeBriefing) {
    return (
      <section className="nightwire-lede" aria-live="polite" aria-busy="true">
        <div className="nightwire-lede-slug">
          <span className="nightwire-lede-who">{chiefName}</span>
          <span className="nightwire-lede-sep" aria-hidden="true">
            ·
          </span>
          <span className="nightwire-lede-role">{chiefRole}</span>
          <span className="nightwire-lede-sep" aria-hidden="true">
            ·
          </span>
          <span className="nightwire-micro">The desk is reading…</span>
        </div>
        <div className="nightwire-skeleton-bar nightwire-skeleton-bar-wide" aria-hidden="true" />
        <div className="nightwire-skeleton-bar nightwire-skeleton-bar-mid" aria-hidden="true" />
      </section>
    );
  }

  // Idle empty desk state.
  if (!activeBriefing) {
    return (
      <section className="nightwire-lede" aria-live="polite">
        <div className="nightwire-micro">The desk is idle</div>
        <h2 className="nightwire-lede-state-title">
          Ask the desk a question, or pick a scenario below.
        </h2>
      </section>
    );
  }

  const allVerdicts = verdicts ?? (verdict ? [verdict] : []);
  const activeVerdict = pickVerdictForBriefing(activeBriefing, allVerdicts, verdict);
  const { items: ledeEvidence, missingIds: missingLedeEvidenceIds } = resolveEvidenceForIds(
    activeBriefing.evidence_ids,
    evidence,
  );
  const hasMultipleVersions = sortedBriefings.length > 1;

  // Determine prior briefing to compare against: prefer `supersedes` link, else next older version, else newest other version.
  const compareTarget = hasMultipleVersions
    ? (activeBriefing.supersedes
        ? sortedBriefings.find((b) => b.artifact_id === activeBriefing.supersedes)
        : null) ??
      sortedBriefings.find((b) => b.version < activeBriefing.version) ??
      sortedBriefings.find((b) => b.artifact_id !== activeBriefing.artifact_id) ??
      null
    : null;
  const compareTargetVerdict = compareTarget
    ? pickVerdictForBriefing(compareTarget, allVerdicts, null)
    : null;

  const formattedStamp = formatWireUtcTimestamp(activeBriefing.created_at);
  const confidenceText = activeVerdict?.confidence_label?.trim() ?? "";
  const stampText = confidenceText ? `${formattedStamp} · ${confidenceText}` : formattedStamp;
  const dissentItems = activeVerdict?.dissent ?? [];
  const comparePanelId = `nightwire-compare-${activeBriefing.artifact_id}`;

  return (
    <section
      className={isRebriefing ? "nightwire-lede is-rebriefing" : "nightwire-lede"}
      aria-live="polite"
      data-briefing-id={activeBriefing.artifact_id}
      data-briefing-version={activeBriefing.version}
      data-briefing-status={activeBriefing.status}
    >
      <div className="nightwire-lede-slug">
        <span className="nightwire-lede-who">{chiefName}</span>
        <span className="nightwire-lede-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-lede-role">{chiefRole}</span>
        <span className="nightwire-lede-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-lede-role">the lede</span>
        {activeBriefing.status === "superseded" ? (
          <span className="nightwire-lede-archived-badge">
            v{activeBriefing.version} · superseded
          </span>
        ) : null}
        <span className="nightwire-lede-stamp">{stampText}</span>
      </div>

      {hasMultipleVersions ? (
        <div
          className="nightwire-lede-versions"
          role="group"
          aria-label="Briefing versions"
        >
          <span className="nightwire-micro">Briefing</span>
          {sortedBriefings.map((item) => {
            const isSelected = item.artifact_id === activeBriefing.artifact_id;
            const statusTag = item.status === "current" ? "current" : "prior";
            return (
              <button
                key={item.artifact_id}
                type="button"
                className={
                  isSelected ? "nightwire-version-btn is-active" : "nightwire-version-btn"
                }
                aria-pressed={isSelected}
                onClick={() => onSelectVersion(item.artifact_id)}
              >
                v{item.version} · {statusTag}
              </button>
            );
          })}
          {compareTarget ? (
            <button
              type="button"
              className="nightwire-version-compare-btn"
              aria-expanded={comparing}
              aria-controls={comparing ? comparePanelId : undefined}
              onClick={onToggleCompare}
            >
              {comparing ? `Hide v${compareTarget.version}` : `Compare v${compareTarget.version}`}
            </button>
          ) : null}
        </div>
      ) : null}

      {comparing && compareTarget ? (
        <div
          id={comparePanelId}
          className="nightwire-version-compare"
          aria-label="Prior briefing comparison"
        >
          <div className="nightwire-version-compare-head">
            <span className="nightwire-micro">
              Comparing against v{compareTarget.version} ({compareTarget.status})
            </span>
            <span className="nightwire-micro">
              {formatWireUtcTimestamp(compareTarget.created_at)}
            </span>
          </div>
          <h3 className="nightwire-version-compare-title">{compareTarget.title}</h3>
          <p className="nightwire-version-compare-body">{compareTarget.lede}</p>
          {compareTargetVerdict ? (
            <div className="nightwire-version-compare-verdict">
              <span>STANCE: {compareTargetVerdict.stance_label ?? compareTargetVerdict.verdict}</span>
              {compareTargetVerdict.move_summary ? (
                <span>THE MOVE: {compareTargetVerdict.move_summary}</span>
              ) : null}
              {compareTargetVerdict.window_label ? (
                <span>WINDOW: {compareTargetVerdict.window_label}</span>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}

      <h2 className="nightwire-lede-head">{activeBriefing.title}</h2>
      <p className="nightwire-lede-body">{activeBriefing.lede}</p>

      {activeVerdict ? <VerdictStrip verdict={activeVerdict} /> : null}

      {dissentItems.length > 0 ? (
        <div className="nightwire-dissent-line" data-dissent-count={dissentItems.length}>
          <span className="nightwire-dissent-tag">Dissent</span>
          <div className="nightwire-dissent-list">
            {dissentItems.map((item) => (
              <span key={item.dissent_id} className="nightwire-dissent-text">
                {formatDissentLine(item, participants)}
              </span>
            ))}
          </div>
        </div>
      ) : null}

      {ledeEvidence.length > 0 || missingLedeEvidenceIds.length > 0 || activeVerdict?.foot_note ? (
        <SourceChips
          key={activeBriefing.artifact_id}
          items={ledeEvidence}
          missingIds={missingLedeEvidenceIds}
          idPrefix={`lede-${activeBriefing.artifact_id}`}
          rowClassName="nightwire-lede-foot"
          trailing={
            activeVerdict?.foot_note ? (
              <span className="nightwire-foot-note">{activeVerdict.foot_note}</span>
            ) : null
          }
        />
      ) : null}
    </section>
  );
}

export function LedeCard(props: LedeCardProps) {
  const [localSelectedId, setLocalSelectedId] = useState<string | null>(null);
  const [comparing, setComparing] = useState(false);

  const handleSelectVersion = (artifactId: string) => {
    if (props.selectedBriefingId === undefined) {
      setLocalSelectedId(artifactId);
    }
    props.onSelectBriefing?.(artifactId);
  };

  const handleToggleCompare = () => {
    setComparing((previous) => !previous);
  };

  return (
    <LedeCardView
      {...props}
      localSelectedId={localSelectedId}
      comparing={comparing}
      onSelectVersion={handleSelectVersion}
      onToggleCompare={handleToggleCompare}
    />
  );
}
