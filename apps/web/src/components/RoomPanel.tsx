import { PanelErrorState } from "./ErrorState";
import { LoadingState } from "./LoadingState";

export interface MandatePanelData {
  readonly artifact_id: string;
  readonly mandate_text: string;
  readonly risk_band: string;
  readonly cap: {
    readonly max_weight_pct: number;
    readonly cap_label: string;
    readonly cap_status: "within_cap" | "above_cap" | "not_evaluated";
    readonly cap_detail: string;
  };
  readonly targets: readonly {
    readonly target_id: string;
    readonly label: string;
    readonly target_pct: number;
    readonly target_display: string;
    readonly status_label: string;
    readonly detail: string;
  }[];
}

export interface BookPanelData {
  readonly artifact_id: string;
  readonly as_of: string;
  readonly positions: readonly {
    readonly position_id: string;
    readonly symbol: string;
    readonly name: string;
    readonly weight_pct: number;
    readonly weight_display: string;
    readonly market_value: number;
    readonly market_value_display: string;
    readonly status_label: string;
  }[];
  readonly totals: {
    readonly market_value: number;
    readonly market_value_display: string;
    readonly position_count: number;
  };
  readonly warnings: readonly string[];
}

export interface LedgerPanelData {
  readonly artifact_id: string;
  readonly entries: readonly {
    readonly entry_id: string;
    readonly recorded_at: string;
    readonly label: string;
    readonly detail: string;
    readonly status_label: string;
    readonly amount: number;
    readonly amount_display: string;
  }[];
}

export interface VerdictPanelData {
  readonly artifact_id: string;
  readonly verdict: string;
  readonly verdict_code: string;
  readonly confidence_label: string;
  readonly dissent: readonly {
    readonly dissent_id: string;
    readonly contributor: {
      readonly principal_id: string;
      readonly kind: "human" | "bot";
      readonly display_name: string;
      readonly handle?: string;
    };
    readonly label: "challenge" | "objection";
    readonly position: string;
    readonly rationale: string;
    readonly evidence_ids: readonly string[];
  }[];
}

export interface WatchlistPanelData {
  readonly artifact_id: string;
  readonly items: readonly {
    readonly item_id: string;
    readonly symbol: string;
    readonly label: string;
    readonly observation_display: string;
    readonly status_label: string;
    readonly note: string;
    readonly observation_time: string;
    readonly evidence_ids: readonly string[];
  }[];
}

