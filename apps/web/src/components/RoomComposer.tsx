import { useId, useState } from "react";
import type { CSSProperties, FormEventHandler, KeyboardEventHandler } from "react";

import { SendIcon, SlidersIcon } from "./Icons";

import { useRoomComposerController } from "../hooks/useAddressingPreview";

export type ComposerAddressingMode = "default_policy" | "explicit_selection" | "broadcast";

export type ComposerInvalidationReason =
  | "roster_changed"
  | "policy_changed"
  | "roster_and_policy_changed"
  | "ambiguous_mention";

export interface ComposerAddressingSelection {
  readonly mode: ComposerAddressingMode;
  readonly selected_principal_ids?: readonly string[];
  readonly mention_handles?: readonly string[];
  readonly broadcast_confirmed?: boolean;
}

export interface ComposerMember {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
  readonly room_role: "owner" | "member" | "viewer";
  readonly status: "active" | "invited" | "removed";
}

export interface ComposerPolicy {
  readonly room_kind: "persistent" | "temporary";
  readonly room_status: "active" | "archived" | "expired";
  readonly reply_policy: {
    readonly mode: "explicit_only" | "coordinator_opt_in";
    readonly allow_broadcast: boolean;
    readonly allow_handoffs: boolean;
    readonly coordinator_principal_id?: string | null;
  };
  readonly execution_limits: {
    readonly max_bot_replies_per_message: number;
  };
  readonly policy_revision: number;
  readonly roster_revision: number;
}

export interface ComposerResolvedRecipient {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
  readonly room_role: "owner" | "member" | "viewer";
  readonly reason: "selected" | "mention" | "coordinator_policy" | "broadcast" | "room_member";
  readonly eligible_to_respond: boolean;
  readonly excluded_reason?: string | null;
}

export interface ComposerParentSummary {
  readonly contribution_id: string;
  readonly root_contribution_id: string;
  readonly restricted_by_history_boundary: boolean;
  readonly author?: {
    readonly principal_id: string;
    readonly kind: "human" | "bot";
    readonly display_name: string;
    readonly handle?: string;
  };
  readonly excerpt?: string | null;
}

export interface ComposerPreviewData {
  readonly room_id: string;
  readonly roster_revision: number;
  readonly policy_revision: number;
  readonly addressing_mode: ComposerAddressingMode;
  readonly audience: ComposerResolvedRecipient[];
  readonly responders: ComposerResolvedRecipient[];
  readonly ambiguous_mentions: string[];
  readonly broadcast_bound_exceeded: boolean;
  readonly display_filter_ignored: true;
  readonly estimated_bot_runs: number;
  readonly parent_summary?: ComposerParentSummary;
}

export interface ComposerMessageCreated {
  readonly contribution: {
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
    readonly revision: number;
    readonly created_at: string;
    readonly evidence_ids: string[];
  };
  readonly room_revision: number;
  readonly watermark: {
    readonly event_seq: number;
    readonly captured_at: string;
  };
  readonly idempotent_replay: boolean;
}

export interface ComposerScenarioStarter {
  readonly starter_id: string;
  readonly label: string;
  readonly prompt: string;
  readonly addressing?: ComposerAddressingSelection;
}

export interface RoomComposerViewProps {
  readonly roomTitle: string;
  readonly roomKind: "persistent" | "temporary";
  readonly textareaId: string;
  readonly previewRegionId: string;
  readonly controlsPanelId: string;
  readonly controlsOpen: boolean;
  readonly onToggleControls: () => void;
  readonly draft: string;
  readonly starters: readonly ComposerScenarioStarter[];
  readonly activeStarterId: string | null;
  readonly mode: ComposerAddressingMode;
  readonly allowBroadcast: boolean;
  readonly maxBotReplies: number;
  readonly activeBots: readonly ComposerMember[];
  readonly selectedBotIds: readonly string[];
  readonly parentContributionId: string | null;
  readonly parentSummary: ComposerParentSummary | null;
  readonly hasWireFilter: boolean;
  readonly disabled: boolean;
  readonly isReadOnlyRoom: boolean;
  readonly preview: ComposerPreviewData | null;
  readonly loading: boolean;
  readonly sending: boolean;
  readonly error: string | null;
  readonly isStale: boolean;
  readonly invalidationReason: ComposerInvalidationReason | null;
  readonly confirmationRequired: boolean;
  readonly broadcastConfirmed: boolean;
  readonly canSend: boolean;
  readonly onTextareaElement?: (element: HTMLTextAreaElement | null) => void;
  readonly onDraftChange: (nextBody: string) => void;
  readonly onStarterClick: (starter: ComposerScenarioStarter) => void;
  readonly onClearParent?: () => void;
  readonly onModeChange: (mode: ComposerAddressingMode) => void;
  readonly onToggleBot: (principalId: string) => void;
  readonly onBroadcastConfirmChange: (confirmed: boolean) => void;
  readonly onConfirmPreview: () => void;
  readonly onTextareaKeyDown: KeyboardEventHandler<HTMLTextAreaElement>;
  readonly onSubmit: FormEventHandler<HTMLElement>;
}

