import { Fragment, memo, type ReactNode } from "react";
import { lexer, type MarkedToken, type Token, type Tokens } from "marked";

import {
  EmojiById,
  InlineRichText,
  TrendIcon,
} from "./MessageEmoji";
import { ChartSnapshotBlock } from "./ChartSnapshotCard";

type CalloutKind = "note" | "risk" | "positive" | "caution";

const CALLOUT_META: Record<
  CalloutKind,
  { readonly title: string; readonly icon: ReactNode }
> = {
  note: {
    title: "Note",
    icon: <EmojiById id="info" size={15} decorative />,
  },
  risk: {
    title: "Risk & caveat",
    icon: <EmojiById id="warn" size={15} decorative />,
  },
  positive: {
    title: "Upside",
    icon: <TrendIcon direction="up" size={14} decorative />,
  },
  caution: {
    title: "Downside",
    icon: <TrendIcon direction="down" size={14} decorative />,
  },
};

const CALLOUT_HEADER_RE =
  /^\[!(NOTE|INFO|RISK|WARNING|BULL|POSITIVE|UP|BEAR|CAUTION|DOWN)\](?:[ \t]*\n?|[ \t]+)/i;

function resolveCalloutKind(tag: string): CalloutKind {
  switch (tag.toUpperCase()) {
    case "RISK":
    case "WARNING":
      return "risk";
    case "BULL":
    case "POSITIVE":
    case "UP":
      return "positive";
    case "BEAR":
    case "CAUTION":
    case "DOWN":
      return "caution";
    default:
      return "note";
  }
}

function extractCallout(
  tokens: Token[],
): { readonly kind: CalloutKind; readonly rest: Token[] } | null {
  const first = tokens[0];
  if (!first || first.type !== "paragraph") {
    return null;
  }
  const para = first as Tokens.Paragraph;
  const firstInline = para.tokens[0];
  if (!firstInline || firstInline.type !== "text") {
    return null;
  }
  const match = firstInline.text.match(CALLOUT_HEADER_RE);
  if (!match) {
    return null;
  }
  const kind = resolveCalloutKind(match[1] ?? "NOTE");
  const remainderText = firstInline.text.slice(match[0].length);
  const nextInline: Token[] = [];
  if (remainderText.length > 0) {
    nextInline.push({ ...firstInline, text: remainderText, raw: remainderText });
  }
  nextInline.push(...para.tokens.slice(1));
  // Drop a leading <br> left over when the marker occupied its own line (`> [!RISK]\n> text`).
  if (nextInline[0]?.type === "br") {
    nextInline.shift();
  }
  const rest: Token[] = [];
  if (nextInline.length > 0) {
    rest.push({ ...para, tokens: nextInline });
  }
  rest.push(...tokens.slice(1));
  return { kind, rest };
}

// Only tokenize. An author cannot inject HTML, remote images, or executable URLs.
function format(
  nodes: Token[],
  depth = 0,
  contributionId?: string,
  onSelectCitation?: (citationId: string, contributionId?: string) => void,
): ReactNode {
  if (depth > 24) throw new RangeError("Excessive message nesting");
  const children = (items: Token[]) =>
    format(items, depth + 1, contributionId, onSelectCitation);
  return nodes.map((node, i) => {
    const part = node as MarkedToken;
    switch (part.type) {
      case "space": return null;
      case "paragraph": return <p key={i}>{children(part.tokens)}</p>;
      case "heading": {
        const label = children(part.tokens);
        if (part.depth === 1) return <h3 key={i}>{label}</h3>;
        if (part.depth === 2) return <h4 key={i}>{label}</h4>;
        return <h5 key={i}>{label}</h5>;
      }
      case "strong": return <strong key={i}>{children(part.tokens)}</strong>;
      case "em": return <em key={i}>{children(part.tokens)}</em>;
      case "del": return <s key={i}>{children(part.tokens)}</s>;
      case "blockquote": {
        const callout = extractCallout(part.tokens);
        if (callout) {
          const meta = CALLOUT_META[callout.kind];
          return (
            <blockquote
              key={i}
              className={`tq-callout tq-callout--${callout.kind}`}
              data-callout-kind={callout.kind}
            >
              <div className="tq-callout-head">
                {meta.icon}
                <span>{meta.title}</span>
              </div>
              {children(callout.rest)}
            </blockquote>
          );
        }
        return <blockquote key={i}>{children(part.tokens)}</blockquote>;
      }
      case "br": return <br key={i} />;
      case "hr": return <hr key={i} />;
      case "code": {
        if (
          part.lang === "tq-chart-snapshot" &&
          contributionId &&
          contributionId.startsWith("ctb_snap_")
        ) {
          return (
            <ChartSnapshotBlock
              key={i}
              rawJson={part.text}
              contributionId={contributionId}
            />
          );
        }
        return <pre key={i}><code>{part.text}</code></pre>;
      }
      case "codespan": return <code key={i}>{part.text}</code>;
      case "list": return part.ordered
        ? <ol key={i} start={part.start === "" ? 1 : part.start}>{children(part.items)}</ol>
        : <ul key={i}>{children(part.items)}</ul>;
      case "list_item": return <li key={i}>{children(part.tokens)}</li>;
      case "checkbox": return (
        <span
          key={i}
          className={`tq-task-box${part.checked ? " is-checked" : ""}`}
          role="img"
          aria-label={part.checked ? "Completed" : "Not completed"}
        >
          {part.checked ? (
            <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <path d="M2.2 6.2L4.8 8.8L9.8 3.2" />
            </svg>
          ) : null}
        </span>
      );
      case "table": return (
        <div key={i} className="tq-message-table-wrap">
          <div className="tq-message-table" tabIndex={0} role="region" aria-label="Message table">
            <table>
              <thead><tr>{part.header.map((cell, column) =>
                <th key={column} scope="col">{children(cell.tokens)}</th>)}</tr></thead>
              <tbody>{part.rows.map((row, index) =>
                <tr key={index}>{row.map((cell, column) =>
                  <td key={column}>{children(cell.tokens)}</td>)}</tr>)}</tbody>
            </table>
          </div>
          <span className="tq-message-table-cue" aria-hidden="true">Scroll table horizontally if columns extend past the edge</span>
        </div>
      );
      case "link": {
        let url: URL;
        try { url = new URL(part.href); } catch { return part.raw; }
        if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) return part.raw;
        // Suppress interactive citation buttons inside Markdown links (invalid nested interactive content).
        return <a key={i} href={url.href} title={url.hostname} rel="noopener noreferrer" target="_blank">
          {format(part.tokens, depth + 1, contributionId, undefined)}
        </a>;
      }
      case "text":
        if (part.tokens) return <Fragment key={i}>{children(part.tokens)}</Fragment>;
        return (
          <InlineRichText
            key={i}
            text={part.text}
            contributionId={contributionId}
            onSelectCitation={onSelectCitation}
          />
        );
      case "escape": return part.text;
      default: return part.raw;
    }
  });
}

export interface MessageBodyProps {
  readonly body: string;
  readonly contributionId?: string;
  readonly onSelectCitation?: (citationId: string, contributionId?: string) => void;
}

export const MessageBody = memo(function MessageBody({
  body,
  contributionId,
  onSelectCitation,
}: MessageBodyProps) {
  let content: ReactNode;
  try {
    content = format(
      lexer(body, { gfm: true, breaks: true }),
      0,
      contributionId,
      onSelectCitation,
    );
  } catch {
    // An unparseable post stays readable in its original form.
    content = <pre>{body}</pre>;
  }
  return <div className="tq-message-body">{content}</div>;
});
