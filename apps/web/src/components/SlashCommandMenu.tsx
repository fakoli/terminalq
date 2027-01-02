export interface SlashCommandOption {
  readonly id: string;
  readonly command: string;
  readonly syntax: string;
  readonly description: string;
  readonly example: string;
}

export interface SlashCommandValidation {
  readonly severity: "hint" | "error";
  readonly message: string;
}

export interface SlashCommandMenuProps {
  readonly listboxId: string;
  readonly open: boolean;
  readonly options: readonly SlashCommandOption[];
  readonly activeIndex: number;
  readonly onSelect: (option: SlashCommandOption) => void;
  readonly validationId: string;
  readonly validation: SlashCommandValidation | null;
}

export function SlashCommandMenu({
  listboxId,
  open,
  options,
  activeIndex,
  onSelect,
  validationId,
  validation,
}: SlashCommandMenuProps) {
  const clampedActiveIndex =
    options.length > 0 ? Math.min(Math.max(activeIndex, 0), options.length - 1) : 0;

  return (
    <>
      {open && options.length > 0 ? (
        <div
          id={listboxId}
          role="listbox"
          aria-label="Research slash commands"
          className="tq-mention-popover tq-slash-popover"
          data-testid="composer-slash-popover"
        >
          {options.map((option, index) => {
            const isSelected = index === clampedActiveIndex;
            return (
              <button
                key={option.id}
                id={option.id}
                type="button"
                role="option"
                aria-selected={isSelected}
                className="tq-slash-option"
                data-slash-option={option.command}
                onMouseDown={(event) => {
                  event.preventDefault();
                }}
                onClick={() => onSelect(option)}
              >
                <span className="tq-slash-option-main">
                  <span className="tq-slash-option-syntax">{option.syntax}</span>
                  <span className="tq-slash-option-desc">{option.description}</span>
                </span>
                <span className="tq-slash-option-example">{option.example}</span>
              </button>
            );
          })}
        </div>
      ) : null}

      {!open && validation !== null ? (
        <div
          id={validationId}
          role={validation.severity === "error" ? "alert" : "status"}
          className={`tq-slash-validation${validation.severity === "error" ? " is-error" : ""}`}
          data-testid="composer-slash-validation"
          data-severity={validation.severity}
        >
          {validation.message}
        </div>
      ) : null}
    </>
  );
}
