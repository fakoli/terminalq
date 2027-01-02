import { Fragment, type ReactNode } from "react";

import { splitInlineCitations } from "./citationParser";

import emoji2139 from "../assets/emoji/2139.svg";
import emoji23f1 from "../assets/emoji/23f1.svg";
import emoji2696 from "../assets/emoji/2696.svg";
import emoji26a0 from "../assets/emoji/26a0.svg";
import emoji2705 from "../assets/emoji/2705.svg";
import emoji274c from "../assets/emoji/274c.svg";
import emoji2753 from "../assets/emoji/2753.svg";
import emoji1f310 from "../assets/emoji/1f310.svg";
import emoji1f3af from "../assets/emoji/1f3af.svg";
import emoji1f3e6 from "../assets/emoji/1f3e6.svg";
import emoji1f440 from "../assets/emoji/1f440.svg";
import emoji1f44d from "../assets/emoji/1f44d.svg";
import emoji1f44e from "../assets/emoji/1f44e.svg";
import emoji1f4a1 from "../assets/emoji/1f4a1.svg";
import emoji1f4ac from "../assets/emoji/1f4ac.svg";
import emoji1f4b0 from "../assets/emoji/1f4b0.svg";
import emoji1f4b5 from "../assets/emoji/1f4b5.svg";
import emoji1f4c4 from "../assets/emoji/1f4c4.svg";
import emoji1f4c5 from "../assets/emoji/1f4c5.svg";
import emoji1f4ca from "../assets/emoji/1f4ca.svg";
import emoji1f4cb from "../assets/emoji/1f4cb.svg";
import emoji1f4cc from "../assets/emoji/1f4cc.svg";
import emoji1f4dd from "../assets/emoji/1f4dd.svg";
import emoji1f50d from "../assets/emoji/1f50d.svg";
import emoji1f512 from "../assets/emoji/1f512.svg";
import emoji1f514 from "../assets/emoji/1f514.svg";
import emoji1f516 from "../assets/emoji/1f516.svg";
import emoji1f517 from "../assets/emoji/1f517.svg";
import emoji1f525 from "../assets/emoji/1f525.svg";
import emoji1f680 from "../assets/emoji/1f680.svg";
import emoji1f6a8 from "../assets/emoji/1f6a8.svg";
import emoji1f6a9 from "../assets/emoji/1f6a9.svg";
import emoji1f6e1 from "../assets/emoji/1f6e1.svg";
import emoji1f91d from "../assets/emoji/1f91d.svg";
import emoji1f9ed from "../assets/emoji/1f9ed.svg";

export type TrendDirection = "up" | "down" | "flat";

export interface BundledEmojiEntry {
  readonly id: string;
  readonly label: string;
  readonly unicode: string;
  readonly shortcodes: readonly string[];
  readonly src: string;
  readonly group: "status" | "research" | "markets" | "reactions";
}

