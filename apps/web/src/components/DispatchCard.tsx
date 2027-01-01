import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { FocusEvent, FocusEventHandler, KeyboardEvent, KeyboardEventHandler } from "react";

export interface DispatchEvidence {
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

export interface DispatchContribution {
  readonly contribution_id: string;
  readonly room_id: string;
  readonly order: number;
  readonly author: {
    readonly principal_id: string;
    readonly kind: "human" | "bot";
    readonly display_name: string;
    readonly handle?: string;
  };
  readonly kind: "message" | "dispatch" | "synthesis";
  readonly title: string;
  readonly summary: string;
  readonly body: string;
  readonly status: "filing" | "filed" | "superseded";
  readonly stance?: "supports" | "challenges" | "neutral" | null;
  readonly revision: number;
  readonly created_at: string;
  readonly evidence_ids: readonly string[];
  readonly linked_contribution_ids?: readonly string[];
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

function authorMark(displayName: string, handle?: string): string {
  const source = (handle?.replace(/^@/, "") || displayName).trim();
  if (!source) {
    return "NW";
  }
  const words = source.split(/\s+/).filter(Boolean);
  if (words.length >= 2) {
    return `${words[0]?.[0] ?? ""}${words[1]?.[0] ?? ""}`.toUpperCase();
  }
  return source.slice(0, 2).toUpperCase();
}

export interface DispatchCardViewProps {
  readonly contribution: DispatchContribution;
  readonly evidenceItems?: readonly DispatchEvidence[];
  readonly expandedEvidenceId: string | null;
  readonly suppressDuplicateSummary?: string | null;
  readonly onCardElement?: (element: HTMLElement | null) => void;
  readonly onCardKeyDown?: KeyboardEventHandler<HTMLElement>;
  readonly onCardFocus?: FocusEventHandler<HTMLElement>;
  readonly onCardBlur?: FocusEventHandler<HTMLElement>;
  readonly onToggleEvidence: (evidenceId: string) => void;
}

export function DispatchCardView({
  contribution,
  evidenceItems = [],
  expandedEvidenceId,
  suppressDuplicateSummary = null,
  onCardElement,
  onCardKeyDown,
  onCardFocus,
  onCardBlur,
  onToggleEvidence,
}: DispatchCardViewProps) {
  const isDissent = contribution.stance === "challenges";
  const headingId = `dispatch-head-${contribution.contribution_id}`;
  const provenanceId = `dispatch-provenance-${contribution.contribution_id}`;
  const showSummary =
    contribution.summary.length > 0 &&
    contribution.summary !== contribution.body &&
    contribution.summary !== suppressDuplicateSummary;

  const uniqueEvidenceIds = Array.from(new Set(contribution.evidence_ids));
  const activeExpandedId =
    expandedEvidenceId !== null && uniqueEvidenceIds.includes(expandedEvidenceId)
      ? expandedEvidenceId
      : null;

  const evidenceLookup = new Map<string, DispatchEvidence>();
  for (const item of evidenceItems) {
    evidenceLookup.set(item.evidence_id, item);
  }

  const expandedEvidence = activeExpandedId ? evidenceLookup.get(activeExpandedId) ?? null : null;
  const expandedMissingId = activeExpandedId && !expandedEvidence ? activeExpandedId : null;

  return (
    <article
      ref={onCardElement}
      tabIndex={-1}
      className={`nw-dispatch-card${isDissent ? " nw-dispatch-card-dissent" : ""}`}
      aria-labelledby={headingId}
      data-contribution-id={contribution.contribution_id}
      data-contribution-kind={contribution.kind}
      data-contribution-status={contribution.status}
      data-contribution-stance={contribution.stance ?? "none"}
      onKeyDown={onCardKeyDown}
      onFocus={onCardFocus}
      onBlur={onCardBlur}
    >
      <span
        className={`nw-detent${
          isDissent
            ? " nw-detent-dissent"
            : contribution.status === "filing"
              ? " nw-detent-pending"
              : ""
        }`}
        aria-hidden="true"
      >
        {authorMark(contribution.author.display_name, contribution.author.handle)}
      </span>

      <div className="nw-dispatch-slug">
        <div className="nw-lede-slug-left">
          <span className="nw-dispatch-author">{contribution.author.display_name}</span>
          {contribution.author.handle ? (
            <span className="nw-dispatch-handle">{contribution.author.handle}</span>
          ) : null}
          <span className="nw-slug-sep" aria-hidden="true">
            ·
          </span>
          <span className="nw-slug-italic">{contribution.kind}</span>
          {isDissent ? <span className="nw-dissent-tag">Dissent</span> : null}
          {contribution.stance ? (
            <>
              <span className="nw-slug-sep" aria-hidden="true">·</span>
              <span className="nw-stance-tag" data-stance-value={contribution.stance}>
                {contribution.stance}
              </span>
            </>
          ) : null}
        </div>
        <span className="nw-dispatch-meta">
          {contribution.status} {formatUtcClock(contribution.created_at, true)}
        </span>
      </div>

      <h4 id={headingId} className="nw-dispatch-head">
        {contribution.title}
      </h4>

      {showSummary ? (
        <p className="nw-dispatch-summary">{contribution.summary}</p>
      ) : null}

      <p className="nw-dispatch-body">{contribution.body}</p>

      {uniqueEvidenceIds.length > 0 ? (
        <div className="nw-source-chips" role="group" aria-label="Linked sources">
          {uniqueEvidenceIds.map((evidenceId) => {
            const matched = evidenceLookup.get(evidenceId);
            const isExpanded = activeExpandedId === evidenceId;
            return (
              <button
                key={evidenceId}
                type="button"
                className="nw-source-chip"
                aria-expanded={isExpanded}
                aria-controls={isExpanded ? provenanceId : undefined}
                data-evidence-ref={evidenceId}
                onClick={() => onToggleEvidence(evidenceId)}
              >
                {matched
                  ? `Source · ${matched.source_name}`
                  : `Missing source · ${evidenceId}`}
              </button>
            );
          })}
        </div>
      ) : null}

      {expandedEvidence ? (
        <div
          id={provenanceId}
          className="nw-provenance-box"
          role="region"
          aria-label={`Provenance for ${expandedEvidence.title}`}
          data-provenance-id={expandedEvidence.evidence_id}
        >
          <div className="nw-provenance-head">
            <span className="nw-evidence-kind">{expandedEvidence.source_kind}</span>
            <strong className="nw-evidence-title">{expandedEvidence.title}</strong>
          </div>
          <p className="nw-provenance-excerpt">{expandedEvidence.excerpt}</p>
          <span className="nw-evidence-meta">
            <span>{expandedEvidence.source_name}</span>{" "}
            <span>{expandedEvidence.locator}</span>{" "}
            <span>observed {formatUtcClock(expandedEvidence.observation_time, true)}</span>{" "}
            <span>retrieved {formatUtcClock(expandedEvidence.retrieved_at, true)}</span>
          </span>
        </div>
      ) : expandedMissingId ? (
        <div
          id={provenanceId}
          className="nw-provenance-box nw-provenance-missing"
          role="status"
          data-provenance-missing={expandedMissingId}
        >
          Referenced evidence record {expandedMissingId} is not present in this snapshot.
        </div>
      ) : null}
    </article>
  );
}

export interface DispatchCardProps {
  readonly contribution: DispatchContribution;
  readonly evidenceItems?: readonly DispatchEvidence[];
  readonly suppressDuplicateSummary?: string | null;
  readonly onInspectEvidence?: (evidenceId: string | null) => void;
  readonly onClearEvidence?: (evidenceId: string) => void;
}

export function DispatchCard({
  contribution,
  evidenceItems = [],
  suppressDuplicateSummary = null,
  onInspectEvidence,
  onClearEvidence,
}: DispatchCardProps) {
  const [expandedEvidenceId, setExpandedEvidenceId] = useState<string | null>(null);
  const expandedRef = useRef<string | null>(null);
  const cardRef = useRef<HTMLElement | null>(null);
  const focusedChipRef = useRef<{ evidenceId: string; index: number } | null>(null);
  const prevEvidenceIdsRef = useRef<readonly string[]>(Array.from(new Set(contribution.evidence_ids)));

  const handleCardElement = useCallback((element: HTMLElement | null) => {
    cardRef.current = element;
  }, []);

  const handleCardFocus = useCallback(
    (event: FocusEvent<HTMLElement>) => {
      const chip =
        event.target instanceof HTMLElement
          ? event.target.closest<HTMLButtonElement>("button.nw-source-chip")
          : null;
      const evidenceId = chip?.getAttribute("data-evidence-ref");
      if (!evidenceId) {
        return;
      }
      const uniqueIds = Array.from(new Set(contribution.evidence_ids));
      focusedChipRef.current = {
        evidenceId,
        index: uniqueIds.indexOf(evidenceId),
      };
    },
    [contribution.evidence_ids],
  );

  const handleCardBlur = useCallback((event: FocusEvent<HTMLElement>) => {
    const card = cardRef.current;
    const next = event.relatedTarget;
    const blurredToWhitespace =
      next === null &&
      event.target instanceof Node &&
      event.target.isConnected &&
      document.hasFocus();
    if (blurredToWhitespace || (next instanceof Node && card && !card.contains(next))) {
      focusedChipRef.current = null;
    }
  }, []);

  useEffect(() => {
    const current = expandedRef.current;
    if (current !== null && !contribution.evidence_ids.includes(current)) {
      expandedRef.current = null;
      setExpandedEvidenceId(null);
      if (onClearEvidence) {
        onClearEvidence(current);
      } else {
        onInspectEvidence?.(null);
      }
    }
  }, [contribution.evidence_ids, onClearEvidence, onInspectEvidence]);

  useLayoutEffect(() => {
    const uniqueIds = Array.from(new Set(contribution.evidence_ids));
    const prevIds = prevEvidenceIdsRef.current;
    prevEvidenceIdsRef.current = uniqueIds;

    const tracked = focusedChipRef.current;
    if (!tracked) {
      return;
    }
    const wasPresent = prevIds.includes(tracked.evidenceId);
    const isStillPresent = uniqueIds.includes(tracked.evidenceId);
    if (!wasPresent || isStillPresent) {
      return;
    }

    const card = cardRef.current;
    if (!card) {
      return;
    }
    const active = document.activeElement;
    const focusDropped = !active || active === document.body || !card.contains(active);
    if (!focusDropped) {
      return;
    }

    const chips = Array.from(card.querySelectorAll<HTMLButtonElement>("button.nw-source-chip"));
    if (chips.length > 0) {
      const fallbackIndex = Math.min(Math.max(tracked.index, 0), chips.length - 1);
      const fallbackChip = chips[fallbackIndex] ?? chips[0];
      if (fallbackChip) {
        const nextId = fallbackChip.getAttribute("data-evidence-ref") ?? "";
        focusedChipRef.current = nextId ? { evidenceId: nextId, index: fallbackIndex } : null;
        fallbackChip.focus();
        return;
      }
    }

    focusedChipRef.current = null;
    card.focus();
  }, [contribution.evidence_ids]);

  const handleToggleEvidence = (evidenceId: string) => {
    const nextId = expandedRef.current === evidenceId ? null : evidenceId;
    expandedRef.current = nextId;
    setExpandedEvidenceId(nextId);
    if (nextId !== null) {
      onInspectEvidence?.(nextId);
    } else if (onClearEvidence) {
      onClearEvidence(evidenceId);
    } else {
      onInspectEvidence?.(null);
    }
  };

  const handleCardKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key !== "Escape") {
      return;
    }
    const currentExpanded = expandedRef.current;
    if (currentExpanded === null) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    handleToggleEvidence(currentExpanded);
    const card = cardRef.current;
    if (card) {
      const chips = Array.from(card.querySelectorAll<HTMLButtonElement>("button.nw-source-chip"));
      const trigger = chips.find((chip) => chip.getAttribute("data-evidence-ref") === currentExpanded);
      trigger?.focus();
    }
  };

  return (
    <DispatchCardView
      contribution={contribution}
      evidenceItems={evidenceItems}
      expandedEvidenceId={expandedEvidenceId}
      suppressDuplicateSummary={suppressDuplicateSummary}
      onCardElement={handleCardElement}
      onCardKeyDown={handleCardKeyDown}
      onCardFocus={handleCardFocus}
      onCardBlur={handleCardBlur}
      onToggleEvidence={handleToggleEvidence}
    />
  );
}
