import { useEffect, useState } from "react";

import {
  formatWireUtcTimestamp,
  resolveEvidenceForIds,
  type WireBriefingArtifact,
  type WireContribution,
  type WireEvidenceItem,
  type WireVerdictArtifact,
} from "./mentions";

export type {
  WireBriefingArtifact,
  WireContribution,
  WireEvidenceItem,
  WireVerdictArtifact,
};

export interface BriefingHistoryBarProps {
  /** All preserved briefing versions for the room (current + superseded). */
  readonly briefings: readonly WireBriefingArtifact[];
  /** Currently selected briefing artifact_id shown in the wire. */
  readonly selectedBriefingId: string | null;
  /** Callback invoked when the reader switches between current and preserved prior briefings. */
  readonly onSelectBriefing: (artifactId: string) => void;
  /** Preserved verdict artifacts across versions for historical comparison. */
  readonly verdicts?: readonly WireVerdictArtifact[];
  /** Preserved room contributions across versions to count historical dispatches. */
  readonly contributions?: readonly WireContribution[];
  /** Preserved room evidence catalog for resolving historical evidence citations. */
  readonly evidence?: readonly WireEvidenceItem[];
  /** Optional prefix scoping panel/button IDs. */
  readonly idPrefix?: string;
}

export interface BriefingHistoryBarViewProps {
  readonly sortedBriefings: readonly WireBriefingArtifact[];
  readonly activeBriefing: WireBriefingArtifact;
  readonly compareTarget: WireBriefingArtifact | null;
  readonly compareTargetVerdict: WireVerdictArtifact | null;
  readonly compareDispatchCount: number;
  readonly compareEvidenceNames: readonly string[];
  readonly compareMissingEvidenceIds: readonly string[];
  readonly comparing: boolean;
  readonly comparePanelId: string;
  readonly onSelectBriefing: (artifactId: string) => void;
  readonly onToggleCompare: () => void;
}

function sortBriefingsNewestFirst(
  briefings: readonly WireBriefingArtifact[],
): readonly WireBriefingArtifact[] {
  return [...briefings].sort((left, right) => {
    if (right.version !== left.version) {
      return right.version - left.version;
    }
    return right.revision - left.revision;
  });
}

function matchVerdictForBriefing(
  briefing: WireBriefingArtifact,
  verdicts: readonly WireVerdictArtifact[],
): WireVerdictArtifact | null {
  if (briefing.artifact_id.startsWith("brief_")) {
    const pairedVerdictId = `verdict_${briefing.artifact_id.slice("brief_".length)}`;
    const byId = verdicts.find(
      (verdict) => verdict.artifact_id === pairedVerdictId && verdict.status === briefing.status,
    );
    if (byId) {
      return byId;
    }
  }
  const byTimestamp = verdicts.find(
    (verdict) =>
      verdict.status === briefing.status &&
      verdict.revision === briefing.revision &&
      verdict.created_at === briefing.created_at,
  );
  if (byTimestamp) {
    return byTimestamp;
  }
  const byRevision = verdicts.filter(
    (verdict) => verdict.status === briefing.status && verdict.revision === briefing.revision,
  );
  if (byRevision.length === 1) {
    return byRevision[0]!;
  }
  if (briefing.status === "current") {
    return verdicts.find((verdict) => verdict.status === "current") ?? null;
  }
  return null;
}

function countPreservedDispatches(
  briefing: WireBriefingArtifact,
  contributions: readonly WireContribution[],
): number {
  if (briefing.contribution_ids.length === 0) {
    return 0;
  }
  const linked = new Set(briefing.contribution_ids);
  return contributions.filter(
    (contribution) =>
      contribution.kind === "dispatch" && linked.has(contribution.contribution_id),
  ).length;
}

function selectCompareTarget(
  activeBriefing: WireBriefingArtifact,
  sortedBriefings: readonly WireBriefingArtifact[],
): WireBriefingArtifact | null {
  if (sortedBriefings.length <= 1) {
    return null;
  }
  if (activeBriefing.supersedes) {
    const superseded = sortedBriefings.find(
      (item) => item.artifact_id === activeBriefing.supersedes,
    );
    if (superseded) {
      return superseded;
    }
  }
  return (
    sortedBriefings.find((item) => item.version < activeBriefing.version) ??
    sortedBriefings.find((item) => item.artifact_id !== activeBriefing.artifact_id) ??
    null
  );
}

