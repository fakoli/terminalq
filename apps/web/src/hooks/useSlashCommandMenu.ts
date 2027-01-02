import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";

import type {
  SlashCommandOption,
  SlashCommandValidation,
} from "../components/SlashCommandMenu";

export type { SlashCommandOption, SlashCommandValidation };

export interface UseSlashCommandMenuOptions {
  readonly draft: string;
  readonly disabled: boolean;
  readonly isReadOnlyRoom: boolean;
  readonly mentionMenuOpen: boolean;
  readonly onUpdateDraft: (nextBody: string, selectionStart?: number | null) => void;
  readonly onBaseTextareaElement: (element: HTMLTextAreaElement | null) => void;
  readonly onBaseCursorActivity: (selectionStart: number | null) => void;
  readonly onBaseTextareaKeyDown: (event: {
    readonly key: string;
    readonly ctrlKey: boolean;
    readonly metaKey: boolean;
    readonly shiftKey?: boolean;
    readonly altKey?: boolean;
    readonly nativeEvent?: { readonly isComposing?: boolean };
    preventDefault(): void;
    stopPropagation(): void;
  }) => void;
}

export interface UseSlashCommandMenuResult {
  readonly slashListboxId: string;
  readonly slashValidationId: string;
  readonly slashMenuOpen: boolean;
  readonly slashOptions: readonly SlashCommandOption[];
  readonly activeSlashIndex: number;
  readonly slashValidation: SlashCommandValidation | null;
  readonly handleTextareaElement: (element: HTMLTextAreaElement | null) => void;
  readonly handleDraftChange: (nextBody: string, selectionStart?: number | null) => void;
  readonly handleCursorActivity: (selectionStart: number | null) => void;
  readonly handleSelectSlashCommand: (option: SlashCommandOption) => void;
  readonly handleTextareaKeyDown: (event: {
    readonly key: string;
    readonly ctrlKey: boolean;
    readonly metaKey: boolean;
    readonly shiftKey?: boolean;
    readonly altKey?: boolean;
    readonly nativeEvent?: { readonly isComposing?: boolean };
    preventDefault(): void;
    stopPropagation(): void;
  }) => void;
}

interface SlashCommandDefinition {
  readonly key: "brief" | "compare" | "earnings" | "macro";
  readonly command: string;
  readonly syntax: string;
  readonly insertText: string;
  readonly description: string;
  readonly example: string;
}

interface ActiveSlashQuery {
  readonly leadingWhitespace: string;
  readonly query: string;
  readonly replaceEnd: number;
}

const SLASH_COMMANDS: readonly SlashCommandDefinition[] = [
  {
    key: "brief",
    command: "/brief",
    syntax: "/brief <TICKER>",
    insertText: "/brief ",
    description: "Run a specialist research sweep on one ticker",
    example: "/brief NVDA",
  },
  {
    key: "compare",
    command: "/compare",
    syntax: "/compare <T1> <T2...>",
    insertText: "/compare ",
    description: "Compare two or more tickers side by side",
    example: "/compare NVDA AMD SOXX",
  },
  {
    key: "earnings",
    command: "/earnings",
    syntax: "/earnings <TICKER>",
    insertText: "/earnings ",
    description: "Preview or review earnings and filings for a ticker",
    example: "/earnings AAPL",
  },
  {
    key: "macro",
    command: "/macro",
    syntax: "/macro",
    insertText: "/macro",
    description: "Check macro indicators, FOMC, and BLS releases",
    example: "/macro",
  },
];

const TICKER_PATTERN = /^[A-Za-z][A-Za-z0-9.-]{0,9}$/;

function findActiveSlashQuery(draft: string, cursor: number): ActiveSlashQuery | null {
  const beforeCursor = draft.slice(0, cursor);
  const afterCursor = draft.slice(cursor);
  if (/^\S/.test(afterCursor)) {
    return null;
  }
  const match = /^([ \t]*)\/([A-Za-z]*)$/.exec(beforeCursor);
  if (!match) {
    return null;
  }
  return {
    leadingWhitespace: match[1] ?? "",
    query: (match[2] ?? "").toLowerCase(),
    replaceEnd: cursor,
  };
}

