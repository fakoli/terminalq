import { useCallback, useEffect, useRef, useState } from "react";
import type { FormEvent, FormEventHandler } from "react";
import { SendIcon } from "./Icons";

export interface ComposerViewProps {
  readonly disabled: boolean;
  readonly value: string;
  readonly statusLabel: string;
  readonly onInputElement?: (element: HTMLInputElement | null) => void;
  readonly onValueChange: (nextValue: string) => void;
  readonly onSubmit: FormEventHandler<HTMLElement>;
  readonly canSend: boolean;
}

export function ComposerView({
  disabled,
  value,
  statusLabel,
  onInputElement,
  onValueChange,
  onSubmit,
  canSend,
}: ComposerViewProps) {
  return (
    <div className="nw-ask-dock">
      <form className="nw-ask-form" aria-label="Desk composer" onSubmit={onSubmit}>
        <label htmlFor="night-wire-ask-input" className="nw-sr-only">
          Ask the desk
        </label>
        <input
          id="night-wire-ask-input"
          name="prompt"
          ref={onInputElement}
          type="text"
          className="nw-ask-input"
          placeholder={canSend ? "Ask the desk…" : "Write a draft…"}
          autoComplete="off"
          value={value}
          disabled={disabled}
          aria-keyshortcuts="/"
          aria-describedby="night-wire-ask-hint"
          onChange={(event) => onValueChange(event.target.value)}
        />
        <button type="submit" className="nw-file-button" disabled={disabled}
          aria-disabled={disabled || !canSend} aria-label="Send" aria-describedby="night-wire-ask-hint"
          title={canSend ? "Send (Enter)" : "Sending unavailable in this view"}>
          <SendIcon size={18} />
        </button>
      </form>
      <div className="nw-ask-hint">
        <span id="night-wire-ask-hint">
          {canSend ? "Enter to send · / to focus · Esc to clear filter" : "Draft only · Sending is unavailable in this view."}
        </span>
        <span className="nw-sr-only">{statusLabel}</span>
      </div>
    </div>
  );
}

export interface ComposerProps {
  readonly disabled: boolean;
  readonly statusLabel: string;
  readonly roomId?: string | null;
  readonly onInputElement?: (element: HTMLInputElement | null) => void;
  readonly onSubmitDraft?: (draft: string) => void;
}

export function Composer({
  disabled,
  statusLabel,
  roomId = null,
  onInputElement,
  onSubmitDraft,
}: ComposerProps) {
  const [draft, setDraft] = useState("");
  const prevRoomIdRef = useRef<string | null>(roomId);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (prevRoomIdRef.current !== roomId) {
      prevRoomIdRef.current = roomId;
      setDraft("");
    }
  }, [roomId]);

  const handleInputElement = useCallback(
    (element: HTMLInputElement | null) => {
      inputRef.current = element;
      onInputElement?.(element);
    },
    [onInputElement],
  );

  const handleSubmit = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    if (disabled) {
      return;
    }
    const trimmed = draft.trim();
    if (onSubmitDraft && trimmed.length > 0) {
      onSubmitDraft(trimmed);
      setDraft("");
      inputRef.current?.focus();
    }
  };

  return (
    <ComposerView
      disabled={disabled}
      value={draft}
      statusLabel={statusLabel}
      onInputElement={handleInputElement}
      onValueChange={setDraft}
      onSubmit={handleSubmit}
      canSend={Boolean(onSubmitDraft)}
    />
  );
}
