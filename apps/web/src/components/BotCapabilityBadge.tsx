import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties } from "react";
import { BotAvatar, type BotCharacterId } from "./BotAvatar";
import { CheckIcon, ChevronIcon } from "./Icons";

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
  readonly roomAvailability?: {
    readonly paused: boolean;
    readonly label: string;
    readonly locked?: string;
    readonly internet?: boolean;
    readonly setPaused?: (paused: boolean) => Promise<void>;
  };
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
  readonly turn_id: string;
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
  readonly characterId?: BotCharacterId;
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

const CANCELLABLE_TASK_LABELS: ReadonlyMap<BadgeRuntimeBotRunStatus, string> = new Map([
  ["queued", "Queued"],
  ["running", "Running"],
  ["awaiting_approval", "Awaiting approval"],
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

const SECTION_LABEL_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  color: "var(--nw-dim)",
  marginBottom: "4px",
};

const TOGGLE_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-accent)",
  border: "1px solid var(--nw-hairline-accent)",
  borderRadius: "var(--nw-radius)",
  padding: "5px 10px",
  minHeight: "30px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  cursor: "pointer",
};

const CANCEL_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-dissent-tint)",
  color: "var(--nw-dissent-red)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  padding: "5px 10px",
  minHeight: "32px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  fontWeight: 700,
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
  readonly characterId?: BotCharacterId;
  readonly activeRuns: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly expanded: boolean;
  readonly savingAvailability: boolean;
  readonly availabilityError: boolean;
  readonly onToggleAvailability: () => void;
  readonly headingId: string;
  readonly detailsId: string;
  readonly onToggleExpanded: () => void;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshState?: () => Promise<unknown> | void;
  readonly onRefreshButtonElement?: (node: HTMLButtonElement | null) => void;
}

