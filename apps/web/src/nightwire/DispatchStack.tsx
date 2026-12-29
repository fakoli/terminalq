import { BotAvatar } from "../components/BotAvatar";
import { ChevronIcon } from "../components/Icons";
import { useState, type CSSProperties } from "react";

import { SourceChips } from "./LedeCard";
import {
  formatWireUtcTimestamp,
  resolveEvidenceForIds,
  type WireCollapsedThreadSummary,
  type WireContribution,
  type WireEvidenceItem,
  type WireParticipant,
  type WireSnapshotCounts,
} from "./mentions";

export type {
  WireCollapsedThreadSummary,
  WireContribution,
  WireEvidenceItem,
  WireParticipant,
  WireSnapshotCounts,
};

export interface DispatchStackProps {
  /** Authoritative room contributions (dispatch rows rendered in server order). */
  readonly dispatches: readonly WireContribution[];
  /** Room participants used to resolve callsigns, roles, and 21x21 letter detent marks. */
  readonly participants?: readonly WireParticipant[];
  /** Room evidence catalog used to resolve expandable blue-ruled source chips. */
  readonly evidence?: readonly WireEvidenceItem[];
  /** Authoritative server counts (never recomputed when a presentation filter is active). */
  readonly counts?: Pick<WireSnapshotCounts, "dispatches" | "dissent_items"> | null;
  /** Optional presentation-only filter by principal_id or callsign; null shows all dispatches. */
  readonly filterAgent?: string | null;
  /** True while the desk is convening and no dispatches have arrived yet. */
  readonly isConvening?: boolean;
  /** Stagger rhythm: `convene` (140 + 180ms * i) or `quiet` (60ms * i). */
  readonly staggerMode?: "convene" | "quiet";
  /** Optional server-authored collapsed thread summary enabling Slack-style default-collapsed `@desk` threads (D001). */
  readonly threadSummary?: WireCollapsedThreadSummary | null;
  /** Controlled expanded state for the collapsed specialist thread (defaults to `!threadSummary.default_collapsed`). */
  readonly threadExpanded?: boolean;
  /** Callback invoked when the reader toggles the collapsed specialist thread bar. */
  readonly onToggleThreadExpand?: (turnId: string) => void;
}

function resolveParticipant(
  contribution: WireContribution,
  participants: readonly WireParticipant[],
): WireParticipant | undefined {
  return participants.find(
    (participant) => participant.principal_id === contribution.author.principal_id,
  );
}

function resolveCallsign(
  contribution: WireContribution,
  participant: WireParticipant | undefined,
): string {
  if (participant?.callsign) {
    return participant.callsign.toUpperCase();
  }
  return contribution.author.display_name.toUpperCase();
}

function resolveMark(
  contribution: WireContribution,
  participant: WireParticipant | undefined,
): string {
  if (participant?.mark && participant.mark.trim().length > 0) {
    return participant.mark.trim();
  }
  const callsign = resolveCallsign(contribution, participant);
  return callsign.charAt(0) || "?";
}

function resolveRole(
  contribution: WireContribution,
  participant: WireParticipant | undefined,
): string {
  if (participant?.specialty && participant.specialty.trim().length > 0) {
    return participant.specialty.trim();
  }
  if (contribution.author.handle) {
    return contribution.author.handle;
  }
  return "specialist";
}

function resolveLatencyText(contribution: WireContribution): string | null {
  if (contribution.latency_display && contribution.latency_display.trim().length > 0) {
    return contribution.latency_display.trim();
  }
  if (contribution.latency_ms != null && Number.isFinite(contribution.latency_ms)) {
    return `${Math.round(contribution.latency_ms / 1000)}s`;
  }
  return null;
}

function matchesAgentFilter(
  contribution: WireContribution,
  participant: WireParticipant | undefined,
  filterAgent: string,
): boolean {
  const normalized = filterAgent.trim();
  if (!normalized) {
    return true;
  }
  if (contribution.author.principal_id === normalized) {
    return true;
  }
  const upper = normalized.toUpperCase();
  if (resolveCallsign(contribution, participant) === upper) {
    return true;
  }
  if (participant?.handle && participant.handle.toLowerCase() === normalized.toLowerCase()) {
    return true;
  }
  return false;
}

interface DispatchCardViewProps {
  readonly contribution: WireContribution;
  readonly participant: WireParticipant | undefined;
  readonly evidenceItems: readonly WireEvidenceItem[];
  readonly missingEvidenceIds: readonly string[];
  readonly staggerMs: number;
  readonly queryOpen: boolean;
  readonly onToggleQuery: () => void;
}