export interface ComposerPreviewRequest {
  readonly body: string;
  readonly parent_contribution_id?: string | null;
  readonly addressing: ComposerAddressingSelection;
  readonly active_display_filter_principal_ids?: readonly string[];
}

export interface ComposerMessageCreateRequest {
  readonly body: string;
  readonly parent_contribution_id?: string | null;
  readonly addressing: ComposerAddressingSelection;
  readonly starter_id?: string | null;
  readonly expected_roster_revision: number;
  readonly expected_policy_revision: number;
  readonly idempotency_key: string;
}

export interface ComposerPreviewTransport {
  previewMessage(
    roomId: string,
    request: ComposerPreviewRequest,
  ): Promise<ComposerPreviewData>;
  createMessage(
    roomId: string,
    request: ComposerMessageCreateRequest,
  ): Promise<ComposerMessageCreated>;
}

export interface RoomComposerProps {
  readonly roomId: string;
  readonly roomTitle: string;
  readonly roomKind?: "persistent" | "temporary";
  readonly policy: ComposerPolicy;
  readonly members: readonly ComposerMember[];
  readonly starters?: readonly ComposerScenarioStarter[];
  readonly value?: string;
  readonly onValueChange?: (nextBody: string) => void;
  readonly parentContributionId?: string | null;
  readonly parentSummary?: ComposerParentSummary | null;
  readonly onClearParent?: () => void;
  /**
   * Presentation-only wire filter; displayed as a reminder and passed for audit,
   * never modifies audience, responders, or execution.
   */
  readonly activeDisplayFilterPrincipalIds?: readonly string[];
  readonly disabled?: boolean;
  readonly baseUrl?: string;
  readonly transport?: ComposerPreviewTransport;
  readonly onMessageSent?: (result: ComposerMessageCreated) => void;
}

const CONTAINER_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-ask-bg)",
  color: "var(--nw-bone)",
  borderTop: "1px solid var(--nw-hairline-amber)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  fontFamily: "var(--nw-font-ui)",
  position: "sticky",
  bottom: 0,
};

const ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
};

const CHIP_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-bone-2)",
  border: "1px solid var(--nw-hairline)",
  padding: "4px 10px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  cursor: "pointer",
};

const ACTIVE_CHIP_STYLE: CSSProperties = {
  ...CHIP_STYLE,
  border: "1px solid var(--nw-amber)",
  color: "var(--nw-amber)",
  backgroundColor: "var(--nw-agent-selected-bg)",
};

const TEXTAREA_STYLE: CSSProperties = {
  width: "100%",
  minHeight: "68px",
  boxSizing: "border-box",
  backgroundColor: "var(--nw-input-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  padding: "10px 12px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
  resize: "vertical",
};

const SEND_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-amber)",
  color: "var(--nw-masthead-ink)",
  border: "1px solid var(--nw-amber)",
  padding: "6px 14px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-data)",
  fontWeight: 600,
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const DISABLED_SEND_BUTTON_STYLE: CSSProperties = {
  ...SEND_BUTTON_STYLE,
  opacity: 0.5,
  cursor: "not-allowed",
};

const PREVIEW_GRID_STYLE: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))",
  gap: "var(--nw-space-sm)",
  backgroundColor: "var(--nw-panel-bg)",
  border: "1px solid var(--nw-hairline)",
  padding: "var(--nw-space-sm)",
};

const ALERT_BOX_STYLE: CSSProperties = {
  border: "1px solid var(--nw-dissent-red)",
  backgroundColor: "var(--nw-dissent-tint)",
  color: "var(--nw-dissent-ink)",
  padding: "var(--nw-space-sm)",
  display: "flex",
  flexDirection: "column",
  gap: "6px",
  fontSize: "var(--nw-size-note)",
};

