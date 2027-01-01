import { ChevronIcon } from "../components/Icons";

import type { components } from "../api/schema";
import type { WireProblem } from "./mentions";

const PANEL_TITLE = "Portfolio";

export type BookProblemView = WireProblem;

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

// Compile-time schema alignment checks against generated OpenAPI types.
type AssertAssignable<Source, Target> = Source extends Target ? true : never;
export type BookSchemaContractChecks = readonly [
  AssertAssignable<components["schemas"]["BookArtifact"], BookArtifactView>,
  AssertAssignable<components["schemas"]["Position"], BookPositionView>,
  AssertAssignable<components["schemas"]["BookCapStatus"], BookCapStatusView>,
  AssertAssignable<components["schemas"]["Problem"], WireProblem>,
];

export interface BookPanelProps {
  /** Authoritative BookArtifact from the server (null while loading or unavailable). */
  readonly book: BookArtifactView | null;
  /**
   * Callback invoked when a holding row or symbol button is activated.
   * Receives `prompt` (`Brief the desk on {SYMBOL}.`) and `symbol`.
   * Callers populate and focus the ask input without auto-submitting.
   */
  readonly onSelectSymbol?: (prompt: string, symbol: string) => void;
  /** Optional RFC 9457 Problem rendered when the book failed to load. */
  readonly error?: WireProblem | null;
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

function resolveQuoteDisplay(
  numericValue: number | null | undefined,
  displayText: string | undefined,
): string {
  if (displayText && displayText.trim().length > 0) {
    return displayText;
  }
  if (numericValue === null || numericValue === undefined) {
    return EM_DASH;
  }
  return String(numericValue);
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

  if (!book) {
    return (
      <section
        className="nightwire-panel nightwire-panel-book"
        aria-label={PANEL_TITLE}
        aria-busy={isLoading || undefined}
      >
        <div className="nightwire-panel-head">
          <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
            {PANEL_TITLE}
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
            <span className="nightwire-side-problem-title">
              {error.title || "Book unavailable"}
            </span>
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
      aria-label={PANEL_TITLE}
      data-book-id={book.artifact_id}
      data-book-revision={book.revision}
    >
      <div className="nightwire-panel-head">
        <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
          {PANEL_TITLE}
        </h2>
        <span className="nightwire-micro nightwire-panel-meta">
          {formattedAsOf ? (
            <>
              <time dateTime={book.as_of}>{formattedAsOf}</time>
              {totalDisplay && <strong>{totalDisplay}</strong>}
            </>
          ) : (
            <strong>{totalDisplay}</strong>
          )}
        </span>
      </div>

      {book.positions.length === 0 ? (
        <p className="nightwire-panel-empty">No holdings recorded.</p>
      ) : (
        <table className="nightwire-book-table" aria-label="Holdings">
          <caption className="nightwire-sr-only">Portfolio</caption>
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
                Change
              </th>
            </tr>
          </thead>
          <tbody>
            {book.positions.map((position) => {
              const lastText = resolveQuoteDisplay(position.last_price, position.last_display);
              const chgText = resolveQuoteDisplay(position.change_pct, position.change_display);
              const chgTone = resolveChangeToneClass(position, chgText);
              const chgClassName = chgTone
                ? `nightwire-book-num ${chgTone}`
                : "nightwire-book-num";
              const rowLabel = `Brief the desk on ${position.symbol}`;

              return (
                <tr
                  key={position.position_id}
                  className="nightwire-book-row"
                  data-symbol={position.symbol}
                >
                  <td className="nightwire-book-sym">
                    <button
                      type="button"
                      className="nightwire-book-row-btn"
                      title={rowLabel}
                      aria-label={rowLabel}
                      onClick={() => handleRowActivate(position.symbol)}
                    >
                      {position.symbol}<ChevronIcon size={12} />
                    </button>
                  </td>
                  <td className="nightwire-book-num">
                    <button
                      type="button"
                      tabIndex={-1}
                      className="nightwire-book-cell-btn"
                      onClick={() => handleRowActivate(position.symbol)}
                    >
                      {position.weight_display || EM_DASH}
                    </button>
                  </td>
                  <td className="nightwire-book-num">
                    <button
                      type="button"
                      tabIndex={-1}
                      className="nightwire-book-cell-btn"
                      onClick={() => handleRowActivate(position.symbol)}
                    >
                      {lastText}
                    </button>
                  </td>
                  <td className={chgClassName}>
                    <button
                      type="button"
                      tabIndex={-1}
                      className="nightwire-book-cell-btn"
                      onClick={() => handleRowActivate(position.symbol)}
                    >
                      {chgText}
                    </button>
                  </td>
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