const BUNDLED_EMOJIS: readonly BundledEmojiEntry[] = [
  // Status & verification
  { id: "check", label: "Verified", unicode: "✅", shortcodes: [":check:", ":verified:"], src: emoji2705, group: "status" },
  { id: "cross", label: "Failed", unicode: "❌", shortcodes: [":cross:", ":no:"], src: emoji274c, group: "status" },
  { id: "warn", label: "Warning", unicode: "⚠️", shortcodes: [":warn:", ":warning:"], src: emoji26a0, group: "status" },
  { id: "alert", label: "Alert", unicode: "🚨", shortcodes: [":alert:"], src: emoji1f6a8, group: "status" },
  { id: "info", label: "Note", unicode: "ℹ️", shortcodes: [":info:", ":note:"], src: emoji2139, group: "status" },
  { id: "question", label: "Open question", unicode: "❓", shortcodes: [":question:"], src: emoji2753, group: "status" },
  { id: "risk", label: "Risk guard", unicode: "🛡️", shortcodes: [":risk:", ":shield:"], src: emoji1f6e1, group: "status" },
  { id: "lock", label: "Restricted", unicode: "🔒", shortcodes: [":lock:"], src: emoji1f512, group: "status" },

  // Research, filings & evidence
  { id: "chart", label: "Chart", unicode: "📊", shortcodes: [":chart:"], src: emoji1f4ca, group: "research" },
  { id: "filing", label: "Filing", unicode: "📄", shortcodes: [":filing:", ":doc:"], src: emoji1f4c4, group: "research" },
  { id: "clipboard", label: "Checklist", unicode: "📋", shortcodes: [":clipboard:"], src: emoji1f4cb, group: "research" },
  { id: "search", label: "Audit", unicode: "🔍", shortcodes: [":search:", ":audit:"], src: emoji1f50d, group: "research" },
  { id: "bulb", label: "Insight", unicode: "💡", shortcodes: [":bulb:", ":idea:"], src: emoji1f4a1, group: "research" },
  { id: "pin", label: "Pinned", unicode: "📌", shortcodes: [":pin:"], src: emoji1f4cc, group: "research" },
  { id: "bookmark", label: "Bookmark", unicode: "🔖", shortcodes: [":bookmark:"], src: emoji1f516, group: "research" },
  { id: "target", label: "Target", unicode: "🎯", shortcodes: [":target:"], src: emoji1f3af, group: "research" },
  { id: "calendar", label: "Date", unicode: "📅", shortcodes: [":calendar:"], src: emoji1f4c5, group: "research" },
  { id: "clock", label: "Timing", unicode: "⏱️", shortcodes: [":clock:", ":timing:"], src: emoji23f1, group: "research" },
  { id: "link", label: "Source link", unicode: "🔗", shortcodes: [":link:"], src: emoji1f517, group: "research" },
  { id: "memo", label: "Memo", unicode: "📝", shortcodes: [":memo:"], src: emoji1f4dd, group: "research" },

  // Markets & macro
  { id: "money", label: "Capital", unicode: "💰", shortcodes: [":money:"], src: emoji1f4b0, group: "markets" },
  { id: "dollar", label: "Cash", unicode: "💵", shortcodes: [":cash:", ":dollar:"], src: emoji1f4b5, group: "markets" },
  { id: "bank", label: "Central bank", unicode: "🏦", shortcodes: [":bank:"], src: emoji1f3e6, group: "markets" },
  { id: "globe", label: "Macro", unicode: "🌐", shortcodes: [":globe:", ":macro:"], src: emoji1f310, group: "markets" },
  { id: "scale", label: "Balance", unicode: "⚖️", shortcodes: [":scale:"], src: emoji2696, group: "markets" },
  { id: "compass", label: "Direction", unicode: "🧭", shortcodes: [":compass:"], src: emoji1f9ed, group: "markets" },
  { id: "fire", label: "Momentum", unicode: "🔥", shortcodes: [":fire:"], src: emoji1f525, group: "markets" },
  { id: "rocket", label: "Breakout", unicode: "🚀", shortcodes: [":rocket:"], src: emoji1f680, group: "markets" },

  // Collaboration & reactions
  { id: "thumbsup", label: "Agree", unicode: "👍", shortcodes: [":thumbsup:", ":+1:"], src: emoji1f44d, group: "reactions" },
  { id: "thumbsdown", label: "Disagree", unicode: "👎", shortcodes: [":thumbsdown:", ":-1:"], src: emoji1f44e, group: "reactions" },
  { id: "eyes", label: "Watching", unicode: "👀", shortcodes: [":eyes:", ":watching:"], src: emoji1f440, group: "reactions" },
  { id: "bell", label: "Catalyst", unicode: "🔔", shortcodes: [":bell:"], src: emoji1f514, group: "reactions" },
  { id: "speech", label: "Comment", unicode: "💬", shortcodes: [":speech:"], src: emoji1f4ac, group: "reactions" },
  { id: "handshake", label: "Consensus", unicode: "🤝", shortcodes: [":handshake:"], src: emoji1f91d, group: "reactions" },
  { id: "flag", label: "Flag", unicode: "🚩", shortcodes: [":flag:"], src: emoji1f6a9, group: "reactions" },
];

const TREND_BY_TOKEN = new Map<string, TrendDirection>([
  ["📈", "up"],
  ["🟢", "up"],
  ["▲", "up"],
  ["↑", "up"],
  ["↗", "up"],
  ["↗️", "up"],
  [":up:", "up"],
  [":gain:", "up"],
  [":bull:", "up"],
  ["📉", "down"],
  ["🔴", "down"],
  ["▼", "down"],
  ["↓", "down"],
  ["↘", "down"],
  ["↘️", "down"],
  [":down:", "down"],
  [":loss:", "down"],
  [":bear:", "down"],
  ["➡️", "flat"],
  ["➡", "flat"],
  ["➖", "flat"],
  [":flat:", "flat"],
  [":unchanged:", "flat"],
]);

