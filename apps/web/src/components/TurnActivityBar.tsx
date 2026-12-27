import { useId, useState } from "react";
import type { CSSProperties, ReactNode } from "react";

import { BotAvatar, type BotCharacterId } from "./BotAvatar";
import {
  HandoffCard,
  type HandoffCardData,
  type HandoffPrincipalSummary,
} from "./HandoffCard";

export interface ThreadParticipantMark {
  readonly principal_id: string;
  readonly callsign: string;
  readonly mark: string;
  readonly dissent: boolean;
}

export interface CollapsedThreadSummary {
  readonly turn_id: string;
  readonly trigger_contribution_id: string;
  readonly synthesis_contribution_id?: string | null;
  readonly briefing_artifact_id?: string | null;
  readonly participant_marks: readonly ThreadParticipantMark[];
  readonly reply_count: number;
  readonly handoff_count: number;
  readonly dissent_count: number;
  readonly wall_time_ms?: number | null;
  readonly convened_display?: string | null;
  readonly summary_label: string;
  readonly status: TurnActivityStatus;
  readonly default_collapsed: boolean;
  readonly dispatch_contribution_ids: readonly string[];
}

export type TurnActivityStatus =
  | "queued"
  | "running"
  | "awaiting_approval"
  | "complete"
  | "partial"
  | "failed"
  | "cancelled";

export type TurnBotRunStatus =
  | "queued"
  | "running"
  | "awaiting_approval"
  | "completed"
  | "failed"
  | "timed_out"
  | "cancelled"
  | "rejected_stale_generation";

export type TurnMissingReason =
  | "cancelled"
  | "failed"
  | "timed_out"
  | "removed"
  | "budget_exceeded"
  | "approval_denied"
  | "unavailable";

export interface TurnMissingContribution {
  readonly principal_id: string;
  readonly display_name: string;
  readonly reason: TurnMissingReason;
  readonly detail: string;
}

export interface TurnBotRun {
  readonly run_id: string;
  readonly turn_id: string;
  readonly room_id: string;
  readonly bot_principal_id: string;
  readonly bot_display_name: string;
  readonly status: TurnBotRunStatus;
  readonly revision: number;
  readonly execution_generation: number;
  readonly queue_position?: number | null;
  readonly parent_run_id?: string | null;
  readonly hop_depth: number;
  readonly input_cutoff_seq: number;
  readonly contribution_id?: string | null;
  readonly failure_reason?: string | null;
  readonly tool_calls_used: number;
  readonly tokens_used: number;
  readonly started_at?: string | null;
  readonly completed_at?: string | null;
  readonly created_at: string;
}

export interface TurnActivityBudgetUsage {
  readonly bot_replies_used: number;
  readonly max_bot_replies: number;
  readonly max_hop_depth_used: number;
  readonly max_handoff_hops: number;
  readonly runs_used: number;
  readonly max_runs: number;
  readonly tool_calls_used: number;
  readonly max_tool_calls: number;
  readonly tokens_used: number;
  readonly token_budget: number;
  readonly elapsed_ms: number;
  readonly run_timeout_seconds: number;
}

export interface TurnActivityData {
  readonly turn_id: string;
  readonly room_id: string;
  readonly revision: number;
  readonly initiator_principal_id: string;
  readonly trigger_contribution_id: string;
  readonly root_contribution_id: string;
  readonly status: TurnActivityStatus;
  readonly input_cutoff_seq: number;
  readonly policy_revision: number;
  readonly roster_revision: number;
  readonly planned_bot_principal_ids: readonly string[];
  readonly runs: readonly TurnBotRun[];
  readonly handoffs: readonly HandoffCardData[];
  readonly missing_contributions: readonly TurnMissingContribution[];
  readonly budget_usage: TurnActivityBudgetUsage;
  readonly coordinator_synthesis_contribution_id?: string | null;
  readonly created_at: string;
  readonly updated_at: string;
  readonly settled_at?: string | null;
  /** Parallel wall-clock duration in milliseconds provided by the server (never summed client-side). */
  readonly wall_time_ms?: number | null;
  /** Server-formatted convening summary label rendered verbatim on the collapsed thread bar. */
  readonly convened_display?: string | null;
  readonly thread_summary?: CollapsedThreadSummary;
}