export function BriefingHistoryBarView({
  sortedBriefings,
  activeBriefing,
  compareTarget,
  compareTargetVerdict,
  compareDispatchCount,
  compareEvidenceNames,
  compareMissingEvidenceIds,
  comparing,
  comparePanelId,
  onSelectBriefing,
  onToggleCompare,
}: BriefingHistoryBarViewProps) {
  const currentBriefing = sortedBriefings.find((item) => item.status === "current") ?? null;
  const isViewingPrior =
    activeBriefing.status === "superseded" &&
    currentBriefing !== null &&
    currentBriefing.artifact_id !== activeBriefing.artifact_id;

  return (
    <section
      className="nightwire-briefing-history"
      aria-label="Briefing version history"
      data-active-version={activeBriefing.version}
      data-active-status={activeBriefing.status}
    >
      <div className="nightwire-lede-versions" role="group" aria-label="Briefing versions">
        <span className="nightwire-micro">Briefing history</span>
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
              data-briefing-version-button={item.version}
              data-briefing-id={item.artifact_id}
              onClick={() => onSelectBriefing(item.artifact_id)}
            >
              v{item.version} · {statusTag}
            </button>
          );
        })}

        {isViewingPrior && currentBriefing ? (
          <button
            type="button"
            className="nightwire-version-btn"
            onClick={() => onSelectBriefing(currentBriefing.artifact_id)}
          >
            Return to current (v{currentBriefing.version})
          </button>
        ) : null}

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

      {comparing && compareTarget ? (
        <div
          id={comparePanelId}
          className="nightwire-version-compare"
          role="region"
          aria-label={`Preserved briefing v${compareTarget.version} comparison`}
        >
          <div className="nightwire-version-compare-head">
            <span className="nightwire-micro">
              Comparing against preserved v{compareTarget.version} ({compareTarget.status})
            </span>
            <span className="nightwire-micro">
              {formatWireUtcTimestamp(compareTarget.created_at)}
            </span>
          </div>

          <h3 className="nightwire-version-compare-title">{compareTarget.title}</h3>
          <p className="nightwire-version-compare-body">{compareTarget.lede}</p>

          {compareTargetVerdict ? (
            <div className="nightwire-version-compare-verdict">
              <span>
                STANCE: {compareTargetVerdict.stance_label ?? compareTargetVerdict.verdict}
              </span>
              {compareTargetVerdict.move_summary ? (
                <span>THE MOVE: {compareTargetVerdict.move_summary}</span>
              ) : null}
              {compareTargetVerdict.window_label ? (
                <span>WINDOW: {compareTargetVerdict.window_label}</span>
              ) : null}
            </div>
          ) : null}

          <div className="nightwire-version-compare-verdict">
            <span>DISPATCHES: {compareDispatchCount} preserved</span>
            {compareEvidenceNames.length > 0 ? (
              <span>EVIDENCE: {compareEvidenceNames.join(" · ")}</span>
            ) : null}
            {compareMissingEvidenceIds.map((missingId) => (
              <span
                key={`missing-${missingId}`}
                className="nightwire-src-missing"
                data-missing-evidence-id={missingId}
              >
                Missing source · {missingId}
              </span>
            ))}
          </div>
        </div>
      ) : null}
    </section>
  );
}

/**
 * Exposes preserved briefing version history after mandate re-briefs (D004),
 * letting readers switch to or compare prior versions without losing historical
 * verdicts, dispatches, or evidence.
 */
export function BriefingHistoryBar({
  briefings,
  selectedBriefingId,
  onSelectBriefing,
  verdicts = [],
  contributions = [],
  evidence = [],
  idPrefix = "nightwire",
}: BriefingHistoryBarProps) {
  const [comparing, setComparing] = useState(false);

  const sortedBriefings = sortBriefingsNewestFirst(briefings);
  const hasHistory = sortedBriefings.length > 1;
  const activeBriefing = hasHistory
    ? ((selectedBriefingId
        ? sortedBriefings.find((item) => item.artifact_id === selectedBriefingId)
        : null) ??
      sortedBriefings.find((item) => item.status === "current") ??
      sortedBriefings[0]!)
    : null;
  const activeBriefingId = activeBriefing?.artifact_id ?? null;

  useEffect(() => {
    setComparing(false);
  }, [hasHistory, activeBriefingId]);

  if (!hasHistory || !activeBriefing) {
    return null;
  }

  const compareTarget = selectCompareTarget(activeBriefing, sortedBriefings);
  const compareTargetVerdict = compareTarget
    ? matchVerdictForBriefing(compareTarget, verdicts)
    : null;
  const compareDispatchCount = compareTarget
    ? countPreservedDispatches(compareTarget, contributions)
    : 0;
  const resolvedCompareEvidence = compareTarget
    ? resolveEvidenceForIds(compareTarget.evidence_ids, evidence)
    : { items: [], missingIds: [] };
  const compareEvidenceNames = resolvedCompareEvidence.items.map((item) => item.source_name);
  const compareMissingEvidenceIds = resolvedCompareEvidence.missingIds;

  return (
    <BriefingHistoryBarView
      sortedBriefings={sortedBriefings}
      activeBriefing={activeBriefing}
      compareTarget={compareTarget}
      compareTargetVerdict={compareTargetVerdict}
      compareDispatchCount={compareDispatchCount}
      compareEvidenceNames={compareEvidenceNames}
      compareMissingEvidenceIds={compareMissingEvidenceIds}
      comparing={comparing}
      comparePanelId={`${idPrefix}-history-compare-${activeBriefing.artifact_id}`}
      onSelectBriefing={onSelectBriefing}
      onToggleCompare={() => setComparing((previous) => !previous)}
    />
  );
}
