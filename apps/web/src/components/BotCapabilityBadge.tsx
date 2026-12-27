import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties } from "react";

export type BadgeBotCapability =
  | "read_room_context"
  | "read_memory"
  | "read_documents"
  | "inspect_portfolio"
  | "deterministic_calculation"
  | "delegate_handoff"
  | "publish_contribution";

export type BadgeRuntimeBotRunStatus =
  | "queued"
  | "running"
  | "awaiting_approval"
  | "completed"
  | "failed"
  | "cancelled"
  | "timed_out"
  | "interrupted";

export interface BadgeProcessingDestination {
  readonly kind: "local" | "external" | "paid_api";
  readonly endpoint_id?: string | null;
  readonly destination_id?: string | null;
  readonly provider_id?: string | null;
}

export interface BadgeProcessingPolicy {
  readonly default_destination: BadgeProcessingDestination;
  readonly allowed_local_endpoints: readonly string[];
  readonly selected_external_destinations: readonly string[];
  readonly paid_api_opt_in: boolean;
  readonly paid_api_disabled_in_v1: true;
}

export interface BadgeEffectiveBotPermissions {
  readonly room_id: string;
  readonly policy_revision: number;
  readonly granted_capabilities: readonly BadgeBotCapability[];
  readonly denied_capabilities: readonly BadgeBotCapability[];
  readonly allowed_tool_ids: readonly string[];
  readonly effective_processing_policy: BadgeProcessingPolicy;
  readonly personal_resource_access_granted: boolean;
  readonly private_publish_permission_granted: boolean;
}

export interface BadgeBotVersionRecord {
  readonly bot_id: string;
  readonly version: number;
  readonly operator_principal_id: string;
  readonly display_name: string;
  readonly role: string;
  readonly instructions_summary: string;
  readonly instructions_digest: string;
  readonly harness_id: string;
  readonly model_selection: {
    readonly provider_alias: string;
    readonly model_id: string;
  };
  readonly declared_capabilities: readonly BadgeBotCapability[];
  readonly required_tools: readonly string[];
  readonly processing_policy: BadgeProcessingPolicy;
  readonly created_at: string;
}

export interface BadgeBotSummary {
  readonly bot_id: string;
  readonly principal_id: string;
  readonly status: "active" | "disabled";
  readonly current_version: number;
  readonly revision: number;
  readonly definition: BadgeBotVersionRecord;
  readonly effective_permissions?: BadgeEffectiveBotPermissions;
  readonly updated_at: string;
}

export interface BadgeRuntimeBotRun {
  readonly run_id: string;
  readonly bot_id: string;
  readonly status: BadgeRuntimeBotRunStatus;
  readonly revision: number;
  readonly execution_generation: number;
}

export interface BadgeCancelConflictNotice {
  readonly code: string;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export interface BotCapabilityBadgeProps {
  readonly bot: BadgeBotSummary;
  readonly activeRuns?: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly defaultExpanded?: boolean;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshState?: () => Promise<unknown> | void;
}

const CAPABILITY_LABELS: Readonly<Record<BadgeBotCapability, string>> = {
  read_room_context: "Read room context",
  read_memory: "Read memory",
  read_documents: "Read documents",
  inspect_portfolio: "Inspect portfolio",
  deterministic_calculation: "Deterministic calculation",
  delegate_handoff: "Delegate handoff",
  publish_contribution: "Publish contribution",
};

const CANCELLABLE_RUN_STATUSES: ReadonlySet<BadgeRuntimeBotRunStatus> = new Set([
  "queued",
  "running",
  "awaiting_approval",
]);

function formatDestination(destination: BadgeProcessingDestination): string {
  if (destination.kind === "local") {
    return destination.endpoint_id
      ? `Local (${destination.endpoint_id})`
      : "Local Anvil router";
  }
  if (destination.kind === "external") {
    return destination.destination_id
      ? `External (${destination.destination_id})`
      : "External destination";
  }
  return "Paid API (disabled in v1)";
}

const CARD_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  maxWidth: "100%",
  minWidth: 0,
  boxSizing: "border-box",
  overflowWrap: "anywhere",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

const HEADER_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
};

const CHIP_LIST_STYLE: CSSProperties = {
  margin: 0,
  padding: 0,
  listStyle: "none",
  display: "flex",
  flexWrap: "wrap",
  gap: "var(--nw-space-xs)",
};