export interface TurnActivityBarProps {
  readonly turn: TurnActivityData;
  readonly canCancel?: boolean;
  readonly cancellingTurnId?: string | null;
  readonly cancellingRunIds?: ReadonlySet<string>;
  readonly onStopBranch?: (runId: string, turnId: string) => void;
  readonly onCancelTurn?: (turnId: string) => void;
  readonly showHandoffs?: boolean;
  readonly participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>;
  readonly onSelectMessage?: (contributionId: string) => void;
  readonly onSelectResult?: (contributionId: string) => void;
  /** Render behind a Slack-style collapsed summary bar (defaults to true when turn.thread_summary is present). */
  readonly collapsible?: boolean;
  /** Controlled expanded state for preserving manual expand toggles across SSE/turn updates (D001). */
  readonly expanded?: boolean;
  readonly onToggleExpand?: (turnId: string) => void;
  /** Tucked specialist dispatch contributions and interleaved handoffs rendered inside the expanded amber rail. */
  readonly threadContent?: ReactNode;
  readonly threadReplyCount?: number;
  readonly threadHandoffCount?: number;
  readonly threadDissentCount?: number;
  /** When a presentation display filter is active, show filtered summary counts instead of unfiltered server counts. */
  readonly displayFilterActive?: boolean;
  /** Compact Slack/Discord/Telegram inline status row for direct 1-on-1 bot turns. */
  readonly compactChat?: boolean;
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
}

const CONTAINER_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-compact)",
};

const COLLAPSED_WRAP_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "8px",
  color: "var(--nw-bone)",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-compact)",
  minWidth: 0,
};

const THREAD_BAR_ROW_STYLE: CSSProperties = {
  display: "flex",
  alignItems: "stretch",
  gap: "6px",
  minWidth: 0,
};

const THREAD_BAR_BUTTON_STYLE: CSSProperties = {
  flex: "1 1 auto",
  minWidth: 0,
  minHeight: "36px",
  padding: "7px 10px",
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "8px",
  textAlign: "left",
  cursor: "pointer",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-note)",
};

const THREAD_BAR_LEFT_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  gap: "8px",
  minWidth: 0,
};

const SIGIL_STACK_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: "3px",
  flexShrink: 0,
};

const SIGIL_MARK_STYLE: CSSProperties = {
  width: "20px",
  height: "20px",
  display: "inline-flex",
  alignItems: "center",
  justifyContent: "center",
  backgroundColor: "var(--nw-mark-bg, var(--nw-rail-bg, #141009))",
  color: "var(--nw-bone-2)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  fontWeight: 600,
  lineHeight: 1,
};

const SIGIL_MARK_DISSENT_STYLE: CSSProperties = {
  ...SIGIL_MARK_STYLE,
  color: "var(--nw-dissent-red)",
  border: "1px solid var(--nw-dissent-border, var(--nw-dissent-red, #F07A64))",
  backgroundColor: "var(--nw-dissent-tint)",
};

const THREAD_PANEL_STYLE: CSSProperties = {
  marginLeft: "10px",
  paddingLeft: "14px",
  borderLeft: "2px solid var(--nw-amber)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
};

const HEADER_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  borderBottom: "1px solid var(--nw-hairline)",
  paddingBottom: "var(--nw-space-xs)",
};

const RUN_LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  padding: 0,
  display: "flex",
  flexDirection: "column",
  gap: "6px",
};

const RUN_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  padding: "6px 8px",
  backgroundColor: "var(--nw-card-bg)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
};

const STOP_BRANCH_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  color: "var(--nw-amber)",
  border: "1px solid var(--nw-hairline-amber)",
  borderRadius: "var(--nw-radius)",
  padding: "3px 8px",
  minHeight: "28px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const CANCEL_TURN_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  color: "var(--nw-dissent-red)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  padding: "4px 10px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
  flexShrink: 0,
};

