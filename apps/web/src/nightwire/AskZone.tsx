import { useState } from "react";
import type { FormEventHandler, KeyboardEventHandler, MouseEvent } from "react";

import { BotAvatar } from "../components/BotAvatar";
import { ChevronIcon, SendIcon } from "../components/Icons";

import {
  useAskZoneController,
  type AskZoneControllerReplyTarget as AskReplyTarget,
  type AskZoneNormalizedReplyTarget as AskNormalizedReplyTarget,
  type AskZonePreviewTransport as AskPreviewTransport,
  type AskZoneResolvedResponderChip as AskResolvedResponderChip,
  type AskZoneResponderPreviewModel as AskResponderPreviewModel,
} from "../hooks/useAddressingPreview";
import type {
  AskZoneSubmitPayload,
  MentionAutocompleteOption,
  WireMessagePreviewRequest,
  WireMessagePreviewResult,
  WireParentMessageSummary,
  WireParticipant,
  WireProblem,
  WireStarterPrompt,
} from "./mentions";

export type {
  AskNormalizedReplyTarget,
  AskPreviewTransport,
  AskReplyTarget,
  AskResolvedResponderChip,
  AskResponderPreviewModel,
  AskZoneSubmitPayload,
  WireProblem,
  WireStarterPrompt,
};
export type AskZoneMode = "synthetic" | "live";

export interface AskInputRef {
  current: HTMLInputElement | null;
}

export interface AskZoneProps {
  /** Authoritative starter prompt chips rendered above the ask input. */
  readonly starters?: readonly WireStarterPrompt[];
  /** Currently active starter_id highlighted as selected. */
  readonly activeStarterId?: string | null;
  /** Room participants used to resolve `@agent` mentions into `addressed_principal_ids`. */
  readonly participants?: readonly WireParticipant[];
  /** Operating mode controlling the right-hand hint copy (`authored demo scenarios` vs `live desk`). */
  readonly mode?: AskZoneMode;
  /** Optional room profile hint for shared vs personal composer guidance. */
  readonly roomPolicyMode?: "personal" | "shared";
  /** Controlled draft value; omit for uncontrolled local draft state. */
  readonly value?: string;
  /** Controlled draft change handler. */
  readonly onValueChange?: (nextValue: string) => void;
  /** Optional external input ref (e.g. for BookPanel click-to-populate & focus). */
  readonly inputRef?: AskInputRef;
  /** Optional callback ref receiving the underlying ask input element. */
  readonly onInputElement?: (element: HTMLInputElement | null) => void;
  /**
   * Submission handler invoked for form submit and `action_mode: "submit"` starter chip clicks.
   * Return `true` (or resolve to `true`) to clear an uncontrolled draft on accepted submission;
   * returning `false`, rejecting, or leaving `undefined` preserves the pending draft.
   */
  readonly onSubmit: (payload: AskZoneSubmitPayload) => boolean | void | Promise<boolean | void>;
  /** Optional active reply target rendered as a `↳ Replying to <author>: "<snippet>"` banner above the input. */
  readonly replyTarget?: AskReplyTarget | WireParentMessageSummary | null;
  /** Callback invoked when the user clears the active reply target via `×` or `Escape`. */
  readonly onClearReply?: () => void;
  /** Active room identifier used with `previewTransport` for server addressing previews. */
  readonly roomId?: string | null;
  /** Controlled server `RoomMessagePreviewResult` from `POST /api/v1/rooms/{room_id}/messages/preview`. */
  readonly previewResult?: WireMessagePreviewResult | null;
  /** Optional callback invoking `POST /api/v1/rooms/{room_id}/messages/preview`. */
  readonly onPreviewAddressing?: (
    request: WireMessagePreviewRequest,
  ) => Promise<WireMessagePreviewResult>;
  /** Optional typed preview transport for server addressing preview. */
  readonly previewTransport?: AskPreviewTransport | null;
  /** Debounce interval in milliseconds for server addressing preview calls (defaults to 150ms). */
  readonly previewDebounceMs?: number;
  /** True when a DeskRail agent filter is currently active (enables `Escape` to clear filter). */
  readonly hasActiveFilter?: boolean;
  /** Optional human-readable active display filter label (e.g. `VIGIL`); display-only, never alters responders. */
  readonly activeFilterLabel?: string | null;
  /** Optional display filter principal_ids echoed to preview for server audit only (`display_filter_ignored: true`). */
  readonly activeDisplayFilterPrincipalIds?: readonly string[];
  /** Callback invoked on `Escape` when `hasActiveFilter` is true; never wipes the draft text. */
  readonly onClearFilter?: () => void;
  /** True while a submission request is in flight (disables submit button with `aria-busy`). */
  readonly isSubmitting?: boolean;
  /** True when the ask controls should be disabled (e.g. empty roster). */
  readonly disabled?: boolean;
  /** Server RFC 9457 Problem displayed inline while preserving the pending draft. */
  readonly error?: WireProblem | null;
  /** Maximum prompt length in Unicode scalar characters (defaults to 4000, matching OpenAPI/server). */
  readonly maxLength?: number;
  /** Optional submit button label. */
  readonly submitLabel?: string;
  /** Optional input placeholder text. */
  readonly placeholder?: string;
  /** Optional prefix scoping the input, listbox, preview, and inline error IDs. */
  readonly idPrefix?: string;
}