const CHIP_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: "4px",
  padding: "2px 8px",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.03em",
};

const SECTION_LABEL_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.06em",
  textTransform: "uppercase",
  color: "var(--nw-dim)",
  marginBottom: "4px",
};

const TOGGLE_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-amber)",
  border: "1px solid var(--nw-hairline-amber)",
  borderRadius: "var(--nw-radius)",
  padding: "5px 10px",
  minHeight: "30px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.05em",
  cursor: "pointer",
};

const CANCEL_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-dissent-tint)",
  color: "var(--nw-dissent-red)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  padding: "5px 10px",
  minHeight: "32px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  fontWeight: 600,
  textTransform: "uppercase",
  letterSpacing: "0.05em",
  cursor: "pointer",
};

const RUN_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  padding: "var(--nw-space-sm)",
  backgroundColor: "var(--nw-rail-bg)",
  border: "1px solid var(--nw-hairline)",
};

interface BotCapabilityBadgeViewProps {
  readonly bot: BadgeBotSummary;
  readonly activeRuns: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly expanded: boolean;
  readonly headingId: string;
  readonly detailsId: string;
  readonly onToggleExpanded: () => void;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshState?: () => Promise<unknown> | void;
  readonly onRefreshButtonElement?: (node: HTMLButtonElement | null) => void;
}