const MISSING_BOX_STYLE: CSSProperties = {
  border: "1px solid var(--nw-hairline-amber)",
  backgroundColor: "var(--nw-dissent-tint)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-sm)",
  display: "flex",
  flexDirection: "column",
  gap: "4px",
};

const ACTIVE_TURN_STATUSES: ReadonlySet<TurnActivityStatus> = new Set([
  "queued",
  "running",
  "awaiting_approval",
]);

const ACTIVE_RUN_STATUSES: ReadonlySet<TurnBotRunStatus> = new Set([
  "queued",
  "running",
  "awaiting_approval",
]);

function formatTurnStatus(status: TurnActivityStatus): string {
  switch (status) {
    case "queued":
      return "Queued";
    case "running":
      return "Running";
    case "awaiting_approval":
      return "Awaiting approval";
    case "complete":
      return "Complete";
    case "partial":
      return "Partial";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
  }
}

function formatRunStatus(status: TurnBotRunStatus): string {
  switch (status) {
    case "queued":
      return "Queued";
    case "running":
      return "Running";
    case "awaiting_approval":
      return "Awaiting approval";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    case "timed_out":
      return "Timed out";
    case "cancelled":
      return "Cancelled";
    case "rejected_stale_generation":
      return "Rejected (stale generation)";
  }
}

function formatMissingReason(reason: TurnMissingReason): string {
  switch (reason) {
    case "cancelled":
      return "Cancelled";
    case "failed":
      return "Failed";
    case "timed_out":
      return "Timed out";
    case "removed":
      return "Removed";
    case "budget_exceeded":
      return "Budget exceeded";
    case "approval_denied":
      return "Approval denied";
    case "unavailable":
      return "Unavailable";
  }
}

function turnStatusColor(status: TurnActivityStatus): string {
  switch (status) {
    case "complete":
      return "var(--nw-positive-green)";
    case "failed":
      return "var(--nw-dissent-red)";
    case "cancelled":
      return "var(--nw-dim)";
    case "partial":
    case "awaiting_approval":
    case "running":
    case "queued":
      return "var(--nw-amber)";
  }
}

function isTurnActive(status: TurnActivityStatus): boolean {
  return ACTIVE_TURN_STATUSES.has(status);
}

function isRunActive(run: TurnBotRun): boolean {
  return ACTIVE_RUN_STATUSES.has(run.status);
}

/**
 * Formats a single server-provided parallel wall-clock duration in ms cleanly.
 * Never sums individual bot run latencies.
 */
function formatWallTimeMs(wallTimeMs: number | null | undefined): string | null {
  if (typeof wallTimeMs !== "number" || !Number.isFinite(wallTimeMs) || wallTimeMs < 0) {
    return null;
  }
  if (wallTimeMs < 100) {
    return `${Math.round(wallTimeMs)}ms`;
  }
  return `${(wallTimeMs / 1000).toFixed(1)}s`;
}

function resolveConvenedLabel(
  turn: TurnActivityData,
  summary: CollapsedThreadSummary | undefined,
): string | null {
  if (summary?.convened_display && summary.convened_display.trim().length > 0) {
    return summary.convened_display.trim();
  }
  if (turn.convened_display && turn.convened_display.trim().length > 0) {
    return turn.convened_display.trim();
  }
  const formatted = formatWallTimeMs(summary?.wall_time_ms ?? turn.wall_time_ms);
  return formatted ? `Convened in ${formatted}` : null;
}

function resolveParticipantMarks(
  turn: TurnActivityData,
  summary: CollapsedThreadSummary | undefined,
  participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>,
): readonly ThreadParticipantMark[] {
  if (summary && summary.participant_marks.length > 0) {
    return summary.participant_marks;
  }
  const seen = new Set<string>();
  const marks: ThreadParticipantMark[] = [];
  for (const run of turn.runs) {
    if (seen.has(run.bot_principal_id)) {
      continue;
    }
    seen.add(run.bot_principal_id);
    const label = run.bot_display_name.trim() || run.bot_principal_id;
    marks.push({
      principal_id: run.bot_principal_id,
      callsign: label,
      mark: label.slice(0, 1).toUpperCase(),
      dissent: false,
    });
  }
  if (marks.length === 0) {
    for (const principalId of turn.planned_bot_principal_ids) {
      if (seen.has(principalId)) {
        continue;
      }
      seen.add(principalId);
      const participant =
        participantsById && Object.hasOwn(participantsById, principalId)
          ? participantsById[principalId]
          : undefined;
      const label = participant?.display_name?.trim() || principalId;
      marks.push({
        principal_id: principalId,
        callsign: label,
        mark: label.slice(0, 1).toUpperCase(),
        dissent: false,
      });
    }
  }
  return marks;
}