const UTC_MONTHS = [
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

export type RoomPanelKey = "mandate" | "book" | "ledger" | "verdict" | "watchlist";

export interface RoomPanelError {
  readonly title?: string;
  readonly detail: string;
  readonly code?: string;
  readonly retrying?: boolean;
}

export type RoomPanelErrors = Partial<Record<RoomPanelKey, RoomPanelError>>;
export type RoomRetryingPanels = Partial<Record<RoomPanelKey, boolean>>;

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcClock(iso: string | null | undefined, includeSeconds = false): string {
  if (!iso) {
    return "— UTC";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "— UTC";
  }
  const date = new Date(parsed);
  const hh = pad2(date.getUTCHours());
  const mm = pad2(date.getUTCMinutes());
  if (!includeSeconds) {
    return `${hh}:${mm} UTC`;
  }
  const ss = pad2(date.getUTCSeconds());
  return `${hh}:${mm}:${ss} UTC`;
}

function formatUtcDayMonth(iso: string | null | undefined): string {
  if (!iso) {
    return "—";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "—";
  }
  const date = new Date(parsed);
  const month = UTC_MONTHS[date.getUTCMonth()] ?? "";
  return `${pad2(date.getUTCDate())} ${month}`;
}

function pluralize(count: number, singular: string, plural: string): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

function capStatusClass(capStatus: MandatePanelData["cap"]["cap_status"]): string {
  if (capStatus === "within_cap") {
    return "nw-cap-status nw-cap-status-ok";
  }
  if (capStatus === "above_cap") {
    return "nw-cap-status nw-cap-status-dissent";
  }
  return "nw-cap-status";
}

export interface VerdictStripProps {
  readonly verdict?: VerdictPanelData;
  readonly hasSnapshot: boolean;
  readonly error?: RoomPanelError;
  readonly retrying?: boolean;
  readonly onRetry?: () => void;
}

export function VerdictStrip({
  verdict,
  hasSnapshot,
  error,
  retrying = false,
  onRetry,
}: VerdictStripProps) {
  if (error) {
    return (
      <PanelErrorState
        panelName="Verdict"
        title={error.title}
        detail={error.detail}
        code={error.code}
        retrying={Boolean(error.retrying || retrying)}
        onRetry={onRetry}
      />
    );
  }

  if (!verdict) {
    if (!hasSnapshot) {
      return null;
    }
    if (onRetry) {
      return (
        <PanelErrorState
          panelName="Verdict"
          title="Verdict missing"
          detail="No current verdict artifact was returned in this room snapshot."
          code="PANEL MISSING"
          retrying={retrying}
          onRetry={onRetry}
        />
      );
    }
    return <p className="nw-side-note">No verdict artifact loaded.</p>;
  }

  return (
    <>
      <div
        className="nw-verdict-strip"
        data-artifact-id={verdict.artifact_id}
        data-verdict-code={verdict.verdict_code}
      >
        <div className="nw-verdict-cell">
          <span className="nw-micro">VERDICT</span>
          <span className="nw-verdict-value">{verdict.verdict}</span>
        </div>
        <div className="nw-verdict-cell">
          <span className="nw-micro">POSTURE</span>
          <span className="nw-verdict-value nw-verdict-value-amber">
            {verdict.verdict_code}
          </span>
        </div>
        <div className="nw-verdict-cell">
          <span className="nw-micro">CONFIDENCE</span>
          <span className="nw-verdict-value">{verdict.confidence_label}</span>
        </div>
      </div>

      {verdict.dissent.length > 0
        ? verdict.dissent.map((entry) => (
            <div
              key={entry.dissent_id}
              className="nw-dissent-line"
              role="note"
              aria-label="Verdict dissent"
              data-dissent-id={entry.dissent_id}
            >
              <span className="nw-dissent-tag">{entry.label}</span>
              <p className="nw-dissent-text">
                {entry.contributor.display_name}: {entry.position} {entry.rationale}
              </p>
            </div>
          ))
        : null}
    </>
  );
}

export interface RoomPanelProps {
  readonly mandate?: MandatePanelData;
  readonly book?: BookPanelData;
  readonly ledger?: LedgerPanelData;
  readonly watchlist?: WatchlistPanelData;
  readonly loading?: boolean;
  readonly hasSnapshot: boolean;
  readonly synthetic?: boolean;
  readonly panelErrors?: RoomPanelErrors;
  readonly retryingPanels?: RoomRetryingPanels;
  readonly onRetryPanel?: (panel: RoomPanelKey) => void;
}

export function RoomPanel({
  mandate,
  book,
  ledger,
  watchlist,
  loading = false,
  hasSnapshot,
  synthetic = false,
  panelErrors,
  retryingPanels,
  onRetryPanel,
}: RoomPanelProps) {
  const mandateError = hasSnapshot ? panelErrors?.mandate : undefined;
  const bookError = hasSnapshot ? panelErrors?.book : undefined;
  const ledgerError = hasSnapshot ? panelErrors?.ledger : undefined;
  const watchlistError = hasSnapshot ? panelErrors?.watchlist : undefined;

  const mandateMissing = hasSnapshot && !loading && !mandateError && !mandate;
  const bookMissing = hasSnapshot && !loading && !bookError && !book;
  const ledgerMissing = hasSnapshot && !loading && !ledgerError && !ledger;
  const watchlistMissing = hasSnapshot && !loading && !watchlistError && !watchlist;

  return (
    <aside
      className="nw-side-rail"
      aria-label="Mandate, book and ledger"
      aria-busy={loading || undefined}
    >
      <section
        className="nw-side-panel"
        aria-labelledby="side-mandate-heading"
        data-panel-state={
          loading
            ? "loading"
            : mandateError
              ? "error"
              : mandate
                ? "ready"
                : mandateMissing
                  ? "missing"
                  : "empty"
        }
      >
        <div className="nw-side-head">
          <h2 id="side-mandate-heading" className="nw-side-title">
            Mandate
          </h2>
          {loading ? (
            <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-30" aria-hidden="true" />
          ) : mandateError ? (
            <span className="nw-side-meta nw-side-meta-error">unavailable</span>
          ) : mandate ? (
            <span className="nw-side-meta">
              {mandate.risk_band} · {mandate.cap.max_weight_pct}% max
            </span>
          ) : (
            <span className="nw-side-meta">—</span>
          )}
        </div>

        {loading ? (
          <LoadingState variant="panel" panelName="Mandate" barWidth="full" />
        ) : mandateError ? (
          <PanelErrorState
            panelName="Mandate"
            title={mandateError.title}
            detail={mandateError.detail}
            code={mandateError.code}
            retrying={Boolean(mandateError.retrying || retryingPanels?.mandate)}
            onRetry={onRetryPanel ? () => onRetryPanel("mandate") : undefined}
          />
        ) : mandate ? (
          <>
            <p className="nw-side-note">{mandate.mandate_text}</p>
            <div className="nw-mandate-summary">
              <div className="nw-mandate-cap-row">
                <span>{mandate.cap.cap_label}</span>
                <span className={capStatusClass(mandate.cap.cap_status)}>
                  {mandate.cap.cap_status}
                </span>
              </div>
              <p className="nw-mandate-detail">{mandate.cap.cap_detail}</p>
            </div>
            {mandate.targets.length > 0 ? (
              <ul className="nw-target-list">
                {mandate.targets.map((target) => (
                  <li key={target.target_id} className="nw-target-row">
                    <div className="nw-target-head">
                      <span>{target.label}</span>
                      <span>{target.target_display}</span>
                    </div>
                    <div className="nw-target-meta">
                      <span>{target.status_label}</span>
                      <span>{target.detail}</span>
                    </div>
                  </li>
                ))}
              </ul>
            ) : null}
          </>
        ) : mandateMissing && onRetryPanel ? (
          <PanelErrorState
            panelName="Mandate"
            title="Mandate missing"
            detail="No current mandate artifact was returned in this room snapshot."
            code="PANEL MISSING"
            retrying={Boolean(retryingPanels?.mandate)}
            onRetry={() => onRetryPanel("mandate")}
          />
        ) : (
          <p className="nw-side-note">No mandate artifact loaded.</p>
        )}
      </section>

      <section
        className="nw-side-panel"
        aria-labelledby="side-book-heading"
        data-panel-state={
          loading
            ? "loading"
            : bookError
              ? "error"
              : book
                ? "ready"
                : bookMissing
                  ? "missing"
                  : "empty"
        }
      >
        <div className="nw-side-head">
          <h2 id="side-book-heading" className="nw-side-title">
            The book
          </h2>
          {loading ? (
            <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-45" aria-hidden="true" />
          ) : bookError ? (
            <span className="nw-side-meta nw-side-meta-error">unavailable</span>
          ) : book ? (
            <span className="nw-side-meta">
              {formatUtcDayMonth(book.as_of)} · {book.totals.market_value_display}
            </span>
          ) : (
            <span className="nw-side-meta">—</span>
          )}
        </div>

        {loading ? (
          <LoadingState variant="panel" panelName="The book" barWidth="80" />
        ) : bookError ? (
          <PanelErrorState
            panelName="The book"
            title={bookError.title}
            detail={bookError.detail}
            code={bookError.code}
            retrying={Boolean(bookError.retrying || retryingPanels?.book)}
            onRetry={onRetryPanel ? () => onRetryPanel("book") : undefined}
          />
        ) : book ? (
          <>
            {book.positions.length > 0 ? (
              <table className="nw-book-table">
                <caption className="nw-sr-only">The book</caption>
                <thead>
                  <tr>
                    <th scope="col">Symbol</th>
                    <th scope="col" className="nw-book-num">
                      Weight
                    </th>
                    <th scope="col" className="nw-book-num">
                      Value
                    </th>
                    <th scope="col">Status</th>
                  </tr>
                </thead>
                <tbody>
                  {book.positions.map((position) => (
                    <tr key={position.position_id} data-position-id={position.position_id}>
                      <td>
                        <span className="nw-book-symbol">{position.symbol}</span>
                        <span className="nw-sr-only"> {position.name}</span>
                      </td>
                      <td className="nw-book-num">{position.weight_display}</td>
                      <td className="nw-book-num">{position.market_value_display}</td>
                      <td>{position.status_label}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <p className="nw-side-note">No positions recorded in this book.</p>
            )}

            <div className="nw-book-totals" data-server-count="position_count">
              <span>{pluralize(book.totals.position_count, "position", "positions")}</span>
              <span>Total {book.totals.market_value_display}</span>
            </div>

            {book.warnings.length > 0 ? (
              <ul className="nw-book-warnings">
                {book.warnings.map((warning, index) => (
                  <li key={`${index}-${warning}`} className="nw-book-flag">
                    {warning}
                  </li>
                ))}
              </ul>
            ) : null}
          </>
        ) : bookMissing && onRetryPanel ? (
          <PanelErrorState
            panelName="The book"
            title="Book missing"
            detail="No current book artifact was returned in this room snapshot."
            code="PANEL MISSING"
            retrying={Boolean(retryingPanels?.book)}
            onRetry={() => onRetryPanel("book")}
          />
        ) : (
          <p className="nw-side-note">No book loaded.</p>
        )}
      </section>

      <section
        className="nw-side-panel"
        aria-labelledby="side-watchlist-heading"
        data-panel-state={
          loading
            ? "loading"
            : watchlistError
              ? "error"
              : watchlist
                ? "ready"
                : watchlistMissing
                  ? "missing"
                  : "empty"
        }
      >
        <div className="nw-side-head">
          <h2 id="side-watchlist-heading" className="nw-side-title">
            Watchlist
          </h2>
          {loading ? (
            <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-30" aria-hidden="true" />
          ) : watchlistError ? (
            <span className="nw-side-meta nw-side-meta-error">unavailable</span>
          ) : watchlist ? (
            <span className="nw-side-meta">
              {pluralize(watchlist.items.length, "item", "items")}
            </span>
          ) : (
            <span className="nw-side-meta">—</span>
          )}
        </div>

        {loading ? (
          <LoadingState variant="panel" panelName="Watchlist" barWidth="65" />
        ) : watchlistError ? (
          <PanelErrorState
            panelName="Watchlist"
            title={watchlistError.title}
            detail={watchlistError.detail}
            code={watchlistError.code}
            retrying={Boolean(watchlistError.retrying || retryingPanels?.watchlist)}
            onRetry={onRetryPanel ? () => onRetryPanel("watchlist") : undefined}
          />
        ) : watchlist && watchlist.items.length > 0 ? (
          <ul className="nw-watchlist-list">
            {watchlist.items.map((item) => (
              <li
                key={item.item_id}
                className="nw-watchlist-item"
                data-watchlist-item-id={item.item_id}
              >
                <div className="nw-watchlist-head">
                  <span className="nw-watchlist-symbol">{item.symbol}</span>
                  <span className="nw-watchlist-obs">{item.observation_display}</span>
                  <span className="nw-watchlist-status">{item.status_label}</span>
                </div>
                <span className="nw-watchlist-label">{item.label}</span>
                <p className="nw-watchlist-note">{item.note}</p>
                <span className="nw-watchlist-meta">
                  observed {formatUtcClock(item.observation_time, true)}
                  {item.evidence_ids.length > 0
                    ? ` · ${pluralize(item.evidence_ids.length, "source", "sources")}`
                    : ""}
                </span>
              </li>
            ))}
          </ul>
        ) : watchlist ? (
          <p className="nw-side-note">No watchlist items recorded.</p>
        ) : watchlistMissing && onRetryPanel ? (
          <PanelErrorState
            panelName="Watchlist"
            title="Watchlist missing"
            detail="No current watchlist artifact was returned in this room snapshot."
            code="PANEL MISSING"
            retrying={Boolean(retryingPanels?.watchlist)}
            onRetry={() => onRetryPanel("watchlist")}
          />
        ) : (
          <p className="nw-side-note">No watchlist loaded.</p>
        )}
      </section>

      <section
        className="nw-side-panel"
        aria-labelledby="side-ledger-heading"
        data-panel-state={
          loading
            ? "loading"
            : ledgerError
              ? "error"
              : ledger
                ? "ready"
                : ledgerMissing
                  ? "missing"
                  : "empty"
        }
      >
        <div className="nw-side-head">
          <h2 id="side-ledger-heading" className="nw-side-title">
            Ledger
          </h2>
          {loading ? (
            <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-30" aria-hidden="true" />
          ) : ledgerError ? (
            <span className="nw-side-meta nw-side-meta-error">unavailable</span>
          ) : (
            <span className="nw-side-meta">
              {ledger ? pluralize(ledger.entries.length, "entry", "entries") : "0 entries"}
            </span>
          )}
        </div>

        {loading ? (
          <LoadingState variant="panel" panelName="Ledger" barWidth="65" />
        ) : ledgerError ? (
          <PanelErrorState
            panelName="Ledger"
            title={ledgerError.title}
            detail={ledgerError.detail}
            code={ledgerError.code}
            retrying={Boolean(ledgerError.retrying || retryingPanels?.ledger)}
            onRetry={onRetryPanel ? () => onRetryPanel("ledger") : undefined}
          />
        ) : ledger && ledger.entries.length > 0 ? (
          <ul className="nw-ledger-list">
            {ledger.entries.map((entry) => (
              <li key={entry.entry_id} className="nw-ledger-row" data-entry-id={entry.entry_id}>
                <span className="nw-ledger-tag">{entry.status_label}</span>
                <span>
                  {entry.label} ({entry.amount_display}) — {entry.detail}
                </span>
              </li>
            ))}
          </ul>
        ) : ledger ? (
          <p className="nw-side-note">No ledger entries recorded.</p>
        ) : ledgerMissing && onRetryPanel ? (
          <PanelErrorState
            panelName="Ledger"
            title="Ledger missing"
            detail="No current ledger artifact was returned in this room snapshot."
            code="PANEL MISSING"
            retrying={Boolean(retryingPanels?.ledger)}
            onRetry={() => onRetryPanel("ledger")}
          />
        ) : (
          <p className="nw-side-note">No ledger entries recorded.</p>
        )}

        <p className="nw-ledger-note">
          {hasSnapshot
            ? synthetic
              ? "synthetic demo · not advice"
              : "live workspace · server-provided data"
            : "night wire shell"}
        </p>
      </section>
    </aside>
  );
}
