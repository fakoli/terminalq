import type { KeyboardEvent } from "react";

import type { components } from "../api/schema";

export interface BookPositionView {
  readonly position_id: string;
  readonly symbol: string;
  readonly name: string;
  readonly weight_pct: number;
  readonly weight_display: string;
  readonly market_value: number;
  readonly market_value_display: string;
  readonly status_label: string;
  readonly last_price?: number | null;
  readonly last_display?: string;
  readonly change_pct?: number | null;
  readonly change_display?: string;
  readonly cap_eligible?: boolean;
  readonly flags?: readonly string[];
}

export interface BookTotalsView {
  readonly market_value: number;
  readonly market_value_display: string;
  readonly position_count: number;
}

export interface BookCapStatusView {
  readonly status: "over" | "inside" | "not_evaluated";
  readonly text: string;
  readonly symbol?: string | null;
  readonly weight_pct?: number | null;
  readonly cap_pct?: number | null;
  readonly over_pts?: number | null;
}

export interface BookArtifactView {
  readonly artifact_id: string;
  readonly room_id: string;
  readonly kind: "book";
  readonly revision: number;
  readonly created_at: string;
  readonly as_of: string;
  readonly positions: readonly BookPositionView[];
  readonly totals: BookTotalsView;
  readonly warnings: readonly string[];
  readonly status: "current" | "superseded";
  readonly cap_status?: BookCapStatusView;
  readonly target_mix_display?: string;
}

export interface BookProblemView {
  readonly type: string;
  readonly title: string;
  readonly status: number;
  readonly detail: string;
  readonly code: string;
  readonly instance: string;
}

// Compile-time schema alignment checks against generated OpenAPI types.
type AssertAssignable<Source, Target> = Source extends Target ? true : never;
export type BookSchemaContractChecks = readonly [
  AssertAssignable<components["schemas"]["BookArtifact"], BookArtifactView>,
  AssertAssignable<components["schemas"]["Position"], BookPositionView>,
  AssertAssignable<components["schemas"]["BookCapStatus"], BookCapStatusView>,
  AssertAssignable<components["schemas"]["Problem"], BookProblemView>,
];

export interface BookPanelProps {
  /** Authoritative BookArtifact from the server (null while loading or unavailable). */
  readonly book: BookArtifactView | null;
  /**
   * Callback invoked when a holding row is activated (click / Enter / Space).
   * Receives `prompt` (`Brief the desk on {SYMBOL}.`) and `symbol`.
   * Callers populate and focus the ask input without auto-submitting.
   */
  readonly onSelectSymbol?: (prompt: string, symbol: string) => void;
  /** Optional RFC 9457 Problem rendered when the book failed to load. */
  readonly error?: BookProblemView | null;
  /** Optional retry handler shown when `book === null` and `error` is present. */
  readonly onRetry?: () => void;
  /** True during first-paint skeleton loading when `book === null`. */
  readonly isLoading?: boolean;
  /** Optional prefix scoping element IDs. */
  readonly idPrefix?: string;
}

const EM_DASH = "—";
const UTC_MONTH_SHORT = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
] as const;

const STRICT_ISO_PATTERN =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d{1,9})?)?(Z|[+-]\d{2}:\d{2})$/;

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

/** Format an RFC 3339 timestamp strictly in UTC as `DD Mon` (e.g. `22 Dec`). */
export function formatBookAsOfUtc(asOf: string | null | undefined): string | null {
  if (!asOf) {
    return null;
  }
  const trimmed = asOf.trim();
  const match = STRICT_ISO_PATTERN.exec(trimmed);
  if (!match) {
    return null;
  }

  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = match[6] === undefined ? 0 : Number(match[6]);
  const offset = match[7]!;

  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59) {
    return null;
  }

  const calendarCheck = new Date(Date.UTC(year, month - 1, day));
  if (
    calendarCheck.getUTCFullYear() !== year ||
    calendarCheck.getUTCMonth() !== month - 1 ||
    calendarCheck.getUTCDate() !== day
  ) {
    return null;
  }

  if (offset !== "Z") {
    const offsetHour = Number(offset.slice(1, 3));
    const offsetMinute = Number(offset.slice(4, 6));
    if (offsetHour > 23 || offsetMinute > 59) {
      return null;
    }
  }

  const epochMs = Date.parse(trimmed);
  if (!Number.isFinite(epochMs)) {
    return null;
  }
  const parsed = new Date(epochMs);
  const monthLabel = UTC_MONTH_SHORT[parsed.getUTCMonth()];
  if (!monthLabel) {
    return null;
  }
  return `${pad2(parsed.getUTCDate())} ${monthLabel}`;
}

/** Build the exact Night Wire prefill prompt for a Book holding symbol. */
export function buildBookPrefillPrompt(symbol: string): string {
  return `Brief the desk on ${symbol}.`;
}

function resolveLastDisplay(position: BookPositionView): string {
  if (position.last_price === null) {
    return EM_DASH;
  }
  if (position.last_display && position.last_display.trim().length > 0) {
    return position.last_display;
  }
  if (position.last_price !== undefined) {
    return String(position.last_price);
  }
  return EM_DASH;
}

function resolveChangeDisplay(position: BookPositionView): string {
  if (position.change_pct === null) {
    return EM_DASH;
  }
  if (position.change_display && position.change_display.trim().length > 0) {
    return position.change_display;
  }
  if (position.change_pct !== undefined) {
    return String(position.change_pct);
  }
  return EM_DASH;
}

