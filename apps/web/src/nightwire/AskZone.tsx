import { useCallback, useEffect, useRef, useState, type FormEventHandler } from "react";

import {
  buildAskSubmitPayload,
  type AskZoneSubmitPayload,
  type WireParticipant,
  type WireProblem,
  type WireStarterPrompt,
} from "./mentions";

export type { AskZoneSubmitPayload, WireStarterPrompt, WireProblem };
export type AskZoneMode = "synthetic" | "live";

export interface AskInputRef {
  current: HTMLInputElement | null;
}

export interface AskZoneProps {
  /** Authoritative starter prompt chips rendered above the ask input. */
  readonly starters?: readonly WireStarterPrompt[];
  /** Currently active starter_id highlighted with solid amber fill. */
  readonly activeStarterId?: string | null;
  /** Room participants used to resolve `@agent` mentions into `addressed_principal_ids`. */
  readonly participants?: readonly WireParticipant[];
  /** Operating mode controlling the right-hand hint copy (`authored demo scenarios` vs `live desk`). */
  readonly mode?: AskZoneMode;
  /** Controlled draft value; omit for uncontrolled local draft state. */
  readonly value?: string;
  /** Controlled draft change handler. */
  readonly onValueChange?: (nextValue: string) => void;
  /** Optional external input ref (e.g. for BookPanel click-to-populate & focus). */
  readonly inputRef?: AskInputRef;
  /** Optional callback ref receiving the underlying ask input element. */
  readonly onInputElement?: (element: HTMLInputElement | null) => void;
  /**
   * Submission handler invoked for form submit and scenario chip clicks.
   * Return `true` (or resolve to `true`) to clear an uncontrolled draft on accepted submission;
   * returning `false`, rejecting, or leaving `undefined` preserves the pending draft.
   */
  readonly onSubmit: (payload: AskZoneSubmitPayload) => boolean | void | Promise<boolean | void>;
  /** True when a DeskRail agent filter is currently active (enables `Escape` to clear filter). */
  readonly hasActiveFilter?: boolean;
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
  /** Optional prefix scoping the input and inline error IDs. */
  readonly idPrefix?: string;
}

const DEFAULT_MAX_PROMPT_LENGTH = 4000;

function isTypingElement(element: Element | null): boolean {
  if (!element || !(element instanceof HTMLElement)) {
    return false;
  }
  const tagName = element.tagName;
  if (tagName === "INPUT" || tagName === "TEXTAREA" || tagName === "SELECT") {
    return true;
  }
  return element.isContentEditable;
}

export interface AskZoneViewProps {
  readonly starters: readonly WireStarterPrompt[];
  readonly activeStarterId: string | null;
  readonly mode: AskZoneMode;
  readonly draft: string;
  readonly disabled: boolean;
  readonly isSubmitting: boolean;
  readonly error: WireProblem | null;
  readonly localError: string | null;
  readonly inputId: string;
  readonly errorId: string;
  readonly onInputElement: (element: HTMLInputElement | null) => void;
  readonly onDraftChange: (nextValue: string) => void;
  readonly onFormSubmit: FormEventHandler<HTMLElement>;
  readonly onStarterClick: (starter: WireStarterPrompt) => void;
}