const DEFAULT_MAX_PROMPT_LENGTH = 4000;
const DEFAULT_PREVIEW_DEBOUNCE_MS = 150;

export interface AskZoneViewProps {
  readonly starters: readonly WireStarterPrompt[];
  readonly activeStarterId: string | null;
  readonly mode: AskZoneMode;
  readonly roomPolicyMode?: "personal" | "shared";
  readonly draft: string;
  readonly disabled: boolean;
  readonly isSubmitting: boolean;
  readonly error: WireProblem | null;
  readonly localError: string | null;
  readonly inputId: string;
  readonly errorId: string;
  readonly mentionListboxId: string;
  readonly submitLabel: string;
  readonly placeholder: string;
  readonly examplesOpen: boolean;
  readonly onChangeExamples: (open: boolean) => void;
  readonly replyTarget: AskNormalizedReplyTarget | null;
  readonly mentionMenuOpen: boolean;
  readonly mentionOptions: readonly MentionAutocompleteOption[];
  readonly activeMentionIndex: number;
  readonly responderPreview: AskResponderPreviewModel;
  readonly onInputElement: (element: HTMLInputElement | null) => void;
  readonly onDraftChange: (nextValue: string, selectionStart?: number | null) => void;
  readonly onInputKeyDown: KeyboardEventHandler<HTMLInputElement>;
  readonly onSelectMention: (option: MentionAutocompleteOption) => void;
  readonly onClearReply?: () => void;
  readonly onFormSubmit: FormEventHandler<HTMLElement>;
  readonly onStarterClick: (
    starter: WireStarterPrompt,
    event: MouseEvent<HTMLButtonElement>,
  ) => void;
}

