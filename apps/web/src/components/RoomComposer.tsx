import { useId, useState } from "react";
import type { CSSProperties, FormEventHandler, KeyboardEventHandler } from "react";

import type { RoomDocumentsApiClient } from "../api/roomDocuments";
import { useComposerDocuments } from "../hooks/useRoomDocuments";
import { BotAvatar, type BotCharacterId } from "./BotAvatar";
import { DocumentUploadSheet, type DocumentUploadSheetProps } from "./DocumentUploadSheet";
import { ComposerEmojiPicker } from "./MessageEmoji";
import { MessageFormatting, type FormatPanel } from "./MessageFormatting";
import {
  SlashCommandMenu,
  type SlashCommandOption,
  type SlashCommandValidation,
} from "./SlashCommandMenu";
import {
  ArrowUpIcon,
  BotIcon,
  FormatIcon,
  LockIcon,
  MicIcon,
  PaperclipIcon,
  PeopleIcon,
  SlidersIcon,
  SmileIcon,
  StopSquareIcon,
} from "./Icons";
import { useRoomComposerController } from "../hooks/useAddressingPreview";

export type ComposerVoiceState = "idle" | "recording" | "tidying";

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
  readonly desk_convened?: boolean;
  readonly humans_only?: boolean;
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
  readonly humans_only?: boolean;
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
  readonly slashListboxId: string;
  readonly slashValidationId: string;
  readonly controlsOpen: boolean;
  readonly emojiOpen: boolean;
  readonly onToggleEmoji: () => void;
  readonly onCloseEmoji: () => void;
  readonly humansOnly: boolean;
  readonly onToggleHumansOnly: () => void;
  readonly voiceStatus: ComposerVoiceState;
  readonly voiceConfigured: boolean | null;
  readonly voiceLiveTranscript: string;
  readonly voiceElapsedSeconds: number;
  readonly voiceNotice: string | null;
  readonly voiceError: string | null;
  readonly onToggleVoice: () => void;
  readonly onDismissVoiceFeedback: () => void;
  readonly formatPanel: FormatPanel;
  readonly onFormatPanelChange: (mode: FormatPanel) => void;
  readonly onToggleControls: () => void;
  readonly draft: string;
  readonly starters: readonly ComposerScenarioStarter[];
  readonly activeStarterId: string | null;
  readonly mode: ComposerAddressingMode;
  readonly allowBroadcast: boolean;
  readonly allowHandoffs: boolean;
  readonly replyPolicyMode: "explicit_only" | "coordinator_opt_in";
  readonly coordinatorPrincipalId: string | null;
  readonly canManageDeskChief: boolean;
  readonly deskChiefUpdating: boolean;
  readonly deskChiefError: string | null;
  readonly onUpdateDeskChief?: (principalId: string | null) => void;
  readonly onInsertDeskMention: () => void;
  readonly maxBotReplies: number;
  readonly activeBots: readonly ComposerMember[];
  readonly selectedBotIds: readonly string[];
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly mentionMenuOpen: boolean;
  readonly mentionOptions: readonly ComposerMentionOption[];
  readonly activeMentionIndex: number;
  readonly onSelectMention: (option: ComposerMentionOption) => void;
  readonly slashMenuOpen: boolean;
  readonly slashOptions: readonly SlashCommandOption[];
  readonly activeSlashIndex: number;
  readonly slashValidation: SlashCommandValidation | null;
  readonly onSelectSlashCommand: (option: SlashCommandOption) => void;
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
  readonly canAttachDocuments?: boolean;
  readonly documentCount?: number;
  readonly documentDragActive?: boolean;
  readonly onAttachDocumentClick?: () => void;
  readonly onAttachButtonElement?: (element: HTMLButtonElement | null) => void;
  readonly onComposerFormElement?: (element: HTMLElement | null) => void;
  readonly documentSheet?: DocumentUploadSheetProps | null;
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
  readonly canManageDeskChief?: boolean;
  readonly onUpdateReplyPolicy?: (replyPolicy: {
    readonly mode: "explicit_only" | "coordinator_opt_in";
    readonly coordinator_principal_id: string | null;
    readonly allow_broadcast: boolean;
    readonly allow_handoffs: boolean;
  }) => Promise<void> | void;
  readonly baseUrl?: string;
  readonly transport?: ComposerPreviewTransport;
  readonly onMessageSent?: (result: ComposerMessageCreated) => void;
  /** Hide document attachment button & dropzone for read-only viewers. */
  readonly canAttachDocuments?: boolean;
  /** Optional injectable document API client for tests. */
  readonly documentsClient?: RoomDocumentsApiClient;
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
  if (style.startsWith("insert:")) {
    const token = style.slice("insert:".length);
    const before = body.slice(0, start);
    const after = body.slice(end);
    const lead = before.length > 0 && !/\s$/.test(before) ? " " : "";
    const inserted = lead + token;
    const cursor = start + inserted.length;
    return { body: before + inserted + after, start: cursor, end: cursor };
  }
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

