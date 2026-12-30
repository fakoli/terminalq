import { ListIcon } from "./Icons";
import { MessageBody } from "./MessageBody";

export type FormatPanel = "closed" | "editing" | "preview" | "limit";

const formats = [
  ["Bold", "**", <b>B</b>], ["Italic", "*", <i>I</i>], ["Strikethrough", "~~", <s>S</s>],
  ["Bulleted list", "- ", <ListIcon />], ["Numbered list", "1. ", <ListIcon numbered />],
  ["Block quote", "> ", "“ ”"], ["Inline code", "`", "<>"], ["Code block", "```", "{ }"],
] as const;

interface FormattingProps {
  id: string;
  mode: FormatPanel;
  draft: string;
  disabled: boolean;
  apply: (format: string) => void;
  changeMode: (mode: FormatPanel) => void;
}

export function MessageFormatting({ id, mode, draft, disabled, apply, changeMode }: FormattingProps) {
  const preview = mode === "preview";
  return (
    <div className="tq-format-panel" id={id}>
      <div role="group" className="tq-format-actions" aria-label="Text formatting">
        <select aria-label="Heading style" disabled={disabled} value="style"
          onChange={event => apply(event.target.value)}>
          <option value="style" disabled>Style</option>
          <option value="">Paragraph</option>
          <option value="# ">Heading 1</option>
          <option value="## ">Heading 2</option>
          <option value="### ">Heading 3</option>
        </select>
        {formats.map(([label, marker, face]) => (
          <button type="button" key={label} title={label} aria-label={label}
            disabled={disabled} onClick={() => apply(marker)}>{face}</button>
        ))}
        <button type="button" aria-pressed={preview}
          onClick={() => changeMode(preview ? "editing" : "preview")}>Preview</button>
      </div>
      {mode === "limit" && <span role="alert">Formatting would exceed the message limit.</span>}
      {preview && <div className="tq-format-preview" role="region" aria-label="Message preview" tabIndex={0}>
        {draft ? <MessageBody body={draft} /> : "Your message preview will appear here."}
      </div>}
    </div>
  );
}
