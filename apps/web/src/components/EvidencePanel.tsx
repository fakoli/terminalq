import { useState } from "react";

export interface EvidenceRecord {
  readonly evidence_id: string;
  readonly room_id: string;
  readonly source_name: string;
  readonly source_kind: "filing" | "market_data" | "portfolio" | "calculation" | "document";
  readonly title: string;
  readonly locator: string;
  readonly excerpt: string;
  readonly observation_time: string;
  readonly retrieved_at: string;
}

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcClock(iso: string | null | undefined, includeSeconds = false): string {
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
  if (!includeSeconds) {
    return `${hh}:${mm} UTC`;
  }
  const ss = pad2(date.getUTCSeconds());
  return `${hh}:${mm}:${ss} UTC`;
}

export interface EvidencePanelViewProps {
  readonly evidence: readonly EvidenceRecord[];
  readonly citedEvidenceIds?: readonly string[];
  readonly roomEvidenceCount?: number | null;
  readonly highlightedEvidenceId?: string | null;
  readonly expandedIds: ReadonlySet<string>;
  readonly onToggleDetails: (evidenceId: string) => void;
  readonly emptyMessage?: string;
}

export function EvidencePanelView({
  evidence,
  citedEvidenceIds,
  roomEvidenceCount = null,
  highlightedEvidenceId = null,
  expandedIds,
  onToggleDetails,
  emptyMessage = "No saved evidence is available.",
}: EvidencePanelViewProps) {
  const citedIdSet = citedEvidenceIds ? new Set(citedEvidenceIds) : null;
  const visibleEvidence = citedIdSet
    ? evidence.filter((item) => citedIdSet.has(item.evidence_id))
    : evidence;

  const presentIds = new Set(evidence.map((item) => item.evidence_id));
  const missingCitedIds = citedEvidenceIds
    ? Array.from(new Set(citedEvidenceIds.filter((id) => !presentIds.has(id))))
    : [];

  return (
    <section
      className="nw-evidence-section"
      aria-labelledby="saved-evidence-heading"
    >
      <div className="nw-section-head">
        <h3 id="saved-evidence-heading" className="nw-section-heading">
          Evidence
        </h3>
        <span
          className="nw-micro"
          data-server-evidence-count={roomEvidenceCount ?? undefined}
        >
          {citedEvidenceIds !== undefined
            ? `${visibleEvidence.length} cited${
                roomEvidenceCount !== null ? ` · ${roomEvidenceCount} room total` : ""
              }`
            : roomEvidenceCount !== null
              ? `${roomEvidenceCount} room total`
              : `${visibleEvidence.length} items`}
        </span>
      </div>

      {visibleEvidence.length === 0 ? (
        <p className="nw-desk-empty">{emptyMessage}</p>
      ) : (
        <ul className="nw-evidence-list">
          {visibleEvidence.map((item) => {
            const isExpanded = expandedIds.has(item.evidence_id);
            const isHighlighted = highlightedEvidenceId === item.evidence_id;

            return (
              <li
                key={item.evidence_id}
                className={`nw-evidence-item${isHighlighted ? " nw-evidence-item-highlighted" : ""}`}
                data-evidence-id={item.evidence_id}
                data-source-kind={item.source_kind}
              >
                <div className="nw-evidence-head">
                  <span className="nw-evidence-kind">{item.source_kind}</span>
                  <strong className="nw-evidence-title">{item.title}</strong>
                  <button
                    type="button"
                    className="nw-evidence-toggle"
                    aria-expanded={isExpanded}
                    onClick={() => onToggleDetails(item.evidence_id)}
                  >
                    {isExpanded ? "Hide provenance" : "Provenance"}
                  </button>
                </div>
                <p className="nw-evidence-excerpt">{item.excerpt}</p>
                <span className="nw-evidence-meta">
                  {item.source_name} · observed{" "}
                  {formatUtcClock(item.observation_time, true)}
                </span>
                {isExpanded ? (
                  <dl className="nw-evidence-detail" data-evidence-detail={item.evidence_id}>
                    <div className="nw-evidence-detail-row">
                      <dt>Evidence ID</dt>
                      <dd><code className="nw-evidence-id">{item.evidence_id}</code></dd>
                    </div>
                    <div className="nw-evidence-detail-row">
                      <dt>Source kind</dt>
                      <dd>{item.source_kind}</dd>
                    </div>
                    <div className="nw-evidence-detail-row">
                      <dt>Locator</dt>
                      <dd>{item.locator}</dd>
                    </div>
                    <div className="nw-evidence-detail-row">
                      <dt>Observed</dt>
                      <dd>{item.observation_time}</dd>
                    </div>
                    <div className="nw-evidence-detail-row">
                      <dt>Retrieved</dt>
                      <dd>{item.retrieved_at}</dd>
                    </div>
                  </dl>
                ) : null}
              </li>
            );
          })}
        </ul>
      )}

      {missingCitedIds.length > 0 ? (
        <p className="nw-evidence-missing" role="status">
          Missing referenced evidence records: {missingCitedIds.join(", ")}.
        </p>
      ) : null}
    </section>
  );
}

export interface EvidencePanelProps {
  readonly evidence: readonly EvidenceRecord[];
  readonly citedEvidenceIds?: readonly string[];
  readonly roomEvidenceCount?: number | null;
  readonly highlightedEvidenceId?: string | null;
  readonly emptyMessage?: string;
}

export function EvidencePanel({
  evidence,
  citedEvidenceIds,
  roomEvidenceCount = null,
  highlightedEvidenceId = null,
  emptyMessage = "No saved evidence is available.",
}: EvidencePanelProps) {
  const [expandedIds, setExpandedIds] = useState<ReadonlySet<string>>(() => new Set());

  const toggleDetails = (evidenceId: string) => {
    setExpandedIds((current) => {
      const next = new Set(current);
      if (next.has(evidenceId)) {
        next.delete(evidenceId);
      } else {
        next.add(evidenceId);
      }
      return next;
    });
  };

  return (
    <EvidencePanelView
      evidence={evidence}
      citedEvidenceIds={citedEvidenceIds}
      roomEvidenceCount={roomEvidenceCount}
      highlightedEvidenceId={highlightedEvidenceId}
      expandedIds={expandedIds}
      onToggleDetails={toggleDetails}
      emptyMessage={emptyMessage}
    />
  );
}