function DispatchCardView({
  contribution,
  participant,
  evidenceItems,
  missingEvidenceIds,
  staggerMs,
  queryOpen,
  onToggleQuery,
}: DispatchCardViewProps) {
  const headingId = `nightwire-dispatch-head-${contribution.contribution_id}`;
  const queryBlockId = `nightwire-dispatch-query-${contribution.contribution_id}`;

  const callsign = resolveCallsign(contribution, participant);
  const mark = resolveMark(contribution, participant);
  const role = resolveRole(contribution, participant);
  const isDissent = Boolean(contribution.dissent);
  const isPending = contribution.status === "filing";
  const isFiled = contribution.status === "filed" || contribution.status === "superseded";
  const latencyText = resolveLatencyText(contribution);
  const filedTime = formatWireUtcTimestamp(contribution.created_at);
  const queryText = contribution.query;
  const hasQuery = queryText != null && queryText.length > 0;

  const classes = ["nightwire-dispatch"];
  if (isFiled) {
    classes.push("is-filed");
  }
  if (isPending) {
    classes.push("is-pending");
  }
  if (isDissent) {
    classes.push("is-dissent");
  }

  const style = {
    "--d": `${staggerMs}ms`,
  } as CSSProperties;

  return (
    <article
      className={classes.join(" ")}
      aria-labelledby={headingId}
      data-contribution-id={contribution.contribution_id}
      data-agent={callsign}
      data-principal-id={contribution.author.principal_id}
      data-status={contribution.status}
      data-dissent={isDissent ? "true" : "false"}
      style={style}
    >
      <span
        className="nightwire-detent"
        aria-hidden="true"
        data-participant-mark={mark}
        data-detent-state={isPending ? "pending" : isDissent ? "dissent" : "filed"}
      >
        <BotAvatar size={38} principalId={contribution.author.principal_id} displayName={callsign} />
      </span>

      <div className="nightwire-dispatch-slug">
        <span className="nightwire-dispatch-agent">{callsign}</span>
        <span className="nightwire-dispatch-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-dispatch-role">{role}</span>
        {isDissent ? <span className="nightwire-dispatch-flag">Dissent</span> : null}
        <span className="nightwire-dispatch-meta">
          {isPending ? (
            "filing…"
          ) : (
            <>
              filed{" "}
              <time dateTime={filedTime !== "—" ? contribution.created_at : undefined}>
                {filedTime}
              </time>
              {latencyText ? ` · ${latencyText}` : ""}
            </>
          )}
        </span>
      </div>

      <h3 id={headingId} className="nightwire-dispatch-head">
        {contribution.title}
      </h3>
      <p className="nightwire-dispatch-text">{contribution.body}</p>

      {evidenceItems.length > 0 || missingEvidenceIds.length > 0 || hasQuery ? (
        <SourceChips
          items={evidenceItems}
          missingIds={missingEvidenceIds}
          idPrefix={`dispatch-${contribution.contribution_id}`}
          rowClassName="nightwire-dispatch-src"
          trailing={
            hasQuery ? (
              <button
                type="button"
                className="nightwire-query-toggle"
                aria-expanded={queryOpen}
                aria-controls={queryOpen ? queryBlockId : undefined}
                onClick={onToggleQuery}
              >
                {queryOpen ? "Hide query" : "Show query"}
              </button>
            ) : null
          }
        />
      ) : null}

      {hasQuery && queryOpen ? (
        <pre id={queryBlockId} className="nightwire-query-block">
          {queryText}
        </pre>
      ) : null}
    </article>
  );
}

interface DispatchCardProps {
  readonly contribution: WireContribution;
  readonly participant: WireParticipant | undefined;
  readonly evidenceItems: readonly WireEvidenceItem[];
  readonly missingEvidenceIds: readonly string[];
  readonly staggerMs: number;
}

function DispatchCard({
  contribution,
  participant,
  evidenceItems,
  missingEvidenceIds,
  staggerMs,
}: DispatchCardProps) {
  const [queryOpen, setQueryOpen] = useState(false);

  const handleToggleQuery = () => {
    setQueryOpen((previous) => !previous);
  };

  return (
    <DispatchCardView
      contribution={contribution}
      participant={participant}
      evidenceItems={evidenceItems}
      missingEvidenceIds={missingEvidenceIds}
      staggerMs={staggerMs}
      queryOpen={queryOpen}
      onToggleQuery={handleToggleQuery}
    />
  );
}