function BotCapabilityBadgeView({
  bot,
  activeRuns,
  busyRunIds,
  cancelConflictByRunId,
  expanded,
  headingId,
  detailsId,
  onToggleExpanded,
  onCancelRun,
  onRefreshState,
  onRefreshButtonElement,
}: BotCapabilityBadgeViewProps) {
  const effective = bot.effective_permissions ?? null;
  const declaredDestination = formatDestination(bot.definition.processing_policy.default_destination);
  const effectiveDestination = effective
    ? formatDestination(effective.effective_processing_policy.default_destination)
    : null;

  const botRuns = activeRuns.filter((run) => run.bot_id === bot.bot_id);
  const cancellableRuns = botRuns.filter((run) => CANCELLABLE_RUN_STATUSES.has(run.status));

  return (
    <section
      aria-labelledby={headingId}
      data-bot-id={bot.bot_id}
      data-bot-status={bot.status}
      style={CARD_STYLE}
    >
      <header style={HEADER_STYLE}>
        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: "var(--nw-space-sm)" }}>
          <h3
            id={headingId}
            style={{
              margin: 0,
              fontFamily: "var(--nw-font-editorial)",
              fontSize: "var(--nw-size-dispatch-head)",
              fontWeight: 600,
              color: "var(--nw-bone)",
            }}
          >
            {bot.definition.display_name}
          </h3>
          <span
            style={{
              ...CHIP_STYLE,
              color: bot.status === "active" ? "var(--nw-positive-green)" : "var(--nw-dim)",
              border:
                bot.status === "active"
                  ? "1px solid var(--nw-positive-border)"
                  : "1px solid var(--nw-hairline)",
              backgroundColor: "var(--nw-rail-bg)",
            }}
          >
            <span aria-hidden="true">{bot.status === "active" ? "●" : "○"}</span>
            <span>{bot.status === "active" ? "Active" : "Disabled"}</span>
          </span>
          <span
            style={{
              ...CHIP_STYLE,
              color: "var(--nw-amber)",
              border: "1px solid var(--nw-hairline-amber)",
              backgroundColor: "var(--nw-panel-bg)",
            }}
          >
            <span aria-hidden="true">⌖</span>
            <span>{effectiveDestination ?? declaredDestination}</span>
          </span>
        </div>

        <button
          type="button"
          aria-expanded={expanded}
          aria-controls={detailsId}
          onClick={onToggleExpanded}
          style={TOGGLE_BUTTON_STYLE}
        >
          {expanded ? "Hide capabilities" : "Inspect capabilities"}
        </button>
      </header>

      <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
        {bot.definition.role} · <code>{bot.bot_id}</code> v{bot.current_version} · harness{" "}
        <code>{bot.definition.harness_id}</code> · model{" "}
        <code>{bot.definition.model_selection.model_id}</code>
      </p>

      {expanded ? (
        <div
          id={detailsId}
          style={{
            display: "flex",
            flexDirection: "column",
            gap: "var(--nw-space-md)",
            paddingTop: "var(--nw-space-sm)",
            borderTop: "1px solid var(--nw-hairline)",
          }}
        >
          <div>
            <div style={SECTION_LABEL_STYLE}>Processing destination</div>
            <p style={{ margin: 0, fontSize: "var(--nw-size-compact)", color: "var(--nw-bone)" }}>
              Declared default: <strong>{declaredDestination}</strong>
              {effectiveDestination ? (
                <>
                  {" · "}Effective in room: <strong>{effectiveDestination}</strong>
                </>
              ) : null}
              {" · "}Paid APIs disabled in v1
            </p>
          </div>

          <div>
            <div style={SECTION_LABEL_STYLE}>Declared capabilities</div>
            <ul style={CHIP_LIST_STYLE} aria-label="Declared capabilities">
              {bot.definition.declared_capabilities.map((capability) => (
                <li
                  key={capability}
                  style={{
                    ...CHIP_STYLE,
                    color: "var(--nw-bone)",
                    border: "1px solid var(--nw-hairline)",
                    backgroundColor: "var(--nw-rail-bg)",
                  }}
                >
                  {CAPABILITY_LABELS[capability]}
                </li>
              ))}
            </ul>
          </div>

          <div>
            <div style={SECTION_LABEL_STYLE}>Effective room permissions</div>
            {effective ? (
              <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-xs)" }}>
                <div style={{ fontSize: "var(--nw-size-note)", color: "var(--nw-dim)" }}>
                  Room <code>{effective.room_id}</code> · policy{" "}
                  <code>v{effective.policy_revision}</code> · Personal resource access:{" "}
                  <strong style={{ color: "var(--nw-bone)" }}>
                    {effective.personal_resource_access_granted ? "Granted" : "Denied"}
                  </strong>{" "}
                  · Private publish:{" "}
                  <strong style={{ color: "var(--nw-bone)" }}>
                    {effective.private_publish_permission_granted ? "Granted" : "Denied"}
                  </strong>
                </div>

                <div>
                  <span style={{ fontSize: "var(--nw-size-note)", color: "var(--nw-positive-green)" }}>
                    Granted in room:
                  </span>
                  <ul
                    style={{ ...CHIP_LIST_STYLE, marginTop: "4px" }}
                    aria-label="Effective granted capabilities"
                  >
                    {effective.granted_capabilities.length > 0 ? (
                      effective.granted_capabilities.map((capability) => (
                        <li
                          key={capability}
                          style={{
                            ...CHIP_STYLE,
                            color: "var(--nw-positive-green)",
                            border: "1px solid var(--nw-positive-border)",
                            backgroundColor: "var(--nw-rail-bg)",
                          }}
                        >
                          <span aria-hidden="true">✓</span>
                          <span>{CAPABILITY_LABELS[capability]}</span>
                        </li>
                      ))
                    ) : (
                      <li style={{ fontSize: "var(--nw-size-note)", color: "var(--nw-dim)" }}>
                        None granted
                      </li>
                    )}
                  </ul>
                </div>

                {effective.denied_capabilities.length > 0 ? (
                  <div>
                    <span style={{ fontSize: "var(--nw-size-note)", color: "var(--nw-dissent-red)" }}>
                      Narrowed / denied in room:
                    </span>
                    <ul
                      style={{ ...CHIP_LIST_STYLE, marginTop: "4px" }}
                      aria-label="Effective denied capabilities"
                    >
                      {effective.denied_capabilities.map((capability) => (
                        <li
                          key={capability}
                          style={{
                            ...CHIP_STYLE,
                            color: "var(--nw-dissent-red)",
                            border: "1px solid var(--nw-dissent-red)",
                            backgroundColor: "var(--nw-dissent-tint)",
                          }}
                        >
                          <span aria-hidden="true">✕</span>
                          <span>{CAPABILITY_LABELS[capability]}</span>
                        </li>
                      ))}
                    </ul>
                  </div>
                ) : null}

                {effective.allowed_tool_ids.length > 0 ? (
                  <div
                    style={{
                      fontSize: "var(--nw-size-note)",
                      color: "var(--nw-dim)",
                      overflowWrap: "anywhere",
                      wordBreak: "break-word",
                      minWidth: 0,
                    }}
                  >
                    Allowed tools:{" "}
                    {effective.allowed_tool_ids.map((toolId, index) => (
                      <span key={toolId}>
                        {index > 0 ? ", " : ""}
                        <code style={{ overflowWrap: "anywhere", wordBreak: "break-word" }}>
                          {toolId}
                        </code>
                      </span>
                    ))}
                  </div>
                ) : null}
              </div>
            ) : (
              <p style={{ margin: 0, fontSize: "var(--nw-size-note)", color: "var(--nw-dim)" }}>
                Room-narrowed permissions unavailable until a room context is selected.
              </p>
            )}
          </div>
        </div>
      ) : null}

      {cancellableRuns.length > 0 ? (
        <div
          role="region"
          aria-label="Active runs"
          style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-xs)" }}
        >
          <div style={SECTION_LABEL_STYLE}>Active runs</div>
          {cancellableRuns.map((run) => {
            const isBusy = busyRunIds?.has(run.run_id) ?? false;
            const conflict = cancelConflictByRunId?.[run.run_id] ?? null;
            const cancelDisabled = isBusy || Boolean(conflict?.requiresRefresh);
            return (
              <div key={run.run_id} data-run-id={run.run_id} style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                <div style={RUN_ROW_STYLE}>
                  <span style={{ fontSize: "var(--nw-size-compact)" }}>
                    <code>{run.run_id}</code> · status: <strong>{run.status}</strong> · gen{" "}
                    {run.execution_generation}
                  </span>
                  {onCancelRun ? (
                    <button
                      type="button"
                      disabled={cancelDisabled}
                      aria-busy={isBusy || undefined}
                      aria-label={`Cancel run ${run.run_id} for ${bot.definition.display_name}`}
                      onClick={() => void onCancelRun(run.run_id, run.revision)}
                      style={{
                        ...CANCEL_BUTTON_STYLE,
                        opacity: cancelDisabled ? 0.55 : 1,
                        cursor: cancelDisabled ? "not-allowed" : "pointer",
                      }}
                    >
                      {isBusy ? "Cancelling…" : "Cancel run"}
                    </button>
                  ) : null}
                </div>
                {conflict ? (
                  <div
                    role="alert"
                    style={{
                      margin: 0,
                      padding: "6px 8px",
                      backgroundColor: "var(--nw-dissent-tint)",
                      border: "1px solid var(--nw-dissent-red)",
                      color: "var(--nw-dissent-ink)",
                      fontSize: "var(--nw-size-note)",
                      display: "flex",
                      flexDirection: "column",
                      gap: "6px",
                    }}
                  >
                    <span>
                      Conflict ({conflict.code}): {conflict.detail}
                    </span>
                    {onRefreshState ? (
                      <button
                        ref={onRefreshButtonElement}
                        type="button"
                        disabled={isBusy}
                        onClick={() => void onRefreshState()}
                        style={{ ...TOGGLE_BUTTON_STYLE, alignSelf: "flex-start" }}
                      >
                        Refresh runtime state
                      </button>
                    ) : null}
                  </div>
                ) : null}
              </div>
            );
          })}
        </div>
      ) : null}
    </section>
  );
}