export function AskZoneView({
  starters,
  activeStarterId,
  mode,
  roomPolicyMode,
  draft,
  disabled,
  isSubmitting,
  error,
  localError,
  inputId,
  errorId,
  mentionListboxId,
  submitLabel,
  placeholder,
  examplesOpen,
  onChangeExamples,
  replyTarget,
  mentionMenuOpen,
  mentionOptions,
  activeMentionIndex,
  responderPreview,
  onInputElement,
  onDraftChange,
  onInputKeyDown,
  onSelectMention,
  onClearReply,
  onFormSubmit,
  onStarterClick,
}: AskZoneViewProps) {
  const hasProblem = Boolean(error || localError);
  const hasEditableStarters = starters.some(
    (starter) => starter.action_mode === "populate_draft",
  );
  const modeHint =
    roomPolicyMode === "shared"
      ? "Shared room: mentions-only · starters edit first"
      : roomPolicyMode === "personal"
        ? "Personal desk: @desk convenes thread + Brief"
        : hasEditableStarters
          ? "Shared room: mentions-only · starters edit first"
          : mode === "live"
            ? "live desk"
            : "authored demo scenarios";

  const activeOption =
    mentionMenuOpen && mentionOptions.length > 0
      ? mentionOptions[Math.min(activeMentionIndex, mentionOptions.length - 1)]
      : null;
  const activeOptionDomId = activeOption
    ? `${mentionListboxId}-${activeOption.id}`
    : undefined;

  return (
    <div className="nightwire-ask-zone ask-zone">
      {mentionMenuOpen && mentionOptions.length > 0 ? (
        <div
          className="nightwire-mention-popover mention-popover"
          data-mention-popover="open"
        >
          <div className="nightwire-mention-pop-head mention-pop-head" aria-hidden="true">
            <span className="nightwire-micro">Choose a specialist · ↑ ↓ Enter</span>
            <span className="nightwire-micro">Esc closes</span>
          </div>
          <div
            id={mentionListboxId}
            role="listbox"
            aria-label="Mention a specialist or room desk"
          >
            {mentionOptions.map((option, index) => {
              const isSelected = index === activeMentionIndex;
              return (
                <button
                  key={option.id}
                  id={`${mentionListboxId}-${option.id}`}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  tabIndex={-1}
                  className={
                    isSelected
                      ? "nightwire-mention-opt mention-opt is-active"
                      : "nightwire-mention-opt mention-opt"
                  }
                  data-pick-mention={option.handle}
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={() => onSelectMention(option)}
                >
                  <BotAvatar displayName={option.handle} size={26} />
                  <span className="nightwire-mention-opt-handle">{option.handle}</span>
                  <span className="nightwire-mention-opt-role mention-opt-role">
                    {option.role}
                  </span>
                  <span className="nightwire-mention-opt-tag mention-opt-tag">
                    {option.tag}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      ) : null}

      {replyTarget ? (
        <div
          className="nightwire-reply-preview reply-preview"
          role="status"
          aria-label={`Replying to ${replyTarget.author_name}`}
          data-reply-target-id={replyTarget.contribution_id}
        >
          <span className="nightwire-reply-preview-text reply-preview-text">
            {replyTarget.restricted_by_history_boundary ? (
              <>↳ Replying to earlier message (restricted by history boundary)</>
            ) : (
              <>
                ↳ Replying to <strong>{replyTarget.author_name}</strong>
                {replyTarget.excerpt ? <>: &ldquo;{replyTarget.excerpt}&rdquo;</> : null}
              </>
            )}
          </span>
          {onClearReply ? (
            <button
              type="button"
              className="nightwire-reply-clear mini-btn"
              aria-label="Cancel reply"
              onClick={onClearReply}
            >
              ×
            </button>
          ) : null}
        </div>
      ) : null}

      {responderPreview.visible ? (
        <div
          className="nightwire-mention-preview mention-preview"
          role="status"
          aria-live="polite"
          aria-label="Addressing preview"
          data-preview-source={responderPreview.source}
          data-display-filter-ignored="true"
          data-desk-convened={responderPreview.deskConvened ? "true" : "false"}
        >
          <div className="nightwire-mention-preview-l mention-preview-l">
            <span className="nightwire-micro nightwire-mention-preview-label">
              Replies from
            </span>
            {responderPreview.deskConvened ? (
              <span
                className="nightwire-mp-chip mp-chip is-desk"
                data-desk-convened-chip="true"
              >
                @desk · thread and brief
              </span>
            ) : null}
            {responderPreview.responders.map((responder) => (
              <span
                key={responder.id}
                className="nightwire-mp-chip mp-chip"
                data-responder-chip={responder.id}
              >
                {responder.label}
              </span>
            ))}
            {responderPreview.unknownMentions.map((unknownHandle) => (
              <span
                key={`unknown-${unknownHandle}`}
                className="nightwire-mp-chip mp-chip is-warn"
                data-unknown-mention={unknownHandle}
              >
                Unknown {unknownHandle} · ignored
              </span>
            ))}
            {responderPreview.ambiguousMentions.map((ambiguousHandle) => (
              <span
                key={`ambiguous-${ambiguousHandle}`}
                className="nightwire-mp-chip mp-chip is-warn"
                data-ambiguous-mention={ambiguousHandle}
              >
                Ambiguous {ambiguousHandle}
              </span>
            ))}
          </div>
          <span
            className="nightwire-mp-filter mp-filter"
            data-display-filter-status="unchanged"
          >
            Filter unchanged ({responderPreview.filterLabel})
          </span>
        </div>
      ) : null}

      {starters.length > 0 ? (
        <div
          className="nightwire-chips starter-row"
          role="group"
          aria-label="Example questions"
          data-open={examplesOpen}
          onBlur={(event) => {
            if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) {
              onChangeExamples(false);
            }
          }}
          onKeyDown={(event) => {
            if (event.key === "Escape" && examplesOpen) {
              event.preventDefault();
              onChangeExamples(false);
              event.currentTarget.querySelector<HTMLButtonElement>(".nightwire-examples")?.focus();
            }
          }}
        >
          <span className="nightwire-micro nightwire-chips-label">{hasEditableStarters ? "Examples" : "Ask now"}</span>
          <button type="button" className="nightwire-examples" aria-expanded={examplesOpen}
            onClick={() => onChangeExamples(!examplesOpen)}>
            Examples <ChevronIcon direction={examplesOpen ? "up" : "down"} />
          </button>
          <div className="nightwire-suggestions">
          {starters.map((starter) => {
            const isActive = activeStarterId === starter.starter_id;
            const actionMode = starter.action_mode ?? "submit";
            const isEditableStarter = actionMode === "populate_draft";
            const alreadyPrefixed = /^edit\b/i.test(starter.label.trim());
            const chipClasses = [
              "nightwire-chip",
              "starter-chip",
              isActive ? "is-on" : "",
              isEditableStarter ? "is-edit" : "",
            ]
              .filter(Boolean)
              .join(" ");

            return (
              <button
                key={starter.starter_id}
                type="button"
                className={chipClasses}
                aria-pressed={isActive}
                disabled={disabled || isSubmitting}
                data-starter-id={starter.starter_id}
                data-action-mode={actionMode}
                title={
                  isEditableStarter
                    ? "Populates an editable draft before sending"
                    : "Click to submit, or Shift+Click to edit before sending"
                }
                onClick={(event) => {
                  onChangeExamples(false);
                  onStarterClick(starter, event);
                }}
              >
                {isEditableStarter && !alreadyPrefixed ? "Edit · " : null}
                {starter.label}
              </button>
            );
          })}
          </div>
        </div>
      ) : null}

      <form className="nightwire-ask ask-row" onSubmit={onFormSubmit} autoComplete="off">
        <label className="nightwire-sr-only" htmlFor={inputId}>
          Ask the desk
        </label>
        <input
          id={inputId}
          ref={onInputElement}
          className="nightwire-ask-input"
          type="text"
          value={draft}
          onChange={(event) => {
            const nextVal = event.target.value;
            const caret =
              document.activeElement === event.target &&
              typeof event.target.selectionStart === "number"
                ? event.target.selectionStart
                : nextVal.length;
            onDraftChange(nextVal, caret);
          }}
          onKeyDown={onInputKeyDown}
          placeholder={placeholder}
          aria-label="Ask the desk"
          aria-autocomplete="list"
          aria-controls={mentionMenuOpen && mentionOptions.length > 0 ? mentionListboxId : undefined}
          aria-activedescendant={activeOptionDomId}
          aria-invalid={hasProblem || undefined}
          aria-describedby={hasProblem ? errorId : `${inputId}-help`}
          disabled={disabled}
        />
        <span className="nightwire-ask-kbd" aria-hidden="true">Enter</span>
        <button
          type="submit"
          className="nightwire-ask-send"
          disabled={disabled}
          aria-disabled={isSubmitting || undefined}
          aria-label={submitLabel}
          title="Send (Enter)"
          data-tooltip="Send"
          aria-busy={isSubmitting || undefined}
        >
          <SendIcon size={18} />
        </button>
      </form>

      <div id={`${inputId}-help`} className="nightwire-ask-hint nightwire-sr-only">
        <span>Enter sends. Type @ to address a specialist. Press / to focus this field.</span>
        <span>{modeHint}</span>
      </div>

      {hasProblem ? (
        <div id={errorId} className="nightwire-problem-inline" role="alert">
          {localError ? (
            <>
              <span className="nightwire-problem-title">Validation failed</span>
              <span className="nightwire-problem-detail">{localError}</span>
            </>
          ) : error ? (
            <>
              <span className="nightwire-problem-title">{error.title}</span>
              <span className="nightwire-problem-detail">{error.detail}</span>
              {error.errors && error.errors.length > 0 ? (
                <ul className="nightwire-problem-fields">
                  {error.errors.map((fieldError, index) => (
                    <li key={`${fieldError.field}-${fieldError.code}-${index}`}>
                      {fieldError.field}: {fieldError.message}
                    </li>
                  ))}
                </ul>
              ) : null}
            </>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

export function AskZone({
  starters = [],
  activeStarterId = null,
  participants = [],
  mode = "synthetic",
  roomPolicyMode,
  value,
  onValueChange,
  inputRef,
  onInputElement,
  onSubmit,
  replyTarget = null,
  onClearReply,
  roomId = null,
  previewResult,
  onPreviewAddressing,
  previewTransport = null,
  previewDebounceMs = DEFAULT_PREVIEW_DEBOUNCE_MS,
  hasActiveFilter = false,
  activeFilterLabel = null,
  activeDisplayFilterPrincipalIds,
  onClearFilter,
  isSubmitting = false,
  disabled = false,
  error = null,
  maxLength = DEFAULT_MAX_PROMPT_LENGTH,
  submitLabel = "Send",
  placeholder = "Ask the desk…",
  idPrefix = "nightwire",
}: AskZoneProps) {
  const [examplesOpen, setExamplesOpen] = useState(false);
  const controller = useAskZoneController({
    participants,
    value,
    onValueChange,
    inputRef,
    onInputElement,
    onSubmit,
    replyTarget,
    onClearReply,
    roomId,
    previewResult,
    onPreviewAddressing,
    previewTransport,
    previewDebounceMs,
    hasActiveFilter,
    activeFilterLabel,
    activeDisplayFilterPrincipalIds,
    onClearFilter,
    isSubmitting,
    disabled,
    maxLength,
  });

  return (
    <AskZoneView
      starters={starters}
      activeStarterId={activeStarterId}
      mode={mode}
      roomPolicyMode={roomPolicyMode}
      draft={controller.draft}
      disabled={disabled}
      isSubmitting={isSubmitting}
      error={error}
      localError={controller.localError}
      inputId={`${idPrefix}-ask-input`}
      errorId={`${idPrefix}-ask-error`}
      mentionListboxId={`${idPrefix}-mention-listbox`}
      submitLabel={submitLabel}
      placeholder={placeholder}
      examplesOpen={examplesOpen}
      onChangeExamples={setExamplesOpen}
      replyTarget={controller.replyTarget}
      mentionMenuOpen={controller.mentionMenuOpen}
      mentionOptions={controller.mentionOptions}
      activeMentionIndex={controller.activeMentionIndex}
      responderPreview={controller.responderPreview}
      onInputElement={controller.handleInputElement}
      onDraftChange={controller.handleDraftChange}
      onInputKeyDown={controller.handleInputKeyDown}
      onSelectMention={controller.handleSelectMention}
      onClearReply={onClearReply}
      onFormSubmit={controller.handleFormSubmit}
      onStarterClick={controller.handleStarterClick}
    />
  );
}