const BROADCAST_BOX_STYLE: CSSProperties = {
  border: "1px solid var(--nw-hairline-amber)",
  backgroundColor: "var(--nw-card-bg)",
  padding: "var(--nw-space-sm)",
  display: "flex",
  flexDirection: "column",
  gap: "6px",
  fontSize: "var(--nw-size-note)",
};

function invalidationHeadline(
  reason: ComposerInvalidationReason,
  ambiguousMentions: readonly string[],
): string {
  switch (reason) {
    case "roster_changed":
      return "Room roster changed before send. Your draft is preserved verbatim — review updated recipients and confirm before sending.";
    case "policy_changed":
      return "Room reply policy changed before send. Your draft is preserved verbatim — review updated responders and confirm before sending.";
    case "roster_and_policy_changed":
      return "Room roster and policy changed before send. Your draft is preserved verbatim — review updated recipients and confirm before sending.";
    case "ambiguous_mention":
      return `Ambiguous mention (${ambiguousMentions.join(", ")}). Your draft is preserved verbatim — clarify the mention or choose explicit responders before sending.`;
  }
}

function formatRecipientSummary(recipient: ComposerResolvedRecipient): string {
  const handleSuffix = recipient.handle ? ` (${recipient.handle})` : "";
  const excludedSuffix = recipient.excluded_reason ? ` — ${recipient.excluded_reason}` : "";
  return `${recipient.display_name}${handleSuffix} · ${recipient.room_role}${excludedSuffix}`;
}