export function BotCapabilityBadge({
  bot,
  activeRuns = [],
  busyRunIds,
  cancelConflictByRunId,
  defaultExpanded = true,
  onCancelRun,
  onRefreshState,
}: BotCapabilityBadgeProps) {
  const [expanded, setExpanded] = useState<boolean>(defaultExpanded);
  const headingId = useId();
  const detailsId = useId();
  const refreshButtonRef = useRef<HTMLButtonElement | null>(null);

  const hasCancelConflict = activeRuns.some(
    (run) =>
      run.bot_id === bot.bot_id &&
      CANCELLABLE_RUN_STATUSES.has(run.status) &&
      Boolean(cancelConflictByRunId?.[run.run_id]?.requiresRefresh),
  );

  useEffect(() => {
    if (hasCancelConflict) {
      refreshButtonRef.current?.focus();
    }
  }, [hasCancelConflict]);

  return (
    <BotCapabilityBadgeView
      bot={bot}
      activeRuns={activeRuns}
      busyRunIds={busyRunIds}
      cancelConflictByRunId={cancelConflictByRunId}
      expanded={expanded}
      headingId={headingId}
      detailsId={detailsId}
      onToggleExpanded={() => setExpanded((current) => !current)}
      onCancelRun={onCancelRun}
      onRefreshState={onRefreshState}
      onRefreshButtonElement={(node) => {
        refreshButtonRef.current = node;
      }}
    />
  );
}