function validateSlashDraft(draft: string): SlashCommandValidation | null {
  const match = /^[ \t]*\/(brief|compare|earnings|macro)(?:([ \t]+)([\s\S]*))?$/i.exec(draft);
  if (!match) {
    return null;
  }
  const command = (match[1] ?? "").toLowerCase();
  const rest = (match[3] ?? "").trim();
  const tokens = rest.length > 0 ? rest.split(/\s+/) : [];

  if (command === "brief") {
    if (tokens.length === 0) {
      return {
        severity: "hint",
        message: "Syntax: /brief <TICKER> — enter a ticker symbol (for example, /brief NVDA).",
      };
    }
    if (tokens.length > 1) {
      return {
        severity: "error",
        message:
          "Too many arguments for /brief. Use /brief <TICKER> for one ticker or /compare <T1> <T2...> for multiple.",
      };
    }
    if (!TICKER_PATTERN.test(tokens[0]!)) {
      return {
        severity: "error",
        message: `Invalid ticker "${tokens[0]}". Use /brief <TICKER> with a valid symbol (for example, NVDA or BRK.B).`,
      };
    }
    return null;
  }

  if (command === "earnings") {
    if (tokens.length === 0) {
      return {
        severity: "hint",
        message: "Syntax: /earnings <TICKER> — enter a ticker symbol (for example, /earnings AAPL).",
      };
    }
    if (tokens.length > 1) {
      return {
        severity: "error",
        message: "Too many arguments for /earnings. Use /earnings <TICKER> with one ticker symbol.",
      };
    }
    if (!TICKER_PATTERN.test(tokens[0]!)) {
      return {
        severity: "error",
        message: `Invalid ticker "${tokens[0]}". Use /earnings <TICKER> with a valid symbol (for example, AAPL).`,
      };
    }
    return null;
  }

  if (command === "compare") {
    if (tokens.length === 0) {
      return {
        severity: "hint",
        message:
          "Syntax: /compare <T1> <T2...> — enter at least two ticker symbols (for example, /compare NVDA AMD).",
      };
    }
    const invalidToken = tokens.find((token) => !TICKER_PATTERN.test(token));
    if (invalidToken) {
      return {
        severity: "error",
        message: `Invalid ticker "${invalidToken}". Use /compare <T1> <T2...> with valid ticker symbols.`,
      };
    }
    if (tokens.length < 2) {
      return {
        severity: "hint",
        message: "Enter at least one more ticker to compare (for example, /compare NVDA AMD).",
      };
    }
    const seen = new Set<string>();
    for (const token of tokens) {
      const normalized = token.toUpperCase();
      if (seen.has(normalized)) {
        return {
          severity: "error",
          message: `Duplicate ticker "${normalized}". Enter distinct tickers to compare.`,
        };
      }
      seen.add(normalized);
    }
    return null;
  }

  if (command === "macro") {
    if (tokens.length > 0) {
      return {
        severity: "error",
        message: "Syntax: /macro takes no ticker arguments.",
      };
    }
    return null;
  }

  return null;
}