function formatLiveThreadProgress(
  turn: TurnActivityData,
  participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>,
): string {
  const total = Math.max(turn.runs.length, turn.planned_bot_principal_ids.length);
  const completedCount = turn.runs.filter((run) => run.status === "completed").length;
  const runningNames = turn.runs
    .filter((run) => run.status === "running")
    .map((run) => run.bot_display_name);
  const awaitingNames = turn.runs
    .filter((run) => run.status === "awaiting_approval")
    .map((run) => run.bot_display_name);
  const queuedNames = turn.runs
    .filter((run) => run.status === "queued")
    .map((run) => run.bot_display_name);

  if (total === 0) {
    return formatTurnStatus(turn.status);
  }

  const parts: string[] = [];
  if (completedCount > 0) {
    parts.push(`${completedCount}/${total} filed`);
  }
  if (runningNames.length > 0) {
    parts.push(
      completedCount > 0
        ? `${runningNames.join(", ")} running`
        : `${runningNames.length}/${total} running · ${runningNames.join(", ")}`,
    );
  }
  if (awaitingNames.length > 0) {
    parts.push(`${awaitingNames.join(", ")} awaiting approval`);
  }
  if (runningNames.length === 0 && awaitingNames.length === 0 && queuedNames.length > 0) {
    parts.push(
      completedCount > 0
        ? `${queuedNames.join(", ")} queued`
        : `${queuedNames.length}/${total} queued · ${queuedNames.join(", ")}`,
    );
  }
  if (parts.length > 0) {
    return parts.join(" · ");
  }

  const plannedNames = turn.planned_bot_principal_ids.map((id) => {
    const found =
      participantsById && Object.hasOwn(participantsById, id) ? participantsById[id] : undefined;
    return found?.display_name ?? id;
  });
  return `${formatTurnStatus(turn.status)} · ${plannedNames.join(", ")}`;
}

function buildFallbackSettledLabel(
  turn: TurnActivityData,
  replyCount: number,
  handoffCount?: number,
  displayFilterActive = false,
): string {
  const effectiveReplies = displayFilterActive
    ? replyCount
    : Math.max(replyCount, turn.budget_usage.bot_replies_used);
  const replyText = `${effectiveReplies} specialist ${effectiveReplies === 1 ? "reply" : "replies"}`;
  const effectiveHandoffs = handoffCount !== undefined ? handoffCount : turn.handoffs.length;
  if (effectiveHandoffs > 0) {
    return `${replyText} + ${effectiveHandoffs} ${effectiveHandoffs === 1 ? "handoff" : "handoffs"}`;
  }
  return replyText;
}

export interface TurnActivityBarViewProps extends TurnActivityBarProps {
  readonly panelId: string;
  readonly manualExpanded: boolean | null;
  readonly onToggle: () => void;
}

