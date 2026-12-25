import { useCallback, useEffect, useRef, useState } from "react";
import type { FormEvent, FormEventHandler, KeyboardEventHandler } from "react";

export interface ComposerViewProps {
  readonly disabled: boolean;
  readonly value: string;
  readonly statusLabel: string;
  readonly onInputElement?: (element: HTMLInputElement | null) => void;
  readonly onValueChange: (nextValue: string) => void;
  readonly onSubmit: FormEventHandler<HTMLElement>;
  readonly onInputKeyDown?: KeyboardEventHandler<HTMLInputElement>;
}

export function ComposerView({
  disabled,
  value,
  statusLabel,
  onInputElement,
  onValueChange,
  onSubmit,
  onInputKeyDown,
}: ComposerViewProps) {
  return (
    <div className="nw-ask-dock">
      <form className="nw-ask-form" onSubmit={onSubmit}>
        <label htmlFor="night-wire-ask-input" className="nw-sr-only">
          Ask the desk
        </label>
        <input
          id="night-wire-ask-input"
          name="prompt"
          ref={onInputElement}
          type="text"
          className="nw-ask-input"
          placeholder="Ask the desk — or @wire, @risk"
          autoComplete="off"
          value={value}
          disabled={disabled}
          aria-keyshortcuts="/"
          aria-describedby="night-wire-ask-hint"
          onChange={(event) => onValueChange(event.target.value)}
          onKeyDown={onInputKeyDown}
        />
        <button type="submit" className="nw-file-button" disabled={disabled}>
          File <span aria-hidden="true">↵</span>
        </button>
      </form>
      <div id="night-wire-ask-hint" className="nw-ask-hint">
        <span>↵ files · / focuses input · Esc clears filter</span>
        <span>{statusLabel}</span>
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
    />
  );
}