const EMOJI_BY_TOKEN = new Map<string, BundledEmojiEntry>();
for (const entry of BUNDLED_EMOJIS) {
  EMOJI_BY_TOKEN.set(entry.unicode, entry);
  const stripped = entry.unicode.replace(/\uFE0F/g, "");
  if (stripped !== entry.unicode) {
    EMOJI_BY_TOKEN.set(stripped, entry);
  }
  for (const code of entry.shortcodes) {
    EMOJI_BY_TOKEN.set(code, entry);
  }
}

function getBundledEmoji(id: string): BundledEmojiEntry | undefined {
  return BUNDLED_EMOJIS.find((entry) => entry.id === id);
}

export function EmojiById({
  id,
  size = 17,
  decorative = false,
}: {
  readonly id: string;
  readonly size?: number;
  readonly decorative?: boolean;
}) {
  const entry = getBundledEmoji(id);
  if (!entry) return null;
  return <EmojiGraphic entry={entry} size={size} decorative={decorative} />;
}

export function TrendIcon({
  direction,
  size = 16,
  decorative = false,
}: {
  readonly direction: TrendDirection;
  readonly size?: number;
  readonly decorative?: boolean;
}) {
  const label =
    direction === "up" ? "Up" : direction === "down" ? "Down" : "Unchanged";
  return (
    <span
      className={`tq-trend-icon tq-trend-icon--${direction}`}
      data-trend-icon={direction}
      role={decorative ? undefined : "img"}
      aria-label={decorative ? undefined : label}
      aria-hidden={decorative || undefined}
      title={label}
    >
      <svg
        width={size}
        height={size}
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
        focusable="false"
      >
        {direction === "up" ? (
          <>
            <path d="M2.5 11.5L6.5 7.5L9.2 10.2L13.5 4.5" />
            <path d="M9.75 4.5H13.5V8.25" />
          </>
        ) : direction === "down" ? (
          <>
            <path d="M2.5 4.5L6.5 8.5L9.2 5.8L13.5 11.5" />
            <path d="M9.75 11.5H13.5V7.75" />
          </>
        ) : (
          <>
            <path d="M2.75 8H13.25" />
            <path d="M10 5L13.25 8L10 11" />
          </>
        )}
      </svg>
    </span>
  );
}

export function EmojiGraphic({
  entry,
  size = 17,
  decorative = false,
}: {
  readonly entry: BundledEmojiEntry;
  readonly size?: number;
  readonly decorative?: boolean;
}) {
  return (
    <img
      src={entry.src}
      width={size}
      height={size}
      alt={decorative ? "" : entry.unicode}
      aria-hidden={decorative || undefined}
      title={entry.label}
      className="tq-emoji"
      data-emoji-id={entry.id}
      draggable={false}
    />
  );
}