export function TurnActivityBarView({
  turn,
  canCancel = true,
  cancellingTurnId = null,
  cancellingRunIds,
  onStopBranch,
  onCancelTurn,
  showHandoffs = false,
  participantsById,
  onSelectMessage,
  onSelectResult,
  collapsible,
  expanded,
  threadContent,
  threadReplyCount = 0,
  threadHandoffCount,
  threadDissentCount = 0,
  displayFilterActive = false,
  compactChat = false,
  botAvatarByPrincipalId,
  panelId,
  manualExpanded,
  onToggle,
}: TurnActivityBarViewProps) {
  const summary = turn.thread_summary;
  const isCollapsible = collapsible ?? Boolean(summary);
  const defaultExpanded = summary?.default_collapsed === false;
  const isExpanded =
    expanded !== undefined ? expanded : manualExpanded !== null ? manualExpanded : defaultExpanded;

  const statusLabel = formatTurnStatus(turn.status);
  const statusColor = turnStatusColor(turn.status);
  const turnActive = isTurnActive(turn.status);
  const isCancellingTurn = cancellingTurnId === turn.turn_id;

  const renderRunList = () =>
    turn.runs.length > 0 ? (
      <ul style={RUN_LIST_STYLE} aria-label="Turn bot branches">
        {turn.runs.map((run) => {
          const runActive = isRunActive(run);
          const isStoppingRun = Boolean(cancellingRunIds?.has(run.run_id));
          const runStatusLabel = formatRunStatus(run.status);

          return (
            <li
              key={run.run_id}
              style={RUN_ROW_STYLE}
              data-run-id={run.run_id}
              data-run-status={run.status}
            >
              <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: "8px" }}>
                <strong style={{ color: "var(--nw-bone)" }}>{run.bot_display_name}</strong>
                <span
                  style={{
                    fontFamily: "var(--nw-font-mono)",
                    fontSize: "var(--nw-size-label)",
                    color:
                      run.status === "completed"
                        ? "var(--nw-positive-green)"
                        : run.status === "failed" ||
                            run.status === "timed_out" ||
                            run.status === "rejected_stale_generation"
                          ? "var(--nw-dissent-red)"
                          : run.status === "cancelled"
                            ? "var(--nw-dim)"
                            : "var(--nw-amber)",
                  }}
                >
                  {runStatusLabel}
                </span>
                {run.queue_position !== undefined &&
                run.queue_position !== null &&
                run.status === "queued" ? (
                  <span
                    style={{
                      fontFamily: "var(--nw-font-mono)",
                      fontSize: "var(--nw-size-label)",
                      color: "var(--nw-dim)",
                    }}
                  >
                    Queue #{run.queue_position}
                  </span>
                ) : null}
                {run.hop_depth > 0 ? (
                  <span
                    style={{
                      fontFamily: "var(--nw-font-mono)",
                      fontSize: "var(--nw-size-label)",
                      color: "var(--nw-micro)",
                    }}
                  >
                    Handoff hop {run.hop_depth}
                  </span>
                ) : null}
                {run.failure_reason ? (
                  <span style={{ color: "var(--nw-dissent-ink)", fontSize: "var(--nw-size-note)" }}>
                    — {run.failure_reason}
                  </span>
                ) : null}
              </div>

              {canCancel && runActive && onStopBranch ? (
                <button
                  type="button"
                  style={STOP_BRANCH_BUTTON_STYLE}
                  disabled={isStoppingRun || isCancellingTurn}
                  aria-busy={isStoppingRun || undefined}
                  aria-label={`Stop branch for ${run.bot_display_name}`}
                  onClick={() => onStopBranch(run.run_id, turn.turn_id)}
                >
                  {isStoppingRun ? "Stopping…" : "Stop Branch"}
                </button>
              ) : null}
            </li>
          );
        })}
      </ul>
    ) : null;

  const renderMissingVoices = () =>
    turn.missing_contributions.length > 0 ? (
      <div
        style={MISSING_BOX_STYLE}
        role="status"
        aria-label="Missing voices"
        data-missing-voices="true"
      >
        <span
          style={{
            fontFamily: "var(--nw-font-mono)",
            fontSize: "var(--nw-size-label)",
            textTransform: "uppercase",
            letterSpacing: "0.08em",
            color: "var(--nw-amber)",
          }}
        >
          Missing voices ({turn.missing_contributions.length})
        </span>
        <ul style={{ margin: 0, paddingLeft: "18px", fontSize: "var(--nw-size-note)" }}>
          {turn.missing_contributions.map((missing) => (
            <li key={`${missing.principal_id}-${missing.reason}`}>
              <strong>{missing.display_name}</strong> ({formatMissingReason(missing.reason)}):{" "}
              {missing.detail}
            </li>
          ))}
        </ul>
      </div>
    ) : null;

  const renderHandoffs = () =>
    showHandoffs && turn.handoffs.length > 0 ? (
      <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)" }}>
        {turn.handoffs.map((handoff) => (
          <HandoffCard
            key={handoff.handoff_id}
            handoff={handoff}
            maxHandoffHops={turn.budget_usage.max_handoff_hops}
            idPrefix={`turn-${turn.turn_id}`}
            participantsById={participantsById}
            onSelectMessage={onSelectMessage}
            onSelectResult={onSelectResult}
          />
        ))}
      </div>
    ) : null;

  if (isCollapsible) {
    const marks = resolveParticipantMarks(turn, summary, participantsById);
    const liveProgress = turnActive ? formatLiveThreadProgress(turn, participantsById) : null;
    const summaryLabel =
      !displayFilterActive && summary?.summary_label && summary.summary_label.trim().length > 0
        ? summary.summary_label.trim()
        : buildFallbackSettledLabel(turn, threadReplyCount, threadHandoffCount, displayFilterActive);
    const convenedLabel = !turnActive ? resolveConvenedLabel(turn, summary) : null;
    const dissentCount =
      !displayFilterActive && summary ? summary.dissent_count : threadDissentCount;
    const showNonCompleteStatusBadge = !turnActive && turn.status !== "complete";
    const showRunDetailsInsidePanel =
      turnActive || turn.runs.some((run) => run.status !== "completed");

    return (
      <section
        role="region"
        aria-label={`Specialist thread ${turn.turn_id} (${statusLabel})`}
        data-turn-id={turn.turn_id}
        data-turn-status={turn.status}
        data-collapsed-thread="true"
        data-thread-expanded={isExpanded ? "true" : "false"}
        style={COLLAPSED_WRAP_STYLE}
      >
        <div style={THREAD_BAR_ROW_STYLE}>
          <button
            type="button"
            aria-expanded={isExpanded}
            aria-controls={isExpanded ? panelId : undefined}
            data-testid={`thread-toggle-${turn.turn_id}`}
            onClick={onToggle}
            style={{
              ...THREAD_BAR_BUTTON_STYLE,
              borderColor: isExpanded ? "var(--nw-hairline-amber)" : "var(--nw-hairline)",
            }}
          >
            <span style={THREAD_BAR_LEFT_STYLE}>
              {marks.length > 0 ? (
                <span style={SIGIL_STACK_STYLE} aria-hidden="true">
                  {marks.map((mark) => (
                    <span
                      key={mark.principal_id}
                      title={mark.callsign}
                      data-participant-mark={mark.mark}
                      data-mark-dissent={mark.dissent ? "true" : "false"}
                      style={mark.dissent ? SIGIL_MARK_DISSENT_STYLE : SIGIL_MARK_STYLE}
                    >
                      {mark.mark}
                    </span>
                  ))}
                </span>
              ) : null}

              {turnActive ? (
                <>
                  <span
                    data-thread-live-progress="true"
                    style={{
                      fontFamily: "var(--nw-font-mono)",
                      fontSize: "var(--nw-size-note)",
                      color: "var(--nw-bone)",
                      fontWeight: 500,
                    }}
                  >
                    {liveProgress}
                  </span>
                  <span
                    data-turn-status-label={turn.status}
                    style={{
                      fontFamily: "var(--nw-font-mono)",
                      fontSize: "var(--nw-size-label)",
                      letterSpacing: "0.06em",
                      textTransform: "uppercase",
                      color: statusColor,
                      border: `1px solid ${statusColor}`,
                      padding: "1px 6px",
                    }}
                  >
                    {statusLabel}
                  </span>
                </>
              ) : (
                <>
                  <span
                    data-thread-summary-label="true"
                    style={{
                      fontFamily: "var(--nw-font-ui)",
                      fontSize: "var(--nw-size-compact)",
                      fontWeight: 600,
                      color: "var(--nw-bone)",
                    }}
                  >
                    {summaryLabel}
                  </span>

                  {convenedLabel ? (
                    <span
                      data-thread-wall-time="true"
                      style={{
                        fontFamily: "var(--nw-font-mono)",
                        fontSize: "var(--nw-size-label)",
                        color: "var(--nw-dim)",
                      }}
                    >
                      · {convenedLabel}
                    </span>
                  ) : null}

                  {dissentCount > 0 ? (
                    <span
                      data-thread-dissent-badge="true"
                      style={{
                        fontFamily: "var(--nw-font-mono)",
                        fontSize: "var(--nw-size-label)",
                        letterSpacing: "0.06em",
                        textTransform: "uppercase",
                        color: "var(--nw-dissent-red)",
                        border: "1px solid var(--nw-dissent-flag-border, var(--nw-dissent-red, #F07A64))",
                        backgroundColor: "var(--nw-dissent-tint)",
                        padding: "1px 6px",
                        fontWeight: 600,
                      }}
                    >
                      {dissentCount} DISSENT
                    </span>
                  ) : null}

                  {showNonCompleteStatusBadge ? (
                    <span
                      data-turn-status-label={turn.status}
                      style={{
                        fontFamily: "var(--nw-font-mono)",
                        fontSize: "var(--nw-size-label)",
                        letterSpacing: "0.06em",
                        textTransform: "uppercase",
                        color: statusColor,
                        border: `1px solid ${statusColor}`,
                        padding: "1px 6px",
                      }}
                    >
                      {statusLabel}
                    </span>
                  ) : null}
                </>
              )}
            </span>

            <span
              data-thread-toggle-cta="true"
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                letterSpacing: "0.08em",
                textTransform: "uppercase",
                color: "var(--nw-amber)",
                whiteSpace: "nowrap",
              }}
            >
              {isExpanded ? "HIDE THREAD ▾" : "VIEW THREAD ▸"}
            </span>
          </button>

          {canCancel && turnActive && onCancelTurn ? (
            <button
              type="button"
              style={CANCEL_TURN_BUTTON_STYLE}
              disabled={isCancellingTurn}
              aria-busy={isCancellingTurn || undefined}
              aria-label={`Cancel turn ${turn.turn_id}`}
              onClick={() => onCancelTurn(turn.turn_id)}
            >
              {isCancellingTurn ? "Cancelling…" : "Cancel Turn"}
            </button>
          ) : null}
        </div>

        {turnActive && liveProgress ? (
          <span
            className="nw-sr-only"
            role="status"
            aria-live="polite"
            data-thread-live-region={turn.turn_id}
          >
            Specialist thread {turn.turn_id}: {liveProgress}
          </span>
        ) : null}

        {isExpanded ? (
          <div
            id={panelId}
            role="region"
            aria-label={`Specialist thread replies for ${turn.turn_id}`}
            data-testid={`thread-panel-${turn.turn_id}`}
            style={THREAD_PANEL_STYLE}
          >
            {showRunDetailsInsidePanel ? renderRunList() : null}
            {renderMissingVoices()}
            {threadContent}
            {renderHandoffs()}
          </div>
        ) : null}
      </section>
    );
  }

  if (compactChat && !isCollapsible) {
    const primaryRun = turn.runs[0];
    const botId = primaryRun?.bot_principal_id ?? turn.planned_bot_principal_ids[0];
    const botName =
      primaryRun?.bot_display_name ??
      (botId && participantsById && Object.hasOwn(participantsById, botId)
        ? participantsById[botId]?.display_name
        : undefined) ??
      "Bot";
    const missing = turn.missing_contributions[0];
    const failureText = missing?.detail ?? primaryRun?.failure_reason ?? null;
    const isError =
      turn.status === "failed" ||
      turn.status === "partial" ||
      turn.status === "cancelled";

    return (
      <section
        role="region"
        aria-label={`Turn activity ${turn.turn_id} (${statusLabel})`}
        data-turn-id={turn.turn_id}
        data-turn-status={turn.status}
        data-compact-chat-turn="true"
        className={`tq-compact-turn${isError ? " is-error" : ""}`}
      >
        <div className="tq-compact-turn-main">
          {botId ? (
            <BotAvatar
              principalId={botId}
              displayName={botName}
              characterId={botAvatarByPrincipalId?.[botId]}
              size={24}
            />
          ) : null}
          {turnActive ? (
            <span className="tq-compact-turn-text" aria-live="polite">
              <strong>{botName}</strong>{" "}
              {turn.status === "awaiting_approval"
                ? "is awaiting approval…"
                : turn.status === "queued"
                  ? "is queued…"
                  : "is thinking…"}
            </span>
          ) : (
            <span className="tq-compact-turn-text">
              <strong>{botName}</strong>
              {failureText ? ` — ${failureText}` : ` (${statusLabel.toLowerCase()})`}
            </span>
          )}
          <span
            className="tq-compact-turn-badge"
            style={{ color: statusColor, borderColor: statusColor }}
            data-turn-status-label={turn.status}
          >
            {statusLabel}
          </span>
        </div>

        {canCancel && turnActive && onCancelTurn ? (
          <button
            type="button"
            style={CANCEL_TURN_BUTTON_STYLE}
            disabled={isCancellingTurn}
            aria-busy={isCancellingTurn || undefined}
            aria-label={`Cancel turn ${turn.turn_id}`}
            onClick={() => onCancelTurn(turn.turn_id)}
          >
            {isCancellingTurn ? "Cancelling…" : "Stop"}
          </button>
        ) : null}
      </section>
    );
  }

  return (
    <section
      role="region"
      aria-label={`Turn activity ${turn.turn_id} (${statusLabel})`}
      data-turn-id={turn.turn_id}
      data-turn-status={turn.status}
      style={CONTAINER_STYLE}
    >
      <div style={HEADER_STYLE}>
        <div style={{ display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
          <span
            style={{
              fontFamily: "var(--nw-font-mono)",
              fontSize: "var(--nw-size-label)",
              letterSpacing: "0.08em",
              textTransform: "uppercase",
              color: statusColor,
              border: `1px solid ${statusColor}`,
              padding: "1px 6px",
            }}
            aria-live="polite"
            data-turn-status-label={turn.status}
          >
            {statusLabel}
          </span>
          <span
            style={{
              fontFamily: "var(--nw-font-mono)",
              fontSize: "var(--nw-size-label)",
              color: "var(--nw-dim)",
            }}
          >
            Replies {turn.budget_usage.bot_replies_used}/{turn.budget_usage.max_bot_replies} · Hops{" "}
            {turn.budget_usage.max_hop_depth_used}/{turn.budget_usage.max_handoff_hops} · Runs{" "}
            {turn.budget_usage.runs_used}/{turn.budget_usage.max_runs}
          </span>
        </div>

        {canCancel && turnActive && onCancelTurn ? (
          <button
            type="button"
            style={CANCEL_TURN_BUTTON_STYLE}
            disabled={isCancellingTurn}
            aria-busy={isCancellingTurn || undefined}
            aria-label={`Cancel turn ${turn.turn_id}`}
            onClick={() => onCancelTurn(turn.turn_id)}
          >
            {isCancellingTurn ? "Cancelling turn…" : "Cancel Turn"}
          </button>
        ) : null}
      </div>

      {renderRunList()}
      {renderMissingVoices()}
      {renderHandoffs()}
    </section>
  );
}

export function TurnActivityBar(props: TurnActivityBarProps) {
  const panelId = useId();
  // D001 + F09: honor server default_collapsed (defaulting to true) while preserving manual toggles across updates.
  const [manualExpanded, setManualExpanded] = useState<boolean | null>(null);

  const handleToggle = () => {
    if (props.onToggleExpand) {
      props.onToggleExpand(props.turn.turn_id);
      return;
    }
    setManualExpanded((prev) => {
      const current = prev !== null ? prev : props.turn.thread_summary?.default_collapsed === false;
      return !current;
    });
  };

  return (
    <TurnActivityBarView
      {...props}
      panelId={panelId}
      manualExpanded={manualExpanded}
      onToggle={handleToggle}
    />
  );
}
