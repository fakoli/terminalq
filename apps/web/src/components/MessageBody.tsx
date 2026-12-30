import { Fragment, memo, type ReactNode } from "react";
import { lexer, type MarkedToken, type Token } from "marked";

// Only tokenize. An author cannot inject HTML, remote images, or executable URLs.
function format(nodes: Token[], depth = 0): ReactNode {
  if (depth > 24) throw new RangeError("Excessive message nesting");
  const children = (items: Token[]) => format(items, depth + 1);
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
      case "blockquote": return <blockquote key={i}>{children(part.tokens)}</blockquote>;
      case "br": return <br key={i} />;
      case "hr": return <hr key={i} />;
      case "code": return <pre key={i}><code>{part.text}</code></pre>;
      case "codespan": return <code key={i}>{part.text}</code>;
      case "list": return part.ordered
        ? <ol key={i} start={part.start === "" ? 1 : part.start}>{children(part.items)}</ol>
        : <ul key={i}>{children(part.items)}</ul>;
      case "list_item": return <li key={i}>{children(part.tokens)}</li>;
      case "checkbox": return part.checked ? "[x] " : "[ ] ";
      case "table": return (
        <div key={i} className="tq-message-table" tabIndex={0} role="region" aria-label="Message table">
          <table>
            <thead><tr>{part.header.map((cell, column) =>
              <th key={column} scope="col">{children(cell.tokens)}</th>)}</tr></thead>
            <tbody>{part.rows.map((row, index) =>
              <tr key={index}>{row.map((cell, column) =>
                <td key={column}>{children(cell.tokens)}</td>)}</tr>)}</tbody>
          </table>
        </div>
      );
      case "link": {
        let url: URL;
        try { url = new URL(part.href); } catch { return part.raw; }
        if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) return part.raw;
        return <a key={i} href={url.href} title={url.hostname} rel="noopener noreferrer" target="_blank">
          {children(part.tokens)}
        </a>;
      }
      case "text":
        if (part.tokens) return <Fragment key={i}>{children(part.tokens)}</Fragment>;
        return part.text.split(/(?<![\w.+-])(@[a-zA-Z0-9](?:[\w.-]{0,61}\w)?)(?![\w.-]*\w)/g).map((text, j) =>
          j % 2 ? <span key={j} data-mention-token={text}>{text}</span> : text);
      case "escape": return part.text;
      default: return part.raw;
    }
  });
}

export const MessageBody = memo(function MessageBody({ body }: { body: string }) {
  let content: ReactNode;
  try {
    content = format(lexer(body, { gfm: true, breaks: true }));
  } catch {
    // An unparseable post stays readable in its original form.
    content = <pre>{body}</pre>;
  }
  return <div className="tq-message-body">{content}</div>;
});