function BotCapabilityBadgeView({
  bot,
  characterId,
  activeRuns,
  busyRunIds,
  cancelConflictByRunId,
  expanded,
  savingAvailability,
  availabilityError,
  onToggleAvailability,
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
  const cancellableRuns = botRuns.filter((run) => CANCELLABLE_TASK_LABELS.has(run.status));

  const room = bot.roomAvailability;
  const status = bot.status === "disabled" ? "Disabled" : room?.label ?? "Active";
  const declared = bot.definition.declared_capabilities;
  const capabilities = new Set([
    ...declared,
    ...(effective?.granted_capabilities ?? []),
    ...(effective?.denied_capabilities ?? []),
  ]);

  return (
    <section
      aria-labelledby={headingId}
      data-bot-id={bot.bot_id}
      data-bot-status={bot.status}
      className="tq-bot-permissions"
    >
      <h3 aria-label={bot.definition.display_name}>
        <button type="button" className="tq-bot-summary" aria-expanded={expanded} aria-controls={detailsId}
          onClick={onToggleExpanded}>
          <BotAvatar principalId={bot.principal_id} characterId={characterId}
            displayName={bot.definition.display_name} size={36} />
          <span>
            <strong id={headingId}>{bot.definition.display_name}</strong>{" "}
            <span>{status}</span>
          </span>
          <ChevronIcon direction={expanded ? "up" : "down"} />
        </button>
      </h3>

      <div id={detailsId} className="tq-bot-expanded" hidden={!expanded}>
        <strong>{bot.definition.role}</strong>
        {room && <div className="tq-bot-availability">
          {room.setPaused ? (
            <button type="button" role="switch" aria-checked={!room.paused}
              aria-label={bot.definition.display_name + " active in this room"}
              disabled={savingAvailability || cancellableRuns.length > 0}
              onClick={onToggleAvailability}>
              Active in this room <span aria-hidden="true" />
            </button>
          ) : room.locked && <b>{room.locked}</b>}
          {savingAvailability && <span role="status">Saving…</span>}
          {availabilityError && <span role="alert">Couldn’t change availability. Check the current room and try again.</span>}
          {room.internet !== undefined && <span>Internet access {room.internet ? "on" : "off"}</span>}
        </div>}
        <details open={!room}>
          <summary>Permissions and processing</summary>
          <h4>Processing</h4>
          <dl>
            <dt>Default</dt><dd>{declaredDestination}</dd>
            {effectiveDestination && <><dt>In this room</dt><dd>{effectiveDestination}</dd></>}
          </dl>
          <p>Paid APIs are off</p>
          <h4 className="tq-permission-row">
            Room permissions
            {effective && <span>Policy v{effective.policy_revision}</span>}
          </h4>
          {effective ? (
            <dl>
              <dt>Personal resources</dt>
              <dd>{effective.personal_resource_access_granted ? "Granted" : "Denied"}</dd>
              <dt>Private publishing</dt>
              <dd>{effective.private_publish_permission_granted ? "Granted" : "Denied"}</dd>
              {effective.allowed_tool_ids.length > 0 && (
                <>
                  <dt>Allowed tools</dt>
                  <dd className="tq-allowed-tools">
                    {effective.allowed_tool_ids.map((toolId) => (
                      <code key={toolId} style={{ overflowWrap: "anywhere" }}>{toolId}</code>
                    ))}
                  </dd>
                </>
              )}
            </dl>
          ) : <p>Room permissions unavailable. Select a room to check access.</p>}

          <h4>Capabilities</h4>
          {capabilities.size > 0 ? (
            <table aria-label="Declared capabilities and room permissions">
              <thead>
                <tr><th scope="col">Declared</th><th scope="col">In this room</th></tr>
              </thead>
              <tbody>
                {Array.from(capabilities, (capability) => {
                  const granted = effective?.granted_capabilities.includes(capability);
                  const denied = effective?.denied_capabilities.includes(capability);
                  return (
                    <tr key={capability}>
                      <th scope="row">
                        {CAPABILITY_LABELS[capability]}
                        {!declared.includes(capability) && " (not declared)"}
                      </th>
                      <td>
                        {granted && <span className="tq-grant"><CheckIcon size={14} /> Granted</span>}
                        {denied && <span className="tq-denial">Denied</span>}
                        {!granted && !denied && (effective ? "Unspecified" : "Unavailable")}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          ) : <p>No capabilities declared</p>}
        </details>
        <details>
          <summary>Technical details</summary>
          <dl>
            <dt>Version</dt><dd>{bot.current_version}</dd>
            <dt>Bot</dt><dd>{bot.bot_id}</dd>
            <dt>Harness</dt><dd>{bot.definition.harness_id}</dd>
            <dt>Model</dt><dd>{bot.definition.model_selection.model_id}</dd>
            {effective && <><dt>Room</dt><dd>{effective.room_id}</dd></>}
          </dl>
        </details>
      </div>

      {cancellableRuns.length > 0 ? (
        <div
          role="region"
          aria-label={`Active tasks for ${bot.definition.display_name}`}
          style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-xs)" }}
        >
          <div style={SECTION_LABEL_STYLE}>Active tasks</div>
          {cancellableRuns.map((run, index) => {
            const task = cancellableRuns.length > 1 ? `task ${index + 1}` : "task";
            const taskStatus = CANCELLABLE_TASK_LABELS.get(run.status);
            const isBusy = busyRunIds?.has(run.run_id) ?? false;
            const conflict = cancelConflictByRunId?.[run.run_id] ?? null;
            const cancelDisabled = isBusy || Boolean(conflict?.requiresRefresh);
            return (
              <div key={run.run_id} data-run-id={run.run_id} style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                <div style={RUN_ROW_STYLE}>
                  <strong>{cancellableRuns.length > 1 && `Task ${index + 1} · `}{taskStatus}</strong>
                  {onCancelRun ? (
                    <button
                      type="button"
                      disabled={cancelDisabled}
                      aria-busy={isBusy || undefined}
                      aria-label={`${isBusy ? "Cancelling" : "Cancel"} ${task} for ${bot.definition.display_name}`}
                      onClick={() => void onCancelRun(run.run_id, run.revision)}
                      style={{
                        ...CANCEL_BUTTON_STYLE,
                        opacity: cancelDisabled ? 0.55 : 1,
                        cursor: cancelDisabled ? "not-allowed" : "pointer",
                      }}
                    >
                      {isBusy ? "Cancelling…" : "Cancel task"}
                    </button>
                  ) : null}
                </div>
                <details>
                  <summary>Technical details for {task}</summary>
                  <dl>
                    <dt>Run</dt><dd><code>{run.run_id}</code></dd>
                    <dt>Turn</dt><dd><code>{run.turn_id}</code></dd>
                    <dt>Generation</dt><dd>{run.execution_generation}</dd>
                  </dl>
                </details>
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
  characterId,
  activeRuns = [],
  busyRunIds,
  cancelConflictByRunId,
  defaultExpanded = true,
  onCancelRun,
  onRefreshState,
}: BotCapabilityBadgeProps) {
  const [expanded, setExpanded] = useState<boolean>(defaultExpanded);
  const [savingAvailability, setSavingAvailability] = useState(false);
  const [availabilityError, setAvailabilityError] = useState(false);
  const toggleAvailability = async () => {
    const room = bot.roomAvailability;
    if (!room?.setPaused || savingAvailability) return;
    setSavingAvailability(true);
    setAvailabilityError(false);
    try {
      await room.setPaused(!room.paused);
    } catch {
      setAvailabilityError(true);
    } finally {
      setSavingAvailability(false);
    }
  };
  const headingId = useId();
  const detailsId = useId();
  const refreshButtonRef = useRef<HTMLButtonElement | null>(null);

  const hasCancelConflict = activeRuns.some(
    (run) =>
      run.bot_id === bot.bot_id &&
      CANCELLABLE_TASK_LABELS.has(run.status) &&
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
      characterId={characterId}
      activeRuns={activeRuns}
      busyRunIds={busyRunIds}
      cancelConflictByRunId={cancelConflictByRunId}
      expanded={expanded}
      savingAvailability={savingAvailability}
      availabilityError={availabilityError}
      onToggleAvailability={toggleAvailability}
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