export function AskZoneView({
  starters,
  activeStarterId,
  mode,
  draft,
  disabled,
  isSubmitting,
  error,
  localError,
  inputId,
  errorId,
  onInputElement,
  onDraftChange,
  onFormSubmit,
  onStarterClick,
}: AskZoneViewProps) {
  const hasProblem = Boolean(error || localError);
  const modeHint = mode === "live" ? "live desk" : "authored demo scenarios";

  return (
    <div className="nightwire-ask-zone">
      {starters.length > 0 ? (
        <div className="nightwire-chips" role="group" aria-label="Authored scenarios">
          <span className="nightwire-micro nightwire-chips-label">Scenario</span>
          {starters.map((starter) => {
            const isActive = activeStarterId === starter.starter_id;
            return (
              <button
                key={starter.starter_id}
                type="button"
                className={isActive ? "nightwire-chip is-on" : "nightwire-chip"}
                aria-pressed={isActive}
                disabled={disabled || isSubmitting}
                data-starter-id={starter.starter_id}
                onClick={() => onStarterClick(starter)}
              >
                {starter.label}
              </button>
            );
          })}
        </div>
      ) : null}

      <form className="nightwire-ask" onSubmit={onFormSubmit} autoComplete="off">
        <label className="nightwire-sr-only" htmlFor={inputId}>
          Ask the desk
        </label>
        <input
          id={inputId}
          ref={onInputElement}
          className="nightwire-ask-input"
          type="text"
          value={draft}
          onChange={(event) => onDraftChange(event.target.value)}
          placeholder="Ask the desk — or @risk, @macro, @quill"
          aria-label="Ask the desk"
          aria-invalid={hasProblem || undefined}
          aria-describedby={hasProblem ? errorId : undefined}
          disabled={disabled}
        />
        <button
          type="submit"
          className="nightwire-ask-send"
          disabled={disabled || isSubmitting}
          aria-busy={isSubmitting || undefined}
        >
          File{" "}
          <span className="nightwire-ask-kbd" aria-hidden="true">
            ↵
          </span>
        </button>
      </form>

      <div className="nightwire-ask-hint">
        <span>↵ files · @agent addresses a specialist · / focuses this line</span>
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
  value,
  onValueChange,
  inputRef,
  onInputElement,
  onSubmit,
  hasActiveFilter = false,
  onClearFilter,
  isSubmitting = false,
  disabled = false,
  error = null,
  maxLength = DEFAULT_MAX_PROMPT_LENGTH,
  idPrefix = "nightwire",
}: AskZoneProps) {
  const inputId = `${idPrefix}-ask-input`;
  const errorId = `${idPrefix}-ask-error`;
  const internalInputRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);

  const isControlled = value !== undefined;
  const [uncontrolledDraft, setUncontrolledDraft] = useState("");
  const [localError, setLocalError] = useState<string | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const handleInputElement = useCallback(
    (element: HTMLInputElement | null) => {
      internalInputRef.current = element;
      if (inputRef) {
        inputRef.current = element;
      }
      onInputElement?.(element);
    },
    [inputRef, onInputElement],
  );

  // Global keyboard shortcuts: `/` focuses input when not typing; `Escape` clears active agent filter without wiping text.
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing) {
        return;
      }

      if (
        event.key === "/" &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        !isTypingElement(document.activeElement)
      ) {
        const targetInput = internalInputRef.current;
        if (!disabled && targetInput) {
          event.preventDefault();
          targetInput.focus();
        }
        return;
      }

      if (
        event.key === "Escape" &&
        hasActiveFilter &&
        onClearFilter &&
        !(document.activeElement instanceof HTMLSelectElement)
      ) {
        event.preventDefault();
        onClearFilter();
      }
    };

    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [disabled, hasActiveFilter, onClearFilter]);

  const handleDraftChange = (nextValue: string) => {
    if (localError !== null) {
      setLocalError(null);
    }
    if (!isControlled) {
      setUncontrolledDraft(nextValue);
    }
    onValueChange?.(nextValue);
  };

  const handleFormSubmit: FormEventHandler<HTMLElement> = (event) => {
    event.preventDefault();
    if (disabled || isSubmitting) {
      return;
    }

    const currentDraft = isControlled ? value : uncontrolledDraft;
    const trimmed = currentDraft.trim();
    if (!trimmed) {
      return;
    }

    if (Array.from(trimmed).length > maxLength) {
      setLocalError(`Prompt must be ${maxLength} characters or fewer.`);
      return;
    }

    setLocalError(null);
    const payload = buildAskSubmitPayload(trimmed, null, participants);

    void Promise.resolve()
      .then(() => onSubmit(payload))
      .then((accepted) => {
        if (mountedRef.current && !isControlled && accepted === true) {
          setUncontrolledDraft((current) => (current === currentDraft ? "" : current));
        }
      })
      .catch(() => {
        // Preserve pending draft on rejected submission; caller surfaces RFC 9457 error via `error` prop.
      });
  };

  const handleStarterClick = (starter: WireStarterPrompt) => {
    if (disabled || isSubmitting) {
      return;
    }
    setLocalError(null);
    const payload = buildAskSubmitPayload(starter.prompt, starter.starter_id, participants);
    void Promise.resolve()
      .then(() => onSubmit(payload))
      .catch(() => {
        // Preserve pending draft on error.
      });
  };

  return (
    <AskZoneView
      starters={starters}
      activeStarterId={activeStarterId}
      mode={mode}
      draft={isControlled ? value : uncontrolledDraft}
      disabled={disabled}
      isSubmitting={isSubmitting}
      error={error}
      localError={localError}
      inputId={inputId}
      errorId={errorId}
      onInputElement={handleInputElement}
      onDraftChange={handleDraftChange}
      onFormSubmit={handleFormSubmit}
      onStarterClick={handleStarterClick}
    />
  );
}
