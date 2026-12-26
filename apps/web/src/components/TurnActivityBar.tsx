import type { CSSProperties } from "react";

import {
  HandoffCard,
  type HandoffCardData,
  type HandoffPrincipalSummary,
} from "./HandoffCard";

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
  readonly created_at: string;
  readonly updated_at: string;
  readonly settled_at?: string | null;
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
}

const CONTAINER_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-compact)",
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
};

const STOP_BRANCH_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  color: "var(--nw-amber)",
  border: "1px solid var(--nw-hairline-amber)",
  padding: "3px 8px",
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
  padding: "3px 10px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const MISSING_BOX_STYLE: CSSProperties = {
  border: "1px solid var(--nw-hairline-amber)",
  backgroundColor: "var(--nw-dissent-tint)",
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

export function TurnActivityBar({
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
}: TurnActivityBarProps) {
  const statusLabel = formatTurnStatus(turn.status);
  const statusColor = turnStatusColor(turn.status);
  const turnActive = isTurnActive(turn.status);
  const isCancellingTurn = cancellingTurnId === turn.turn_id;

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

      {turn.runs.length > 0 ? (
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
      ) : null}

      {turn.missing_contributions.length > 0 ? (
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
      ) : null}

      {showHandoffs && turn.handoffs.length > 0 ? (
        <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)" }}>
          {turn.handoffs.map((handoff) => (
            <HandoffCard
              key={handoff.handoff_id}
              handoff={handoff}
              idPrefix={`turn-${turn.turn_id}`}
              participantsById={participantsById}
              onSelectMessage={onSelectMessage}
              onSelectResult={onSelectResult}
            />
          ))}
        </div>
      ) : null}
    </section>
  );
}