export function useSlashCommandMenu({
  draft,
  disabled,
  isReadOnlyRoom,
  mentionMenuOpen,
  onUpdateDraft,
  onBaseTextareaElement,
  onBaseCursorActivity,
  onBaseTextareaKeyDown,
}: UseSlashCommandMenuOptions): UseSlashCommandMenuResult {
  const slashListboxId = useId();
  const slashValidationId = useId();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const lastInternalDraftRef = useRef<string>(draft);
  const [cursorPosition, setCursorPosition] = useState<number>(draft.length);
  const [activeSlashIndex, setActiveSlashIndex] = useState<number>(0);
  const [slashDismissedAtText, setSlashDismissedAtText] = useState<string | null>(null);

  useEffect(() => {
    if (lastInternalDraftRef.current !== draft) {
      lastInternalDraftRef.current = draft;
      setCursorPosition(draft.length);
      setSlashDismissedAtText(null);
      setActiveSlashIndex(0);
    }
  }, [draft]);

  const effectiveCursor = Math.min(cursorPosition, draft.length);
  const activeSlashQuery = useMemo(
    () => findActiveSlashQuery(draft, effectiveCursor),
    [draft, effectiveCursor],
  );

  const slashOptions = useMemo<readonly SlashCommandOption[]>(() => {
    if (!activeSlashQuery) {
      return [];
    }
    return SLASH_COMMANDS.filter((item) => item.key.startsWith(activeSlashQuery.query)).map(
      (item) => ({
        id: `${slashListboxId}-${item.key}`,
        command: item.command,
        syntax: item.syntax,
        description: item.description,
        example: item.example,
      }),
    );
  }, [activeSlashQuery, slashListboxId]);

  const slashMenuOpen =
    !disabled &&
    !isReadOnlyRoom &&
    !mentionMenuOpen &&
    activeSlashQuery !== null &&
    slashDismissedAtText !== draft &&
    slashOptions.length > 0;

  const slashValidation = useMemo<SlashCommandValidation | null>(() => {
    if (disabled || isReadOnlyRoom || slashMenuOpen) {
      return null;
    }
    return validateSlashDraft(draft);
  }, [disabled, draft, isReadOnlyRoom, slashMenuOpen]);

  const handleTextareaElement = useCallback(
    (element: HTMLTextAreaElement | null) => {
      textareaRef.current = element;
      onBaseTextareaElement(element);
    },
    [onBaseTextareaElement],
  );

  const handleDraftChange = useCallback(
    (nextBody: string, selectionStart?: number | null) => {
      lastInternalDraftRef.current = nextBody;
      setSlashDismissedAtText(null);
      setActiveSlashIndex(0);
      setCursorPosition(selectionStart ?? nextBody.length);
      onUpdateDraft(nextBody, selectionStart);
    },
    [onUpdateDraft],
  );

  const handleCursorActivity = useCallback(
    (selectionStart: number | null) => {
      if (selectionStart !== null) {
        setCursorPosition(selectionStart);
      }
      onBaseCursorActivity(selectionStart);
    },
    [onBaseCursorActivity],
  );

  const handleSelectSlashCommand = useCallback(
    (option: SlashCommandOption) => {
      const definition = SLASH_COMMANDS.find((item) => item.command === option.command);
      if (!definition || !activeSlashQuery) {
        return;
      }
      const after = draft.slice(activeSlashQuery.replaceEnd);
      const trimmedAfter = definition.insertText.endsWith(" ")
        ? after.replace(/^[ \t]+/, "")
        : after;
      const inserted = `${activeSlashQuery.leadingWhitespace}${definition.insertText}`;
      const nextText = `${inserted}${trimmedAfter}`;
      const nextCursor = inserted.length;
      lastInternalDraftRef.current = nextText;
      setSlashDismissedAtText(nextText);
      setActiveSlashIndex(0);
      setCursorPosition(nextCursor);
      onUpdateDraft(nextText, nextCursor);
      const input = textareaRef.current;
      if (input) {
        input.focus();
        if (typeof input.setSelectionRange === "function") {
          requestAnimationFrame(() => {
            input.setSelectionRange(nextCursor, nextCursor);
          });
        }
      }
    },
    [activeSlashQuery, draft, onUpdateDraft],
  );

  const handleTextareaKeyDown = useCallback(
    (event: {
      readonly key: string;
      readonly ctrlKey: boolean;
      readonly metaKey: boolean;
      readonly shiftKey?: boolean;
      readonly altKey?: boolean;
      readonly nativeEvent?: { readonly isComposing?: boolean };
      preventDefault(): void;
      stopPropagation(): void;
    }) => {
      if (event.nativeEvent?.isComposing) {
        return;
      }
      if (slashMenuOpen) {
        if (event.key === "ArrowDown") {
          event.preventDefault();
          setActiveSlashIndex((prev) => (prev + 1) % slashOptions.length);
          return;
        }
        if (event.key === "ArrowUp") {
          event.preventDefault();
          setActiveSlashIndex((prev) => (prev - 1 + slashOptions.length) % slashOptions.length);
          return;
        }
        if (
          (event.key === "Enter" || event.key === "Tab") &&
          !event.ctrlKey &&
          !event.metaKey &&
          !event.shiftKey &&
          !event.altKey
        ) {
          event.preventDefault();
          const chosen = slashOptions[Math.min(activeSlashIndex, slashOptions.length - 1)];
          if (chosen) {
            handleSelectSlashCommand(chosen);
          }
          return;
        }
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          setSlashDismissedAtText(draft);
          return;
        }
      }
      onBaseTextareaKeyDown(event);
    },
    [
      activeSlashIndex,
      draft,
      handleSelectSlashCommand,
      onBaseTextareaKeyDown,
      slashMenuOpen,
      slashOptions,
    ],
  );

  return {
    slashListboxId,
    slashValidationId,
    slashMenuOpen,
    slashOptions,
    activeSlashIndex,
    slashValidation,
    handleTextareaElement,
    handleDraftChange,
    handleCursorActivity,
    handleSelectSlashCommand,
    handleTextareaKeyDown,
  };
}