function escapeRegex(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

const richTokensSorted = [
  ...Array.from(TREND_BY_TOKEN.keys()),
  ...Array.from(EMOJI_BY_TOKEN.keys()),
].sort((a, b) => b.length - a.length);

const richTokenPattern = new RegExp(
  `(${richTokensSorted.map(escapeRegex).join("|")})`,
  "g",
);

const mentionPattern = /(?<![\w.+-])(@[a-zA-Z0-9](?:[\w.-]{0,61}\w)?)(?![\w.-]*\w)/g;

function renderRichSymbols(segment: string, keyPrefix: string): ReactNode {
  const pieces = segment.split(richTokenPattern);
  if (pieces.length === 1) {
    return segment;
  }
  return pieces.map((part, idx) => {
    if (!part) return null;
    const trend = TREND_BY_TOKEN.get(part);
    if (trend) {
      return <TrendIcon key={`${keyPrefix}-t-${idx}`} direction={trend} />;
    }
    const emoji = EMOJI_BY_TOKEN.get(part);
    if (emoji) {
      return <EmojiGraphic key={`${keyPrefix}-e-${idx}`} entry={emoji} />;
    }
    return <Fragment key={`${keyPrefix}-s-${idx}`}>{part}</Fragment>;
  });
}

function renderTextWithCitations(
  segment: string,
  keyPrefix: string,
  onSelectCitation?: (citationId: string, contributionId?: string) => void,
  contributionId?: string,
): ReactNode {
  const tokens = splitInlineCitations(segment);
  if (tokens.length === 1 && typeof tokens[0] === "string") {
    return renderRichSymbols(segment, keyPrefix);
  }
  return tokens.map((token, idx) => {
    if (typeof token === "string") {
      return (
        <Fragment key={`${keyPrefix}-txt-${idx}`}>
          {renderRichSymbols(token, `${keyPrefix}-c${idx}`)}
        </Fragment>
      );
    }
    if (onSelectCitation) {
      return (
        <button
          key={`${keyPrefix}-cit-${idx}`}
          type="button"
          className="tq-inline-citation-btn"
          data-citation-kind={token.kind}
          data-citation-id={token.raw}
          aria-label={`Inspect source ${token.label}`}
          onClick={() => onSelectCitation(token.raw, contributionId)}
        >
          {token.label}
        </button>
      );
    }
    return (
      <span
        key={`${keyPrefix}-cit-${idx}`}
        className="tq-inline-citation-chip"
        data-citation-kind={token.kind}
        data-citation-id={token.raw}
      >
        {token.label}
      </span>
    );
  });
}

/**
 * Renders inline message prose with @mention chips, clickable citation chips,
 * TerminalQ-palette green-up/red-down/flat trend icons, and self-hosted Twemoji CC-BY 4.0 SVGs.
 * Never invoked on code spans or fenced code blocks.
 */
function renderInlineRichText(
  text: string,
  onSelectCitation?: (citationId: string, contributionId?: string) => void,
  contributionId?: string,
): ReactNode {
  const mentionParts = text.split(mentionPattern);
  return mentionParts.map((chunk, index) => {
    if (index % 2 === 1) {
      return (
        <span key={`m-${index}`} data-mention-token={chunk}>
          {chunk}
        </span>
      );
    }
    return (
      <Fragment key={`p-${index}`}>
        {renderTextWithCitations(chunk, `p${index}`, onSelectCitation, contributionId)}
      </Fragment>
    );
  });
}

export function InlineRichText({
  text,
  contributionId,
  onSelectCitation,
}: {
  readonly text: string;
  readonly contributionId?: string;
  readonly onSelectCitation?: (citationId: string, contributionId?: string) => void;
}) {
  return <>{renderInlineRichText(text, onSelectCitation, contributionId)}</>;
}

interface ComposerPickerItem {
  readonly id: string;
  readonly label: string;
  readonly insertText: string;
  readonly trend?: TrendDirection;
  readonly emoji?: BundledEmojiEntry;
}

const COMPOSER_PICKER_ITEMS: readonly ComposerPickerItem[] = [
  { id: "up", label: "Trend up (green)", insertText: ":up: ", trend: "up" },
  { id: "down", label: "Trend down (red)", insertText: ":down: ", trend: "down" },
  { id: "flat", label: "Flat / unchanged", insertText: ":flat: ", trend: "flat" },
  ...["check", "warn", "risk", "chart", "filing", "search", "bulb", "target", "calendar", "clock", "money", "fire", "thumbsup", "eyes", "flag"]
    .map((id) => getBundledEmoji(id))
    .filter((entry): entry is BundledEmojiEntry => Boolean(entry))
    .map((entry) => ({
      id: entry.id,
      label: `${entry.label} (${entry.shortcodes[0]})`,
      insertText: `${entry.unicode} `,
      emoji: entry,
    })),
];

export function ComposerEmojiPicker({
  disabled,
  onPick,
}: {
  readonly disabled: boolean;
  readonly onPick: (insertText: string) => void;
}) {
  return (
    <div
      className="tq-emoji-picker"
      role="group"
      aria-label="Trend icons and emojis"
      data-testid="composer-emoji-picker"
    >
      {COMPOSER_PICKER_ITEMS.map((item) => (
        <button
          key={item.id}
          type="button"
          className="tq-emoji-picker-btn"
          title={item.label}
          aria-label={`Insert ${item.label}`}
          disabled={disabled}
          onClick={() => onPick(item.insertText)}
        >
          {item.trend ? (
            <TrendIcon direction={item.trend} size={15} decorative />
          ) : item.emoji ? (
            <EmojiGraphic entry={item.emoji} size={17} decorative />
          ) : null}
        </button>
      ))}
    </div>
  );
}