function formatVoiceElapsed(totalSeconds: number): string {
  const mins = Math.floor(totalSeconds / 60);
  const secs = totalSeconds % 60;
  return `${mins}:${secs < 10 ? "0" : ""}${secs}`;
}

export function RoomComposerView({
  roomTitle,
  roomKind,
  textareaId,
  previewRegionId,
  controlsPanelId,
  mentionListboxId,
  slashListboxId,
  slashValidationId,
  controlsOpen,
  emojiOpen,
  onToggleEmoji,
  onCloseEmoji,
  humansOnly,
  onToggleHumansOnly,
  voiceStatus,
  voiceConfigured,
  voiceLiveTranscript,
  voiceElapsedSeconds,
  voiceNotice,
  voiceError,
  onToggleVoice,
  onDismissVoiceFeedback,
  formatPanel,
  onFormatPanelChange,
  onToggleControls,
  draft,
  starters,
  activeStarterId,
  mode,
  allowBroadcast,
  replyPolicyMode,
  coordinatorPrincipalId,
  canManageDeskChief,
  deskChiefUpdating,
  deskChiefError,
  onUpdateDeskChief,
  onInsertDeskMention,
  maxBotReplies,
  activeBots,
  selectedBotIds,
  botAvatarByPrincipalId,
  mentionMenuOpen,
  mentionOptions,
  activeMentionIndex,
  onSelectMention,
  slashMenuOpen,
  slashOptions,
  activeSlashIndex,
  slashValidation,
  onSelectSlashCommand,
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
  canAttachDocuments = false,
  documentCount = 0,
  documentDragActive = false,
  onAttachDocumentClick,
  onAttachButtonElement,
  onComposerFormElement,
  documentSheet = null,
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
  const visibilityLabel = humansOnly
    ? preview
      ? `Visible only to ${preview.audience.length} ${
          preview.audience.length === 1 ? "human" : "humans"
        } in ${roomTitle} (hidden from bots)`
      : `Visible only to humans in ${roomTitle}`
    : preview
      ? `Visible to ${preview.audience.length} ${
          preview.audience.length === 1 ? "member" : "members"
        } in ${roomTitle} (${roomKind} room)`
      : `Visible to members of ${roomTitle}`;
  const broadcastResponders = preview?.responders ?? [];
  const responderCount = preview?.responders.length ?? 0;
  const deskChiefBot = coordinatorPrincipalId
    ? activeBots.find((bot) => bot.principal_id === coordinatorPrincipalId) ?? null
    : null;
  const hasDeskMentionInDraft = /\B@desk\b/i.test(draft);
  const compactModePill = humansOnly
    ? "Humans only"
    : mode === "broadcast"
      ? `Broadcast (${broadcastResponders.length})`
      : mode === "explicit_selection"
        ? parentContributionId && responderCount === 1
          ? `Asking ${broadcastResponders[0]!.display_name}`
          : `Selected (${selectedBotIds.length})`
        : hasDeskMentionInDraft && deskChiefBot
          ? `@desk swarm · ${deskChiefBot.display_name} synthesizes`
          : replyPolicyMode === "coordinator_opt_in" && deskChiefBot && responderCount <= 1
            ? `Desk Chief · ${deskChiefBot.display_name}`
            : responderCount > 0
              ? `Auto · ${responderCount} ${responderCount === 1 ? "bot" : "bots"}`
              : "Room policy";
  const emojiPopoverId = `${textareaId}-emoji-picker`;
  const agentsEnabled = !humansOnly;
  const voiceRecording = voiceStatus === "recording";
  const voiceTidying = voiceStatus === "tidying";

  const clampedActiveMentionIndex =
    mentionOptions.length > 0 ? Math.min(activeMentionIndex, mentionOptions.length - 1) : 0;
  const activeMentionOption = mentionMenuOpen ? mentionOptions[clampedActiveMentionIndex] : null;
  const clampedActiveSlashIndex =
    slashOptions.length > 0 ? Math.min(activeSlashIndex, slashOptions.length - 1) : 0;
  const activeSlashOption = slashMenuOpen ? slashOptions[clampedActiveSlashIndex] : null;
  const activeMenuOpen = slashMenuOpen || mentionMenuOpen;
  const activeListboxId = slashMenuOpen
    ? slashListboxId
    : mentionMenuOpen
      ? mentionListboxId
      : undefined;
  const activeDescendantId = slashMenuOpen
    ? activeSlashOption?.id
    : activeMentionOption?.id;
  const describedByIds =
    !slashMenuOpen && slashValidation !== null
      ? `${previewRegionId} ${slashValidationId}`
      : previewRegionId;

  return (
    <section aria-label="Room addressing composer" className="tq-room-composer"
      data-room-kind={roomKind}
      onKeyDown={(event) => {
        if (event.key === "Escape" && emojiOpen && !activeMenuOpen && !event.defaultPrevented) {
          event.preventDefault();
          onCloseEmoji();
          event.currentTarget.querySelector<HTMLButtonElement>('[data-testid="composer-emoji-btn"]')?.focus();
        }
        if (event.key === "Escape" && formatting && !activeMenuOpen && !event.defaultPrevented) {
          event.preventDefault();
          onFormatPanelChange("closed");
          event.currentTarget.querySelector<HTMLButtonElement>(".tq-format-trigger")?.focus();
        }
        if (event.key === "Escape" && controlsOpen && !activeMenuOpen && !event.defaultPrevented) {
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

          {canManageDeskChief && onUpdateDeskChief && activeBots.length > 0 ? (
            <div
              style={{
                display: "flex",
                flexWrap: "wrap",
                alignItems: "center",
                gap: "8px",
                padding: "8px 10px",
                backgroundColor: "var(--nw-panel-bg)",
                border: "1px solid var(--nw-hairline)",
                borderRadius: "var(--nw-radius)",
              }}
              data-testid="room-desk-chief-control"
            >
              <label
                htmlFor={`${controlsPanelId}-desk-chief`}
                style={{
                  fontSize: "var(--nw-size-note)",
                  fontWeight: 600,
                  color: "var(--nw-ink)",
                }}
              >
                Channel Desk Chief
              </label>
              <select
                id={`${controlsPanelId}-desk-chief`}
                data-testid="room-controls-desk-chief-select"
                className="tq-room-input"
                style={{ flex: "1 1 180px", minWidth: "160px", padding: "4px 8px" }}
                value={coordinatorPrincipalId ?? ""}
                disabled={disabled || isReadOnlyRoom || deskChiefUpdating}
                onChange={(event) => onUpdateDeskChief(event.target.value || null)}
              >
                {activeBots.map((bot) => (
                  <option key={bot.principal_id} value={bot.principal_id}>
                    {bot.display_name} ({bot.handle ?? "bot"})
                  </option>
                ))}
                <option value="">None (explicit @mentions only)</option>
              </select>
              <span style={{ fontSize: "var(--nw-size-label)", color: "var(--nw-dim)" }}>
                1 per channel, owned by room owner, synthesizes @desk
              </span>
              {deskChiefError ? (
                <span role="alert" style={{ fontSize: "var(--nw-size-label)", color: "var(--nw-dissent-ink)", width: "100%" }}>
                  {deskChiefError}
                </span>
              ) : null}
            </div>
          ) : null}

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
        ref={onComposerFormElement}
        onSubmit={onSubmit}
        className={`tq-composer-form${documentDragActive ? " is-drag-over" : ""}`}
        style={{ position: "relative", display: "flex", flexDirection: "column", gap: "6px" }}
        data-testid="composer-form"
      >
        {documentDragActive ? (
          <div className="tq-composer-dropzone-overlay" aria-hidden="true" data-testid="composer-dropzone-overlay">
            Drop PDF, CSV, Markdown, or TXT to choose visibility scope
          </div>
        ) : null}
        <SlashCommandMenu
          listboxId={slashListboxId}
          open={slashMenuOpen}
          options={slashOptions}
          activeIndex={activeSlashIndex}
          onSelect={onSelectSlashCommand}
          validationId={slashValidationId}
          validation={slashValidation}
        />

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

        {emojiOpen ? (
          <div
            id={emojiPopoverId}
            className="tq-composer-emoji-popover"
            data-testid="composer-emoji-popover"
          >
            <ComposerEmojiPicker
              disabled={disabled || isReadOnlyRoom || sending}
              onPick={(insertText) => applyFormat(`insert:${insertText}`)}
            />
          </div>
        ) : null}

        {voiceRecording || voiceTidying || voiceNotice || voiceError ? (
          <div
            className={`tq-voice-banner${voiceRecording ? " is-recording" : ""}${voiceError ? " is-error" : ""}`}
            data-testid="voice-live-banner"
            role={voiceError ? "alert" : "status"}
            aria-live="polite"
          >
            <div className="tq-voice-banner-head">
              {voiceRecording ? (
                <>
                  <span className="tq-voice-live-dot" aria-hidden="true" />
                  <strong className="tq-voice-banner-title">
                    Anvil Voice · Listening ({formatVoiceElapsed(voiceElapsedSeconds)})
                  </strong>
                  <span className="tq-voice-banner-hint">Click Stop to tidy dictation</span>
                </>
              ) : voiceTidying ? (
                <>
                  <span className="tq-voice-live-dot is-tidying" aria-hidden="true" />
                  <strong className="tq-voice-banner-title">
                    Tidying dictation with Anvil Voice…
                  </strong>
                </>
              ) : voiceError ? (
                <span className="tq-voice-banner-error">{voiceError}</span>
              ) : (
                <span className="tq-voice-banner-notice">{voiceNotice}</span>
              )}
              {!voiceRecording && !voiceTidying ? (
                <button
                  type="button"
                  className="tq-voice-dismiss-btn"
                  aria-label="Dismiss voice status"
                  onClick={onDismissVoiceFeedback}
                >
                  ×
                </button>
              ) : null}
            </div>
            {(voiceRecording || voiceTidying) && (
              <div className="tq-voice-live-transcript" data-testid="voice-live-transcript">
                {voiceLiveTranscript || "Speak now — live transcription will appear here…"}
              </div>
            )}
          </div>
        ) : null}

        <label htmlFor={textareaId} className="nw-sr-only">
          Draft message
        </label>

        <div className={`tq-composer-input-row${humansOnly ? " is-humans-only" : ""}`}>
          <textarea
            id={textareaId}
            ref={onTextareaElement}
            className="tq-composer-textarea"
            rows={1}
            value={draft}
            maxLength={8000}
            disabled={disabled || isReadOnlyRoom || sending}
            role={activeMenuOpen ? "combobox" : undefined}
            aria-expanded={activeMenuOpen ? true : undefined}
            aria-controls={activeListboxId}
            aria-activedescendant={activeDescendantId}
            aria-autocomplete={activeMenuOpen ? "list" : undefined}
            aria-describedby={describedByIds}
            placeholder={
              humansOnly
                ? "Message humans only (hidden from bots)…"
                : roomTitle
                  ? `Message ${roomTitle}…`
                  : "Message…"
            }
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

          <div className="tq-composer-action-rail">
            <div className="tq-composer-action-group tq-composer-action-group--left">
              <button
                type="button"
                className={`tq-icon-btn tq-composer-emoji-btn${emojiOpen ? " is-active" : ""}`}
                data-testid="composer-emoji-btn"
                aria-label="Emojis and trend icons"
                aria-expanded={emojiOpen}
                aria-controls={emojiOpen ? emojiPopoverId : undefined}
                data-tooltip="Emojis & trend icons"
                disabled={disabled || isReadOnlyRoom || sending}
                onClick={() => {
                  if (controlsOpen) onToggleControls();
                  onFormatPanelChange("closed");
                  onToggleEmoji();
                }}
              >
                <SmileIcon size={16} />
              </button>

              <button
                type="button"
                className={`tq-icon-btn tq-audience-toggle-btn${agentsEnabled ? " is-agents-on" : " is-humans-only"}`}
                data-testid="composer-audience-toggle"
                aria-pressed={agentsEnabled}
                aria-label={
                  agentsEnabled
                    ? "Talking to humans and agents — click for humans only"
                    : "Talking to humans only — click to include agents"
                }
                data-tooltip={
                  agentsEnabled
                    ? "Humans + Agents — bots can see & reply"
                    : "Humans only — hidden from bots"
                }
                disabled={disabled || isReadOnlyRoom || sending}
                onClick={onToggleHumansOnly}
              >
                {agentsEnabled ? <BotIcon size={16} /> : <PeopleIcon size={16} />}
              </button>
            </div>

            <div className="tq-composer-action-group tq-composer-action-group--right">
              <span className="tq-key-hint" aria-hidden="true">Ctrl + Enter</span>

              <button
                type="button"
                className={`tq-icon-btn tq-voice-btn${voiceRecording ? " is-recording" : ""}${voiceTidying ? " is-tidying" : ""}`}
                data-testid="composer-voice-btn"
                data-voice-state={voiceStatus}
                aria-pressed={voiceRecording}
                aria-busy={voiceTidying || undefined}
                aria-label={
                  voiceRecording
                    ? "Stop recording and tidy dictation"
                    : voiceTidying
                      ? "Tidying dictation with Anvil Voice…"
                      : "Dictate with Anvil Voice"
                }
                data-tooltip={
                  voiceRecording
                    ? "Stop & tidy dictation"
                    : voiceTidying
                      ? "Tidying dictation…"
                      : voiceConfigured === false
                        ? "Anvil Voice (live mode only)"
                        : "Dictate with Anvil Voice"
                }
                disabled={disabled || isReadOnlyRoom || sending || voiceTidying}
                onClick={onToggleVoice}
              >
                {voiceRecording ? <StopSquareIcon size={15} /> : <MicIcon size={16} />}
              </button>

              <button
                type="submit"
                className="tq-send-icon-btn tq-composer-send-btn"
                disabled={disabled || isReadOnlyRoom || !canSend || voiceRecording || voiceTidying}
                aria-label={sending ? "Sending…" : "Send"}
                data-tooltip={sending ? "Sending…" : "Send (Ctrl+Enter)"}
                aria-busy={sending || undefined}
              >
                <ArrowUpIcon size={16} />
              </button>
            </div>
          </div>
        </div>

        <div className="tq-composer-meta-row">
          <div className="tq-composer-meta-tools">
            <button
              type="button"
              className={`tq-icon-btn tq-meta-tool-btn tq-composer-controls-btn${effectiveControlsOpen ? " is-active" : ""}`}
              data-testid="room-controls-button"
              aria-label="Room controls"
              aria-expanded={effectiveControlsOpen}
              aria-controls={effectiveControlsOpen ? controlsPanelId : undefined}
              data-tooltip="Room controls & responder mode"
              disabled={disabled || isReadOnlyRoom}
              onClick={(event) => {
                const composer = event.currentTarget.closest("section");
                onCloseEmoji();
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

            <button
              type="button"
              className={`tq-icon-btn tq-meta-tool-btn tq-format-trigger${formatting ? " is-active" : ""}`}
              aria-label="Format message"
              data-tooltip="Format message"
              aria-expanded={formatting}
              aria-controls={formatting ? formatId : undefined}
              disabled={disabled || isReadOnlyRoom || sending}
              onClick={(event) => {
                if (controlsOpen) onToggleControls();
                onCloseEmoji();
                onFormatPanelChange(formatting ? "closed" : "editing");
                if (!formatting && event.detail === 0) {
                  requestAnimationFrame(() => document.getElementById(formatId)?.querySelector("select")?.focus());
                }
              }}
            >
              <FormatIcon size={15} />
            </button>

            {canAttachDocuments && onAttachDocumentClick ? (
              <button
                ref={onAttachButtonElement}
                type="button"
                className={`tq-icon-btn tq-meta-tool-btn tq-doc-attach-btn${documentCount > 0 ? " has-docs" : ""}`}
                data-testid="composer-attach-btn"
                aria-label={
                  documentCount > 0
                    ? `Attach document (${documentCount} attached)`
                    : "Attach document"
                }
                data-tooltip="Attach document (PDF, CSV, MD, TXT)"
                disabled={disabled || isReadOnlyRoom || sending}
                onClick={() => {
                  if (controlsOpen) onToggleControls();
                  onCloseEmoji();
                  onFormatPanelChange("closed");
                  onAttachDocumentClick();
                }}
              >
                <PaperclipIcon size={15} />
              </button>
            ) : null}

            {activeBots.length > 0 && !isReadOnlyRoom && !humansOnly ? (
              <button
                type="button"
                className="tq-desk-swarm-btn"
                data-testid="composer-desk-swarm-btn"
                disabled={disabled || sending}
                title={
                  deskChiefBot
                    ? `Ask all bots in parallel; ${deskChiefBot.display_name} synthesizes one reply`
                    : "Ask all bots on the desk in parallel"
                }
                onClick={onInsertDeskMention}
              >
                @desk
              </button>
            ) : null}
          </div>

          <span className="tq-composer-visibility" data-room-visibility="true">
            {humansOnly ? <LockIcon size={13} /> : <PeopleIcon size={14} />} {visibilityLabel}
          </span>
          <span className={`tq-audience-mode${humansOnly ? " is-humans-only" : ""}`}>
            {compactModePill}
          </span>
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
      {documentSheet ? <DocumentUploadSheet {...documentSheet} /> : null}
    </section>
  );
}

function buildReplyPolicyPatch(
  nextPrincipalId: string | null,
  allowBroadcast: boolean,
  allowHandoffs: boolean,
) {
  return {
    mode: (nextPrincipalId ? "coordinator_opt_in" : "explicit_only") as
      | "explicit_only"
      | "coordinator_opt_in",
    coordinator_principal_id: nextPrincipalId,
    allow_broadcast: allowBroadcast,
    allow_handoffs: allowHandoffs,
  };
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
  canManageDeskChief = false,
  onUpdateReplyPolicy,
  baseUrl,
  transport,
  onMessageSent,
  canAttachDocuments = true,
  documentsClient,
}: RoomComposerProps) {
  const controlsPanelId = useId();
  const [controlsOpen, setControlsOpen] = useState(false);
  const [emojiOpen, setEmojiOpen] = useState(false);
  const [formatPanel, setFormatPanel] = useState<FormatPanel>("closed");
  const [deskChiefUpdating, setDeskChiefUpdating] = useState(false);
  const [deskChiefError, setDeskChiefError] = useState<string | null>(null);
  const activeHumans = members.filter(
    (member) => member.kind === "human" && member.status === "active",
  );
  const docCtrl = useComposerDocuments({
    roomId,
    roomTitle,
    isSharedRoom: activeHumans.length > 1,
    canAttachDocuments,
    disabled,
    isReadOnlyRoom: policy.room_status !== "active",
    client: documentsClient,
  });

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

  const handleUpdateDeskChief = (nextPrincipalId: string | null) => {
    if (!onUpdateReplyPolicy || deskChiefUpdating) return;
    setDeskChiefUpdating(true);
    setDeskChiefError(null);
    void Promise.resolve(
      onUpdateReplyPolicy(
        buildReplyPolicyPatch(
          nextPrincipalId,
          policy.reply_policy.allow_broadcast,
          policy.reply_policy.allow_handoffs,
        ),
      ),
    )
      .catch((err: unknown) => {
        setDeskChiefError(
          err instanceof Error ? err.message : "Could not update Desk Chief.",
        );
      })
      .finally(() => {
        setDeskChiefUpdating(false);
      });
  };

  const handleInsertDeskMention = () => {
    const current = controller.draft;
    if (!/\B@desk\b/i.test(current)) {
      const next = current.trim().length === 0 ? "@desk " : `@desk ${current}`;
      controller.updateDraft(next, next.length);
    }
    requestAnimationFrame(() => {
      const el = document.getElementById(controller.textareaId);
      if (el instanceof HTMLTextAreaElement) {
        el.focus();
      }
    });
  };

  return (
    <RoomComposerView
      roomTitle={roomTitle}
      roomKind={roomKind}
      textareaId={controller.textareaId}
      previewRegionId={controller.previewRegionId}
      controlsPanelId={controlsPanelId}
      mentionListboxId={controller.mentionListboxId}
      slashListboxId={controller.slashListboxId}
      slashValidationId={controller.slashValidationId}
      controlsOpen={controlsOpen}
      emojiOpen={emojiOpen}
      onToggleEmoji={() => setEmojiOpen((open) => !open)}
      onCloseEmoji={() => setEmojiOpen(false)}
      humansOnly={controller.humansOnly}
      onToggleHumansOnly={controller.toggleHumansOnly}
      voiceStatus={controller.voiceStatus}
      voiceConfigured={controller.voiceConfigured}
      voiceLiveTranscript={controller.voiceLiveTranscript}
      voiceElapsedSeconds={controller.voiceElapsedSeconds}
      voiceNotice={controller.voiceNotice}
      voiceError={controller.voiceError}
      onToggleVoice={controller.toggleVoiceRecording}
      onDismissVoiceFeedback={controller.dismissVoiceFeedback}
      formatPanel={formatPanel}
      onFormatPanelChange={setFormatPanel}
      onToggleControls={() => setControlsOpen((open) => !open)}
      draft={controller.draft}
      starters={starters}
      activeStarterId={controller.activeStarterId}
      mode={controller.mode}
      allowBroadcast={policy.reply_policy.allow_broadcast}
      allowHandoffs={policy.reply_policy.allow_handoffs}
      replyPolicyMode={policy.reply_policy.mode}
      coordinatorPrincipalId={policy.reply_policy.coordinator_principal_id ?? null}
      canManageDeskChief={canManageDeskChief}
      deskChiefUpdating={deskChiefUpdating}
      deskChiefError={deskChiefError}
      onUpdateDeskChief={onUpdateReplyPolicy ? handleUpdateDeskChief : undefined}
      onInsertDeskMention={handleInsertDeskMention}
      maxBotReplies={policy.execution_limits.max_bot_replies_per_message}
      activeBots={activeBots}
      selectedBotIds={controller.selectedBotIds}
      botAvatarByPrincipalId={botAvatarByPrincipalId}
      mentionMenuOpen={controller.mentionMenuOpen}
      mentionOptions={controller.mentionOptions}
      activeMentionIndex={controller.activeMentionIndex}
      onSelectMention={controller.handleSelectMention}
      slashMenuOpen={controller.slashMenuOpen}
      slashOptions={controller.slashOptions}
      activeSlashIndex={controller.activeSlashIndex}
      slashValidation={controller.slashValidation}
      onSelectSlashCommand={controller.handleSelectSlashCommand}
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
      canAttachDocuments={canAttachDocuments}
      documentCount={docCtrl.documentCount}
      documentDragActive={docCtrl.documentDragActive}
      onAttachDocumentClick={docCtrl.onAttachDocumentClick}
      onAttachButtonElement={docCtrl.onAttachButtonElement}
      onComposerFormElement={docCtrl.onComposerFormElement}
      documentSheet={docCtrl.sheetProps}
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
