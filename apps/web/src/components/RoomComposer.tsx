import { useId, useState } from "react";
import type { CSSProperties, FormEventHandler, KeyboardEventHandler } from "react";

import { BotAvatar, type BotCharacterId } from "./BotAvatar";
import { MessageFormatting, type FormatPanel } from "./MessageFormatting";
import { FormatIcon, PeopleIcon, SendIcon, SlidersIcon } from "./Icons";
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
  readonly description?: string | null;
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
    readonly stance?: "supports" | "challenges" | "neutral" | null;
    readonly revision: number;
    readonly created_at: string;
    readonly evidence_ids: string[];
    readonly root_contribution_id?: string | null;
    readonly parent_contribution_id?: string | null;
    readonly turn_id?: string | null;
    readonly bot_run_id?: string | null;
    readonly pinned_by_me?: boolean;
    readonly pinned_in_room?: boolean;
    readonly in_collapsed_thread?: boolean;
    readonly linked_briefing_artifact_id?: string | null;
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

export interface ComposerMentionOption {
  readonly id: string;
  readonly handle: string;
  readonly displayName: string;
  readonly description: string;
  readonly kind: "bot" | "group";
  readonly principalId: string | null;
  readonly searchTerms: readonly string[];
}

export interface RoomComposerViewProps {
  readonly roomTitle: string;
  readonly roomKind: "persistent" | "temporary";
  readonly textareaId: string;
  readonly previewRegionId: string;
  readonly controlsPanelId: string;
  readonly mentionListboxId: string;
  readonly controlsOpen: boolean;
  readonly formatPanel: FormatPanel;
  readonly onFormatPanelChange: (mode: FormatPanel) => void;
  readonly onToggleControls: () => void;
  readonly draft: string;
  readonly starters: readonly ComposerScenarioStarter[];
  readonly activeStarterId: string | null;
  readonly mode: ComposerAddressingMode;
  readonly allowBroadcast: boolean;
  readonly maxBotReplies: number;
  readonly activeBots: readonly ComposerMember[];
  readonly selectedBotIds: readonly string[];
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly mentionMenuOpen: boolean;
  readonly mentionOptions: readonly ComposerMentionOption[];
  readonly activeMentionIndex: number;
  readonly onSelectMention: (option: ComposerMentionOption) => void;
  readonly onCursorActivity: (selectionStart: number | null) => void;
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
  readonly onDraftChange: (nextBody: string, selectionStart?: number | null) => void;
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
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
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

const ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
};

const CHIP_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-copy)",
  border: "1px solid var(--nw-hairline)",
  padding: "4px 10px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  cursor: "pointer",
};

const ACTIVE_CHIP_STYLE: CSSProperties = {
  ...CHIP_STYLE,
  border: "1px solid var(--nw-accent)",
  color: "var(--nw-accent)",
  backgroundColor: "var(--nw-agent-selected-bg)",
};

const PREVIEW_GRID_STYLE: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "repeat(auto-fit, minmax(min(100%, 220px), 1fr))",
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
  border: "1px solid var(--nw-hairline-accent)",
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