export function RoomComposerView({
  roomTitle,
  roomKind,
  textareaId,
  previewRegionId,
  controlsPanelId,
  controlsOpen,
  onToggleControls,
  draft,
  starters,
  activeStarterId,
  mode,
  allowBroadcast,
  maxBotReplies,
  activeBots,
  selectedBotIds,
  parentContributionId,
  parentSummary,
  hasWireFilter,
  disabled,
  isReadOnlyRoom,
  preview,
  loading,
  sending,
  error,
  isStale,
  invalidationReason,
  confirmationRequired,
  broadcastConfirmed,
  canSend,
  onTextareaElement,
  onDraftChange,
  onStarterClick,
  onClearParent,
  onModeChange,
  onToggleBot,
  onBroadcastConfirmChange,
  onConfirmPreview,
  onTextareaKeyDown,
  onSubmit,
}: RoomComposerViewProps) {
  const effectiveControlsOpen =
    controlsOpen || mode === "broadcast" || (confirmationRequired && Boolean(invalidationReason));

  const effectiveParentSummary = preview?.parent_summary ?? parentSummary;
  const roomKindLabel = roomKind === "temporary" ? "temporary room" : "persistent room";
  const visibilityLabel = preview
    ? `Visible to ${preview.audience.length} ${
        preview.audience.length === 1 ? "member" : "members"
      } in ${roomTitle} (${roomKindLabel})`
    : `Visible to room members in ${roomTitle} (${roomKindLabel})`;
  const broadcastResponders = preview?.responders ?? [];
  const responderCount = preview?.responders.length ?? 0;
  const compactModePill =
    mode === "broadcast"
      ? `Broadcast (${broadcastResponders.length})`
      : mode === "explicit_selection"
        ? `Selected (${selectedBotIds.length})`
        : responderCount > 0
          ? `Auto · ${responderCount} ${responderCount === 1 ? "bot" : "bots"}`
          : "Room policy";

  return (
    <section aria-label="Room addressing composer" style={CONTAINER_STYLE}>
      {starters.length > 0 ? (
        <div style={ROW_STYLE} role="group" aria-label="Scenario starters">
          <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: "6px" }}>
            <span
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                textTransform: "uppercase",
                letterSpacing: "0.08em",
                color: "var(--nw-dim)",
              }}
            >
              Scenarios (populate draft)
            </span>
            {starters.map((starter) => {
              const isSelected = activeStarterId === starter.starter_id;
              return (
                <button
                  key={starter.starter_id}
                  type="button"
                  style={isSelected ? ACTIVE_CHIP_STYLE : CHIP_STYLE}
                  aria-pressed={isSelected}
                  disabled={disabled || isReadOnlyRoom}
                  data-starter-id={starter.starter_id}
                  onClick={() => onStarterClick(starter)}
                >
                  {starter.label}
                </button>
              );
            })}
          </div>
        </div>
      ) : null}

      {parentContributionId ? (
        <div
          style={{
            ...ROW_STYLE,
            backgroundColor: "var(--nw-panel-bg)",
            border: "1px solid var(--nw-hairline)",
            padding: "6px 10px",
            fontSize: "var(--nw-size-note)",
          }}
          data-reply-context={parentContributionId}
        >
          <span>
            {effectiveParentSummary?.restricted_by_history_boundary
              ? "Replying to earlier message (restricted by history boundary)"
              : effectiveParentSummary?.author
                ? `Replying to ${effectiveParentSummary.author.display_name}${
                    effectiveParentSummary.excerpt ? `: ${effectiveParentSummary.excerpt}` : ""
                  }`
                : `Replying to ${parentContributionId}`}
          </span>
          {onClearParent ? (
            <button type="button" style={CHIP_STYLE} onClick={onClearParent}>
              Cancel reply
            </button>
          ) : null}
        </div>
      ) : null}

      {effectiveControlsOpen ? (
        <div
          id={controlsPanelId}
          className="tq-room-controls-popover"
          data-testid="room-controls-panel"
          style={{
            display: "flex",
            flexDirection: "column",
            gap: "8px",
            padding: "10px 12px",
            border: "1px solid var(--nw-hairline)",
            backgroundColor: "var(--nw-surface-raised)",
          }}
        >
          <div style={ROW_STYLE} role="group" aria-label="Addressing mode">
            <div style={{ display: "flex", flexWrap: "wrap", gap: "6px" }}>
              <button
                type="button"
                style={mode === "default_policy" ? ACTIVE_CHIP_STYLE : CHIP_STYLE}
                aria-pressed={mode === "default_policy"}
                disabled={disabled || isReadOnlyRoom}
                onClick={() => onModeChange("default_policy")}
              >
                Room policy
              </button>
              <button
                type="button"
                style={mode === "explicit_selection" ? ACTIVE_CHIP_STYLE : CHIP_STYLE}
                aria-pressed={mode === "explicit_selection"}
                disabled={disabled || isReadOnlyRoom}
                onClick={() => onModeChange("explicit_selection")}
              >
                Select responders
              </button>
              <button
                type="button"
                style={mode === "broadcast" ? ACTIVE_CHIP_STYLE : CHIP_STYLE}
                aria-pressed={mode === "broadcast"}
                disabled={disabled || isReadOnlyRoom || !allowBroadcast}
                onClick={() => onModeChange("broadcast")}
              >
                Broadcast
              </button>
            </div>

            {hasWireFilter ? (
              <span
                data-wire-filter-notice="true"
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-micro)",
                }}
              >
                Wire filter active (display only — does not change audience or responders)
              </span>
            ) : null}
          </div>

          {mode === "explicit_selection" ? (
            <div
              role="group"
              aria-label="Choose bot responders"
              style={{ display: "flex", flexWrap: "wrap", gap: "8px" }}
            >
              {activeBots.map((bot) => {
                const checked = selectedBotIds.includes(bot.principal_id);
                return (
                  <label
                    key={bot.principal_id}
                    style={{
                      display: "inline-flex",
                      alignItems: "center",
                      gap: "6px",
                      fontSize: "var(--nw-size-note)",
                      color: "var(--nw-bone-2)",
                      cursor: "pointer",
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={disabled || isReadOnlyRoom}
                      onChange={() => onToggleBot(bot.principal_id)}
                    />
                    <span>
                      {bot.display_name}
                      {bot.handle ? ` (${bot.handle})` : ""}
                    </span>
                  </label>
                );
              })}
            </div>
          ) : null}

          <div
            id={previewRegionId}
            style={PREVIEW_GRID_STYLE}
            aria-live="polite"
            data-preview-stale={isStale ? "true" : "false"}
          >
            <div aria-label="Audience preview" data-preview-section="audience">
              <div
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  textTransform: "uppercase",
                  letterSpacing: "0.08em",
                  color: "var(--nw-amber)",
                  marginBottom: "4px",
                }}
              >
                Audience ({preview?.audience.length ?? 0})
              </div>
              {preview && preview.audience.length > 0 ? (
                <ul style={{ margin: 0, paddingLeft: "16px", fontSize: "var(--nw-size-note)" }}>
                  {preview.audience.map((recipient) => (
                    <li key={recipient.principal_id}>{formatRecipientSummary(recipient)}</li>
                  ))}
                </ul>
              ) : (
                <p style={{ margin: 0, fontSize: "var(--nw-size-note)", color: "var(--nw-dim)" }}>
                  {loading ? "Resolving room audience…" : "No audience resolved yet."}
                </p>
              )}
            </div>

            <div aria-label="Expected responders preview" data-preview-section="responders">
              <div
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  textTransform: "uppercase",
                  letterSpacing: "0.08em",
                  color: "var(--nw-amber)",
                  marginBottom: "4px",
                }}
              >
                Expected responders ({preview?.responders.length ?? 0})
              </div>
              {preview && preview.responders.length > 0 ? (
                <ul style={{ margin: 0, paddingLeft: "16px", fontSize: "var(--nw-size-note)" }}>
                  {preview.responders.map((responder) => (
                    <li key={responder.principal_id}>{formatRecipientSummary(responder)}</li>
                  ))}
                </ul>
              ) : (
                <p style={{ margin: 0, fontSize: "var(--nw-size-note)", color: "var(--nw-dim)" }}>
                  {loading ? "Resolving expected responders…" : "No bot replies expected."}
                </p>
              )}
            </div>
          </div>
        </div>
      ) : (
        <div
          id={previewRegionId}
          className="nw-sr-only"
          aria-live="polite"
          data-preview-stale={isStale ? "true" : "false"}
        >
          {preview
            ? `Audience ${preview.audience.length}, expected responders ${preview.responders.length}.`
            : loading
              ? "Resolving room audience…"
              : "No audience resolved yet."}
        </div>
      )}

      {mode === "broadcast" ? (
        <div
          style={BROADCAST_BOX_STYLE}
          role="region"
          aria-label="Broadcast confirmation"
          data-broadcast-confirmation="true"
        >
          <strong style={{ color: "var(--nw-amber)" }}>
            Broadcast recipients (bounded to max {maxBotReplies} bot{" "}
            {maxBotReplies === 1 ? "reply" : "replies"})
          </strong>
          {broadcastResponders.length > 0 ? (
            <ul style={{ margin: 0, paddingLeft: "16px" }}>
              {broadcastResponders.map((recipient) => (
                <li key={recipient.principal_id}>{formatRecipientSummary(recipient)}</li>
              ))}
            </ul>
          ) : (
            <span>No eligible bot responders in this room.</span>
          )}
          {preview?.broadcast_bound_exceeded ? (
            <div role="alert" style={{ color: "var(--nw-dissent-red)" }}>
              Broadcast recipient count exceeds this room&apos;s limit of {maxBotReplies} bot
              replies. Switch to explicit responder selection to proceed.
            </div>
          ) : (
            <label
              style={{
                display: "inline-flex",
                alignItems: "center",
                gap: "8px",
                cursor: "pointer",
              }}
            >
              <input
                type="checkbox"
                checked={broadcastConfirmed}
                disabled={disabled || isReadOnlyRoom || loading || !preview || isStale || sending}
                onChange={(event) => onBroadcastConfirmChange(event.target.checked)}
              />
              <span>
                Confirm broadcast to {broadcastResponders.length}{" "}
                {broadcastResponders.length === 1 ? "responder" : "responders"}
              </span>
            </label>
          )}
        </div>
      ) : null}

      {confirmationRequired && invalidationReason ? (
        <div
          role="alert"
          style={ALERT_BOX_STYLE}
          data-invalidation-reason={invalidationReason}
        >
          <span>
            {invalidationHeadline(invalidationReason, preview?.ambiguous_mentions ?? [])}
          </span>
          {invalidationReason !== "ambiguous_mention" ? (
            <div>
              <button
                type="button"
                style={ACTIVE_CHIP_STYLE}
                disabled={loading || isStale}
                onClick={onConfirmPreview}
              >
                Confirm updated preview
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      {error ? (
        <div role="alert" style={ALERT_BOX_STYLE}>
          {error}
        </div>
      ) : null}

      <form onSubmit={onSubmit} style={{ display: "flex", flexDirection: "column", gap: "8px" }}>
        <label
          htmlFor={textareaId}
          style={{
            fontFamily: "var(--nw-font-mono)",
            fontSize: "var(--nw-size-label)",
            color: "var(--nw-dim)",
            textTransform: "uppercase",
            letterSpacing: "0.06em",
          }}
        >
          Draft message
        </label>
        <textarea
          id={textareaId}
          ref={onTextareaElement}
          style={TEXTAREA_STYLE}
          value={draft}
          maxLength={8000}
          disabled={disabled || isReadOnlyRoom || sending}
          aria-describedby={previewRegionId}
          placeholder="Write a message or mention @handle — Ctrl+Enter to send"
          onChange={(event) => onDraftChange(event.target.value)}
          onKeyDown={onTextareaKeyDown}
        />

        <div style={ROW_STYLE}>
          <div style={{ display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
            <button
              type="button"
              className={`tq-icon-btn${effectiveControlsOpen ? " is-active" : ""}`}
              data-testid="room-controls-button"
              aria-label="Room controls"
              aria-expanded={effectiveControlsOpen}
              aria-controls={controlsPanelId}
              title="Room controls & responder mode"
              data-tooltip="Room controls"
              disabled={disabled || isReadOnlyRoom}
              onClick={onToggleControls}
            >
              <SlidersIcon size={14} />
            </button>
            <span
              data-room-visibility="true"
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                color: "var(--nw-dim)",
              }}
            >
              {visibilityLabel} · {compactModePill}
            </span>
            {hasWireFilter && !effectiveControlsOpen ? (
              <span
                data-wire-filter-notice="true"
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-micro)",
                }}
              >
                Wire filter active (display only — does not change audience or responders)
              </span>
            ) : null}
          </div>

          <button
            type="submit"
            className="tq-send-icon-btn"
            style={
              canSend && !disabled && !isReadOnlyRoom
                ? {
                    ...SEND_BUTTON_STYLE,
                    display: "inline-flex",
                    alignItems: "center",
                    justifyContent: "center",
                    padding: "7px 11px",
                  }
                : {
                    ...DISABLED_SEND_BUTTON_STYLE,
                    display: "inline-flex",
                    alignItems: "center",
                    justifyContent: "center",
                    padding: "7px 11px",
                  }
            }
            disabled={disabled || isReadOnlyRoom || !canSend}
            aria-label={sending ? "Sending…" : "Send"}
            title={sending ? "Sending…" : "Send message (Ctrl+Enter)"}
            data-tooltip={sending ? "Sending…" : "Send"}
            aria-busy={sending || undefined}
          >
            <SendIcon size={15} />
          </button>
        </div>
      </form>
    </section>
  );
}