export function DispatchStack({
  dispatches,
  participants = [],
  evidence = [],
  counts = null,
  filterAgent = null,
  isConvening = false,
  staggerMode = "quiet",
  threadSummary = null,
  threadExpanded,
  onToggleThreadExpand,
}: DispatchStackProps) {
  const dispatchRows = dispatches.filter((contribution) => contribution.kind === "dispatch");

  const totalFiled = counts ? counts.dispatches : dispatchRows.length;
  const totalDissent = counts
    ? counts.dissent_items
    : dispatchRows.filter((contribution) => Boolean(contribution.dissent)).length;
  const dissentWord = totalDissent === 1 ? "dissent" : "dissents";

  const visibleRows = filterAgent
    ? dispatchRows.filter((contribution) =>
        matchesAgentFilter(
          contribution,
          resolveParticipant(contribution, participants),
          filterAgent,
        ),
      )
    : dispatchRows;

  const useCollapsibleThread = Boolean(
    threadSummary && !filterAgent && dispatchRows.length > 0,
  );
  const resolvedTurnId = threadSummary?.turn_id ?? "";
  const isThreadExpanded = !useCollapsibleThread
    ? true
    : threadExpanded !== undefined
      ? threadExpanded
      : !(threadSummary?.default_collapsed ?? false);
  const threadPanelId = resolvedTurnId
    ? `nightwire-thread-panel-${resolvedTurnId}`
    : "nightwire-thread-panel";

  const renderDispatchSection = () => (
    <section
      className="nightwire-dispatch-stack"
      aria-label="Dispatches filed"
      aria-live="polite"
    >
      {visibleRows.length === 0 ? (
        <div className="nightwire-dispatch-empty">
          {dispatchRows.length === 0
            ? isConvening
              ? "The desk is reading…"
              : "No dispatches filed yet."
            : "No dispatches filed by this specialist in the current thread."}
        </div>
      ) : (
        visibleRows.map((contribution, index) => {
          const participant = resolveParticipant(contribution, participants);
          const { items: evidenceItems, missingIds: missingEvidenceIds } = resolveEvidenceForIds(
            contribution.evidence_ids,
            evidence,
          );
          const staggerMs = staggerMode === "convene" ? 140 + index * 180 : index * 60;
          return (
            <DispatchCard
              key={contribution.contribution_id}
              contribution={contribution}
              participant={participant}
              evidenceItems={evidenceItems}
              missingEvidenceIds={missingEvidenceIds}
              staggerMs={staggerMs}
            />
          );
        })
      )}
    </section>
  );

  return (
    <>
      <div className={useCollapsibleThread ? "nightwire-sr-only" : "nightwire-stack-head"}>
        <span className="nightwire-micro">Specialist replies</span>
        <span className="nightwire-micro">
          {totalFiled} filed · {totalDissent} {dissentWord}
        </span>
      </div>

      {useCollapsibleThread && threadSummary ? (
        <div
          className="nightwire-thread-wrap"
          data-collapsed-thread="true"
          data-turn-id={threadSummary.turn_id}
          data-thread-expanded={isThreadExpanded ? "true" : "false"}
        >
          <button
            type="button"
            className="nightwire-thread-bar"
            data-testid="nightwire-thread-toggle"
            data-turn-id={threadSummary.turn_id}
            aria-expanded={isThreadExpanded}
            aria-controls={isThreadExpanded ? threadPanelId : undefined}
            onClick={(event) => {
              const trigger = event.currentTarget;
              onToggleThreadExpand?.(threadSummary.turn_id);
              if (!isThreadExpanded) {
                requestAnimationFrame(() => trigger.scrollIntoView?.({ block: "start" }));
              }
            }}
          >
            <span className="nightwire-thread-bar-left">
              {threadSummary.participant_marks.length > 0 ? (
                <span className="nightwire-sigil-stack" aria-hidden="true">
                  {threadSummary.participant_marks.map((mark) => (
                    <span
                      key={mark.principal_id}
                      className={
                        mark.dissent
                          ? "nightwire-sigil is-sm is-dissent"
                          : "nightwire-sigil is-sm"
                      }
                      title={mark.callsign}
                      data-participant-mark={mark.mark}
                      data-mark-dissent={mark.dissent ? "true" : "false"}
                    >
                      <BotAvatar size={24} principalId={mark.principal_id} displayName={mark.callsign} />
                    </span>
                  ))}
                </span>
              ) : null}
              <span className="nightwire-thread-count">{threadSummary.summary_label}</span>
              {threadSummary.convened_display ? (
                <span className="nightwire-micro">{threadSummary.convened_display}</span>
              ) : null}
              {threadSummary.dissent_count > 0 ? (
                <span className="nightwire-thread-dissent">
                  {threadSummary.dissent_count}{" "}
                  {threadSummary.dissent_count === 1 ? "dissent" : "dissents"}
                </span>
              ) : null}
            </span>
            <ChevronIcon size={15} direction={isThreadExpanded ? "up" : "down"} />
          </button>

          {isThreadExpanded ? (
            <div id={threadPanelId} className="nightwire-thread-panel">
              {renderDispatchSection()}
            </div>
          ) : null}
        </div>
      ) : (
        renderDispatchSection()
      )}
    </>
  );
}