function formatSelection(body: string, start: number, end: number, style: string) {
  const selected = body.slice(start, end);
  if (!style || style.endsWith(" ")) {
    const from = body.slice(0, start).lastIndexOf("\n") + 1;
    const limit = body.indexOf("\n", selected.endsWith("\n") ? end - 1 : end);
    const to = limit < 0 ? body.length : limit;
    const lines = body.slice(from, to).split("\n");
    const revised = lines.map((line, index) => {
      const marker = style === "1. " ? (index + 1) + ". " : style;
      return marker + line.replace(/^(?:#{1,6}|>|[-*+]|\d+\.)[ \t]+/, "");
    }).join("\n");
    const cursor = from + revised.length;
    return { body: body.slice(0, from) + revised + body.slice(to), start: cursor, end: cursor };
  }

  const before = body.slice(0, start);
  const after = body.slice(end);
  const block = style === "```";
  const left = block ? (before && !before.endsWith("\n") ? "\n" : "") + "```\n" : style;
  const right = block ? "\n```" + (after && !after.startsWith("\n") ? "\n" : "") : style;
  const bold = style === "*" && before.endsWith("**") && !before.endsWith("***");
  if (selected && !bold && before.endsWith(left) && after.startsWith(right)) {
    return {
      body: before.slice(0, -left.length) + selected + after.slice(right.length),
      start: start - left.length, end: end - left.length,
    };
  }
  return { body: before + left + selected + right + after, start: start + left.length, end: end + left.length };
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
  mentionListboxId,
  controlsOpen,
  formatPanel,
  onFormatPanelChange,
  onToggleControls,
  draft,
  starters,
  activeStarterId,
  mode,
  allowBroadcast,
  maxBotReplies,
  activeBots,
  selectedBotIds,
  botAvatarByPrincipalId,
  mentionMenuOpen,
  mentionOptions,
  activeMentionIndex,
  onSelectMention,
  onCursorActivity,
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

  const formatId = textareaId + "-format";
  const formatting = formatPanel !== "closed";
  const applyFormat = (style: string) => {
    const input = document.getElementById(textareaId);
    if (!(input instanceof HTMLTextAreaElement) || input.disabled || input.value !== draft) return;
    const next = formatSelection(draft, input.selectionStart, input.selectionEnd, style);
    if (next.body.length > input.maxLength) {
      onFormatPanelChange("limit");
      return;
    }
    if (formatting) onFormatPanelChange("editing");
    onDraftChange(next.body, next.end);
    input.focus();
    requestAnimationFrame(() => {
      if (input.value === next.body && document.activeElement === input) input.setSelectionRange(next.start, next.end);
    });
  };
  const effectiveParentSummary = preview?.parent_summary ?? parentSummary;
  const visibilityLabel = preview
    ? `Visible to ${preview.audience.length} ${
        preview.audience.length === 1 ? "member" : "members"
      } in ${roomTitle} (${roomKind} room)`
    : `Visible to members of ${roomTitle}`;
  const broadcastResponders = preview?.responders ?? [];
  const responderCount = preview?.responders.length ?? 0;
  const compactModePill =
    mode === "broadcast"
      ? `Broadcast (${broadcastResponders.length})`
      : mode === "explicit_selection"
        ? parentContributionId && responderCount === 1
          ? `Asking ${broadcastResponders[0]!.display_name}`
          : `Selected (${selectedBotIds.length})`
        : responderCount > 0
          ? `Auto · ${responderCount} ${responderCount === 1 ? "bot" : "bots"}`
          : "Room policy";

  const clampedActiveMentionIndex =
    mentionOptions.length > 0 ? Math.min(activeMentionIndex, mentionOptions.length - 1) : 0;
  const activeMentionOption = mentionMenuOpen ? mentionOptions[clampedActiveMentionIndex] : null;

  return (
    <section aria-label="Room addressing composer" className="tq-room-composer"
      data-room-kind={roomKind}
      onKeyDown={(event) => {
        if (event.key === "Escape" && formatting && !mentionMenuOpen && !event.defaultPrevented) {
          event.preventDefault();
          onFormatPanelChange("closed");
          event.currentTarget.querySelector<HTMLButtonElement>(".tq-format-trigger")?.focus();
        }
        if (event.key === "Escape" && controlsOpen && !mentionMenuOpen && !event.defaultPrevented) {
          event.preventDefault();
          onToggleControls();
          event.currentTarget.querySelector<HTMLButtonElement>(".tq-composer-controls-btn")?.focus();
        }
      }}
    >
      {starters.length > 0 ? (
        <div style={ROW_STYLE} role="group" aria-label="Scenario starters">
          <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: "6px" }}>
            <span
              style={{
                fontFamily: "var(--nw-font-ui)",
                fontSize: "var(--nw-size-label)",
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
          className="tq-reply-context"
          role="status"
          data-reply-context={parentContributionId}
        >
          <span className="tq-reply-excerpt">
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
                  fontFamily: "var(--nw-font-ui)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-micro)",
                }}
              >
                Messages filtered · Audience and responders unchanged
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
                      color: "var(--nw-copy)",
                      cursor: "pointer",
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={disabled || isReadOnlyRoom}
                      onChange={() => onToggleBot(bot.principal_id)}
                    />
                    <BotAvatar
                      principalId={bot.principal_id}
                      displayName={bot.display_name}
                      characterId={botAvatarByPrincipalId?.[bot.principal_id]}
                      size={18}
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
                  fontFamily: "var(--nw-font-ui)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-accent)",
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
                  fontFamily: "var(--nw-font-ui)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-accent)",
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
          <strong style={{ color: "var(--nw-accent)" }}>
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

      {!effectiveControlsOpen && preview?.audience.map(recipient =>
        recipient.kind === "bot" && recipient.reason !== "room_member" &&
        !recipient.eligible_to_respond && recipient.excluded_reason ? (
          <p key={recipient.principal_id} role="status" className="tq-composer-exclusion">
            {recipient.display_name} won’t reply — {recipient.excluded_reason}
          </p>
        ) : null)}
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

      <form
        onSubmit={onSubmit}
        className="tq-composer-form"
        style={{ position: "relative", display: "flex", flexDirection: "column", gap: "6px" }}
      >
        {mentionMenuOpen ? (
          <div
            id={mentionListboxId}
            role="listbox"
            aria-label="Mention a bot"
            className="tq-mention-popover tq-composer-mention-popover"
            data-testid="composer-mention-popover"
          >
            {mentionOptions.map((option, index) => {
              const isSelected = index === clampedActiveMentionIndex;
              return (
                <button
                  key={option.id}
                  id={option.id}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  className="tq-composer-mention-option"
                  data-mention-option={option.handle}
                  onMouseDown={(event) => {
                    event.preventDefault();
                  }}
                  onClick={() => onSelectMention(option)}
                >
                  {option.principalId ? (
                    <BotAvatar
                      principalId={option.principalId}
                      displayName={option.displayName}
                      characterId={botAvatarByPrincipalId?.[option.principalId]}
                      size={26}
                    />
                  ) : (
                    <span className="tq-composer-mention-group-mark" aria-hidden="true">
                      @
                    </span>
                  )}
                  <span className="tq-composer-mention-copy">
                    <span className="tq-composer-mention-top">
                      <span className="tq-composer-mention-handle">{option.handle}</span>
                      <span className="tq-composer-mention-name">{option.displayName}</span>
                    </span>
                    <span className="tq-composer-mention-desc">{option.description}</span>
                  </span>
                </button>
              );
            })}
          </div>
        ) : null}

        {formatting && <MessageFormatting id={formatId} mode={formatPanel} draft={draft}
          disabled={disabled || isReadOnlyRoom || sending} apply={applyFormat} changeMode={onFormatPanelChange} />}
        <label htmlFor={textareaId} className="nw-sr-only">
          Draft message
        </label>

        <div className="tq-composer-input-row">
          <button
            type="button"
            className={`tq-icon-btn tq-composer-controls-btn${effectiveControlsOpen ? " is-active" : ""}`}
            data-testid="room-controls-button"
            aria-label="Room controls"
            aria-expanded={effectiveControlsOpen}
            aria-controls={effectiveControlsOpen ? controlsPanelId : undefined}
            title="Room controls & responder mode"
            data-tooltip="Room controls"
            disabled={disabled || isReadOnlyRoom}
            onClick={(event) => {
              const composer = event.currentTarget.closest("section");
              onFormatPanelChange("closed");
              onToggleControls();
              if (!effectiveControlsOpen) {
                requestAnimationFrame(() => composer?.querySelector<HTMLButtonElement>(
                  '.tq-room-controls-popover button[aria-pressed="true"]',
                )?.focus());
              }
            }}
          >
            <SlidersIcon size={15} />
          </button>

          <button type="button" className="tq-icon-btn tq-format-trigger"
            title="Format message" aria-label="Format message" data-tooltip="Format message"
            aria-expanded={formatting} aria-controls={formatting ? formatId : undefined}
            disabled={disabled || isReadOnlyRoom || sending}
            onClick={(event) => {
              if (controlsOpen) onToggleControls();
              onFormatPanelChange(formatting ? "closed" : "editing");
              if (!formatting && event.detail === 0) {
                requestAnimationFrame(() => document.getElementById(formatId)?.querySelector("select")?.focus());
              }
            }}>
            <FormatIcon />
          </button>

          <textarea
            id={textareaId}
            ref={onTextareaElement}
            className="tq-composer-textarea"
            rows={1}
            value={draft}
            maxLength={8000}
            disabled={disabled || isReadOnlyRoom || sending}
            role={mentionMenuOpen ? "combobox" : undefined}
            aria-expanded={mentionMenuOpen ? true : undefined}
            aria-controls={mentionMenuOpen ? mentionListboxId : undefined}
            aria-activedescendant={activeMentionOption?.id}
            aria-autocomplete={mentionMenuOpen ? "list" : undefined}
            aria-describedby={previewRegionId}
            placeholder="Message…"
            onChange={(event) => onDraftChange(event.target.value, event.target.selectionStart)}
            onClick={(event) => onCursorActivity(event.currentTarget.selectionStart)}
            onKeyUp={(event) => onCursorActivity(event.currentTarget.selectionStart)}
            onKeyDown={(event) => {
              const key = event.key.toLowerCase();
              if (!event.nativeEvent.isComposing && (event.ctrlKey || event.metaKey) && !event.altKey &&
                  (key === "b" || key === "i")) {
                event.preventDefault();
                applyFormat(key === "b" ? "**" : "*");
              } else onTextareaKeyDown(event);
            }}
          />

          <span className="tq-key-hint" aria-hidden="true">Ctrl + Enter</span>
          <button
            type="submit"
            className="tq-send-icon-btn tq-composer-send-btn"
            disabled={disabled || isReadOnlyRoom || !canSend}
            aria-label={sending ? "Sending…" : "Send"}
            title={sending ? "Sending…" : "Send message (Ctrl+Enter)"}
            data-tooltip={sending ? "Sending…" : "Send"}
            aria-busy={sending || undefined}
          >
            <SendIcon size={18} />
          </button>
        </div>

        <div className="tq-composer-meta-row">
          <span className="tq-composer-visibility" data-room-visibility="true">
            <PeopleIcon size={14} /> {visibilityLabel}
          </span>
          <span className="tq-audience-mode">{compactModePill}</span>
          {hasWireFilter && !effectiveControlsOpen ? (
            <span
              data-wire-filter-notice="true"
              style={{
                fontFamily: "var(--nw-font-ui)",
                fontSize: "var(--nw-size-label)",
                color: "var(--nw-micro)",
              }}
            >
              Messages filtered · Audience and responders unchanged
            </span>
          ) : null}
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
  botAvatarByPrincipalId,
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
  const [formatPanel, setFormatPanel] = useState<FormatPanel>("closed");

  const activeBots = members.filter(
    (member) => member.kind === "bot" && member.status === "active",
  );

  const replyBotId = parentSummary?.author?.kind === "bot" &&
    !parentSummary.restricted_by_history_boundary
    ? activeBots.find((bot) => bot.principal_id === parentSummary.author?.principal_id)?.principal_id
    : undefined;
  const controller = useRoomComposerController({
    replyBotId,
    roomId,
    policy,
    value,
    onValueChange,
    activeBots,
    parentContributionId,
    activeDisplayFilterPrincipalIds,
    disabled,
    baseUrl,
    transport,
    onMessageSent,
  });

  return (
    <RoomComposerView
      roomTitle={roomTitle}
      roomKind={roomKind}
      textareaId={controller.textareaId}
      previewRegionId={controller.previewRegionId}
      controlsPanelId={controlsPanelId}
      mentionListboxId={controller.mentionListboxId}
      controlsOpen={controlsOpen}
      formatPanel={formatPanel}
      onFormatPanelChange={setFormatPanel}
      onToggleControls={() => setControlsOpen((open) => !open)}
      draft={controller.draft}
      starters={starters}
      activeStarterId={controller.activeStarterId}
      mode={controller.mode}
      allowBroadcast={policy.reply_policy.allow_broadcast}
      maxBotReplies={policy.execution_limits.max_bot_replies_per_message}
      activeBots={activeBots}
      selectedBotIds={controller.selectedBotIds}
      botAvatarByPrincipalId={botAvatarByPrincipalId}
      mentionMenuOpen={controller.mentionMenuOpen}
      mentionOptions={controller.mentionOptions}
      activeMentionIndex={controller.activeMentionIndex}
      onSelectMention={controller.handleSelectMention}
      onCursorActivity={controller.handleCursorActivity}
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