export function RoomComposer({
  roomId,
  roomTitle,
  roomKind = "persistent",
  policy,
  members,
  starters = [],
  value,
  onValueChange,
  parentContributionId = null,
  parentSummary = null,
  onClearParent,
  activeDisplayFilterPrincipalIds = [],
  disabled = false,
  baseUrl,
  transport,
  onMessageSent,
}: RoomComposerProps) {
  const controlsPanelId = useId();
  const [controlsOpen, setControlsOpen] = useState(false);
  const controller = useRoomComposerController({
    roomId,
    policy,
    value,
    onValueChange,
    parentContributionId,
    activeDisplayFilterPrincipalIds,
    disabled,
    baseUrl,
    transport,
    onMessageSent,
  });

  const activeBots = members.filter(
    (member) => member.kind === "bot" && member.status === "active",
  );

  return (
    <RoomComposerView
      roomTitle={roomTitle}
      roomKind={roomKind}
      textareaId={controller.textareaId}
      previewRegionId={controller.previewRegionId}
      controlsPanelId={controlsPanelId}
      controlsOpen={controlsOpen}
      onToggleControls={() => setControlsOpen((open) => !open)}
      draft={controller.draft}
      starters={starters}
      activeStarterId={controller.activeStarterId}
      mode={controller.mode}
      allowBroadcast={policy.reply_policy.allow_broadcast}
      maxBotReplies={policy.execution_limits.max_bot_replies_per_message}
      activeBots={activeBots}
      selectedBotIds={controller.selectedBotIds}
      parentContributionId={parentContributionId}
      parentSummary={parentSummary}
      hasWireFilter={activeDisplayFilterPrincipalIds.length > 0}
      disabled={disabled}
      isReadOnlyRoom={controller.isReadOnlyRoom}
      preview={controller.preview}
      loading={controller.loading}
      sending={controller.sending}
      error={controller.error}
      isStale={controller.isStale}
      invalidationReason={controller.invalidationReason}
      confirmationRequired={controller.confirmationRequired}
      broadcastConfirmed={controller.broadcastConfirmed}
      canSend={controller.canSend}
      onTextareaElement={controller.handleTextareaElement}
      onDraftChange={controller.updateDraft}
      onStarterClick={controller.handleStarterClick}
      onClearParent={onClearParent}
      onModeChange={controller.handleModeChange}
      onToggleBot={controller.toggleBotSelection}
      onBroadcastConfirmChange={controller.setBroadcastConfirmed}
      onConfirmPreview={controller.confirmPreview}
      onTextareaKeyDown={controller.handleTextareaKeyDown}
      onSubmit={controller.handleSubmit}
    />
  );
}
