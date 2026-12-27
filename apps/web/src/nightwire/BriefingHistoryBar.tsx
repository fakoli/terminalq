import { useEffect, useState } from "react";

import { RebriefComparison } from "../components/RebriefComparison";
import {
  formatWireUtcTimestamp,
  matchVerdictForBriefing,
  resolveEvidenceForIds,
  type WireBriefingArtifact,
  type WireContribution,
  type WireEvidenceItem,
  type WireRebriefComparisonSummary,
  type WireVerdictArtifact,
} from "./mentions";

export type {
  WireBriefingArtifact,
  WireContribution,
  WireEvidenceItem,
  WireRebriefComparisonSummary,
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
  /** Authoritative server-computed row-aligned v(N-1) -> vN re-brief delta comparisons. */
  readonly rebriefComparisons?: readonly WireRebriefComparisonSummary[];
  /** Controlled visibility of the row-aligned Δ comparison table or legacy compare drawer. */
  readonly showDelta?: boolean;
  /** Initial visibility of the row-aligned Δ table when a server RebriefComparisonSummary is present (defaults to true on current v2+). */
  readonly defaultShowDelta?: boolean;
  /** Optional callback invoked when the reader toggles the comparison view. */
  readonly onToggleDelta?: (nextOpen: boolean) => void;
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
  readonly matchedComparison: WireRebriefComparisonSummary | null;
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

function resolveMatchedRebriefComparison(
  activeBriefing: WireBriefingArtifact,
  compareTarget: WireBriefingArtifact | null,
  sortedBriefings: readonly WireBriefingArtifact[],
  comparisons: readonly WireRebriefComparisonSummary[],
): WireRebriefComparisonSummary | null {
  if (comparisons.length === 0) {
    return null;
  }

  if (compareTarget) {
    const exactPair = comparisons.find(
      (item) =>
        (item.current_briefing_artifact_id === activeBriefing.artifact_id &&
          item.previous_briefing_artifact_id === compareTarget.artifact_id) ||
        (item.previous_briefing_artifact_id === activeBriefing.artifact_id &&
          item.current_briefing_artifact_id === compareTarget.artifact_id),
    );
    if (exactPair) {
      return exactPair;
    }
  }

  const byActiveArtifact = comparisons.find(
    (item) =>
      item.current_briefing_artifact_id === activeBriefing.artifact_id ||
      item.previous_briefing_artifact_id === activeBriefing.artifact_id,
  );
  if (byActiveArtifact) {
    return byActiveArtifact;
  }

  const currentBriefing = sortedBriefings.find((item) => item.status === "current") ?? null;
  if (currentBriefing) {
    const byCurrent = comparisons.find(
      (item) => item.current_briefing_artifact_id === currentBriefing.artifact_id,
    );
    if (byCurrent) {
      return byCurrent;
    }
  }

  return comparisons[comparisons.length - 1] ?? null;
}

export function BriefingHistoryBarView({
  sortedBriefings,
  activeBriefing,
  compareTarget,
  compareTargetVerdict,
  compareDispatchCount,
  compareEvidenceNames,
  compareMissingEvidenceIds,
  matchedComparison,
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

  const preservedPrior = sortedBriefings.find((item) => item.status === "superseded") ?? null;
  const headerKicker =
    matchedComparison && preservedPrior
      ? `RE-BRIEF · v${preservedPrior.version} PRESERVED`
      : "Briefing history";

  const compareButtonLabel = matchedComparison
    ? comparing
      ? `Hide Δ v${matchedComparison.previous_version} → v${matchedComparison.current_version}`
      : `Δ diff v${matchedComparison.previous_version} → v${matchedComparison.current_version}`
    : compareTarget
      ? comparing
        ? `Hide v${compareTarget.version}`
        : `Compare v${compareTarget.version}`
      : null;

  return (
    <section
      className={
        matchedComparison
          ? "nightwire-briefing-history nightwire-rebrief-bar rebrief-bar"
          : "nightwire-briefing-history"
      }
      aria-label="Briefing version history"
      data-active-version={activeBriefing.version}
      data-active-status={activeBriefing.status}
      data-has-delta-summary={matchedComparison ? "true" : "false"}
    >
      <div
        className={
          matchedComparison ? "nightwire-lede-versions rebrief-head" : "nightwire-lede-versions"
        }
        role="group"
        aria-label="Briefing versions"
      >
        <span className="nightwire-micro">{headerKicker}</span>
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

        {compareButtonLabel ? (
          <button
            type="button"
            className="nightwire-version-compare-btn"
            aria-expanded={comparing}
            aria-controls={comparing ? comparePanelId : undefined}
            data-toggle-delta={matchedComparison ? "true" : undefined}
            onClick={onToggleCompare}
          >
            {compareButtonLabel}
          </button>
        ) : null}
      </div>

      {comparing && matchedComparison ? (
        <div
          id={comparePanelId}
          className="nightwire-version-compare nightwire-version-compare-delta"
          role="region"
          aria-label={`Re-brief delta v${matchedComparison.previous_version} to v${matchedComparison.current_version}`}
        >
          <RebriefComparison
            mandateVersions={[]}
            syntheses={[]}
            deltaSummary={matchedComparison}
          />
          {compareMissingEvidenceIds.length > 0 ? (
            <div className="nightwire-version-compare-verdict">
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
          ) : null}
        </div>
      ) : comparing && compareTarget ? (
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
 * Exposes preserved briefing version history after mandate re-briefs, letting
 * readers switch between `v1`/`v2` versions cleanly and displaying the server-computed
 * row-aligned `Δ` comparison table (`RebriefComparison`) without stacking raw old prose.
 */
export function BriefingHistoryBar({
  briefings,
  selectedBriefingId,
  onSelectBriefing,
  verdicts = [],
  contributions = [],
  evidence = [],
  rebriefComparisons = [],
  showDelta,
  defaultShowDelta = true,
  onToggleDelta,
  idPrefix = "nightwire",
}: BriefingHistoryBarProps) {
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

  const compareTarget =
    hasHistory && activeBriefing ? selectCompareTarget(activeBriefing, sortedBriefings) : null;
  const matchedComparison =
    hasHistory && activeBriefing
      ? resolveMatchedRebriefComparison(
          activeBriefing,
          compareTarget,
          sortedBriefings,
          rebriefComparisons,
        )
      : null;
  const matchedComparisonId = matchedComparison?.comparison_id ?? null;

  const activeBriefingStatus = activeBriefing?.status ?? null;
  const shouldDefaultOpen = Boolean(
    defaultShowDelta && matchedComparison && activeBriefingStatus === "current",
  );
  const [uncontrolledComparing, setUncontrolledComparing] = useState(shouldDefaultOpen);
  const isControlled = showDelta !== undefined;

  useEffect(() => {
    if (!isControlled) {
      setUncontrolledComparing(
        Boolean(defaultShowDelta && matchedComparisonId && activeBriefingStatus === "current"),
      );
    }
  }, [
    hasHistory,
    activeBriefingId,
    matchedComparisonId,
    defaultShowDelta,
    isControlled,
    activeBriefingStatus,
  ]);

  if (!hasHistory || !activeBriefing) {
    return null;
  }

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

  const handleToggleCompare = () => {
    if (isControlled) {
      onToggleDelta?.(!showDelta);
      return;
    }
    setUncontrolledComparing((previous) => {
      const nextOpen = !previous;
      onToggleDelta?.(nextOpen);
      return nextOpen;
    });
  };

  return (
    <BriefingHistoryBarView
      sortedBriefings={sortedBriefings}
      activeBriefing={activeBriefing}
      compareTarget={compareTarget}
      compareTargetVerdict={compareTargetVerdict}
      compareDispatchCount={compareDispatchCount}
      compareEvidenceNames={compareEvidenceNames}
      compareMissingEvidenceIds={compareMissingEvidenceIds}
      matchedComparison={matchedComparison}
      comparing={isControlled ? showDelta : uncontrolledComparing}
      comparePanelId={`${idPrefix}-history-compare-${activeBriefing.artifact_id}`}
      onSelectBriefing={onSelectBriefing}
      onToggleCompare={handleToggleCompare}
    />
  );
}