function resolveChangeToneClass(position: BookPositionView, displayText: string): string {
  if (position.change_pct === null || displayText === EM_DASH) {
    return "";
  }
  if (typeof position.change_pct === "number") {
    if (position.change_pct > 0) {
      return "nightwire-book-up";
    }
    if (position.change_pct < 0) {
      return "nightwire-book-down";
    }
    return "";
  }
  const trimmed = displayText.trim();
  if (trimmed.startsWith("+")) {
    return "nightwire-book-up";
  }
  if (trimmed.startsWith("-") || trimmed.startsWith("−")) {
    return "nightwire-book-down";
  }
  return "";
}

function resolveCapFlagClass(status: BookCapStatusView["status"]): string {
  if (status === "over") {
    return "nightwire-book-flag is-warn";
  }
  if (status === "inside") {
    return "nightwire-book-flag is-ok";
  }
  return "nightwire-book-flag";
}

export function BookPanel({
  book,
  onSelectSymbol,
  error = null,
  onRetry,
  isLoading = false,
  idPrefix = "nightwire",
}: BookPanelProps) {
  const headingId = `${idPrefix}-book-heading`;

  const handleRowActivate = (symbol: string) => {
    onSelectSymbol?.(buildBookPrefillPrompt(symbol), symbol);
  };

  const handleRowKeyDown = (event: KeyboardEvent<HTMLTableRowElement>, symbol: string) => {
    if (event.key === "Enter" || event.key === " " || event.key === "Spacebar") {
      event.preventDefault();
      handleRowActivate(symbol);
    }
  };

  if (!book) {
    return (
      <section
        className="nightwire-panel nightwire-panel-book"
        aria-labelledby={headingId}
        aria-busy={isLoading || undefined}
      >
        <div className="nightwire-panel-head">
          <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
            The book
          </h2>
        </div>
        {isLoading ? (
          <div className="nightwire-side-skeleton" aria-hidden="true">
            <div className="nightwire-side-skeleton-bar nightwire-side-skeleton-bar-wide" />
            <div className="nightwire-side-skeleton-bar nightwire-side-skeleton-bar-mid" />
            <div className="nightwire-side-skeleton-bar nightwire-side-skeleton-bar-wide" />
          </div>
        ) : error ? (
          <div className="nightwire-side-problem" role="status">
            <span className="nightwire-side-problem-title">Book unavailable</span>
            <span className="nightwire-side-problem-detail">{error.detail}</span>
            {onRetry ? (
              <div>
                <button type="button" className="nightwire-side-retry" onClick={onRetry}>
                  Retry
                </button>
              </div>
            ) : null}
          </div>
        ) : (
          <p className="nightwire-panel-empty">No holdings recorded.</p>
        )}
      </section>
    );
  }

  const formattedAsOf = formatBookAsOfUtc(book.as_of);
  const totalDisplay = book.totals.market_value_display.trim();
  const hasCapStatus = Boolean(book.cap_status && book.cap_status.text.trim().length > 0);
  const hasTargetMix = Boolean(book.target_mix_display && book.target_mix_display.trim().length > 0);

  return (
    <section
      className="nightwire-panel nightwire-panel-book"
      aria-labelledby={headingId}
      data-book-id={book.artifact_id}
      data-book-revision={book.revision}
    >
      <div className="nightwire-panel-head">
        <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
          The book
        </h2>
        <span className="nightwire-micro nightwire-panel-meta">
          {formattedAsOf ? (
            <>
              <time dateTime={book.as_of}>{formattedAsOf}</time>
              {totalDisplay ? ` · ${totalDisplay}` : ""}
            </>
          ) : (
            totalDisplay
          )}
        </span>
      </div>

      {book.positions.length === 0 ? (
        <p className="nightwire-panel-empty">No holdings recorded.</p>
      ) : (
        <table className="nightwire-book-table" aria-label="Holdings">
          <caption className="nightwire-sr-only">The book</caption>
          <thead>
            <tr>
              <th scope="col">Symbol</th>
              <th scope="col" className="nightwire-book-num">
                Weight
              </th>
              <th scope="col" className="nightwire-book-num">
                Last
              </th>
              <th scope="col" className="nightwire-book-num">
                Chg
              </th>
            </tr>
          </thead>
          <tbody>
            {book.positions.map((position) => {
              const lastText = resolveLastDisplay(position);
              const chgText = resolveChangeDisplay(position);
              const chgTone = resolveChangeToneClass(position, chgText);
              const chgClassName = chgTone
                ? `nightwire-book-num ${chgTone}`
                : "nightwire-book-num";
              const rowLabel = `Brief the desk on ${position.symbol}`;

              return (
                <tr
                  key={position.position_id}
                  className="nightwire-book-row"
                  tabIndex={0}
                  role="button"
                  data-symbol={position.symbol}
                  title={rowLabel}
                  aria-label={rowLabel}
                  onClick={() => handleRowActivate(position.symbol)}
                  onKeyDown={(event) => handleRowKeyDown(event, position.symbol)}
                >
                  <td className="nightwire-book-sym">{position.symbol}</td>
                  <td className="nightwire-book-num">
                    {position.weight_display || EM_DASH}
                  </td>
                  <td className="nightwire-book-num">{lastText}</td>
                  <td className={chgClassName}>{chgText}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}

      {hasCapStatus && book.cap_status ? (
        <div
          className={resolveCapFlagClass(book.cap_status.status)}
          data-cap-status={book.cap_status.status}
        >
          {book.cap_status.text}
        </div>
      ) : null}

      {hasTargetMix ? (
        <div className="nightwire-book-foot nightwire-micro">{book.target_mix_display}</div>
      ) : null}

      {book.warnings.length > 0 ? (
        <ul className="nightwire-book-warnings" aria-label="Book warnings">
          {book.warnings.map((warning, index) => (
            <li key={`${book.artifact_id}-warn-${index}`}>{warning}</li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}
