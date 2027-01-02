export type CatalystPanelCategory =
  | "fomc"
  | "bls_macro"
  | "sec_filing_window"
  | "earnings_byo"
  | "custom_byo";

export type CatalystPanelFilterCategory = "all" | CatalystPanelCategory;

export type CatalystPanelConfidence =
  | "official_schedule"
  | "estimated_from_filing_history"
  | "user_supplied";

export type CatalystPanelTickerOrigin =
  | "macro_public"
  | "room_watched"
  | "portfolio_granted";

export type CatalystPanelWorkflowCommand = "brief" | "compare" | "earnings" | "macro";

export interface CatalystPanelItem {
  readonly catalyst_id: string;
  readonly category: CatalystPanelCategory;
  readonly title: string;
  readonly ticker: string | null;
  readonly ticker_origin: CatalystPanelTickerOrigin;
  readonly scheduled_at: string;
  readonly window_start_at: string | null;
  readonly window_end_at: string | null;
  readonly confidence: CatalystPanelConfidence;
  readonly confidence_label: string;
  readonly source_provider_id: string;
  readonly license_class: string;
  readonly attribution_text: string;
  readonly source_url: string | null;
  readonly filing_cadence_basis: string | null;
  readonly recommended_workflow: CatalystPanelWorkflowCommand | null;
}

export interface CatalystsPanelData {
  readonly room_id: string;
  readonly mode: "synthetic" | "live";
  readonly generated_at: string;
  readonly horizon_days: number;
  readonly portfolio_grant_active: boolean;
  readonly watched_tickers: readonly string[];
  readonly items: readonly CatalystPanelItem[];
  readonly total: number;
  readonly disclaimers: readonly string[];
}

export interface CatalystsPanelProps {
  readonly data: CatalystsPanelData | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly selectedCategory?: CatalystPanelFilterCategory;
  readonly onSelectCategory?: (category: CatalystPanelFilterCategory) => void;
  readonly onRefresh?: () => void;
  readonly locale?: string;
}

const CATEGORY_FILTER_OPTIONS: readonly {
  readonly id: CatalystPanelFilterCategory;
  readonly label: string;
}[] = [
  { id: "all", label: "All" },
  { id: "fomc", label: "FOMC" },
  { id: "bls_macro", label: "BLS macro" },
  { id: "sec_filing_window", label: "SEC estimates" },
  { id: "earnings_byo", label: "BYO earnings" },
  { id: "custom_byo", label: "BYO custom" },
];

function formatLocaleTimestamp(iso: string, locale?: string): string {
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return iso;
  }
  try {
    return new Intl.DateTimeFormat(locale, {
      dateStyle: "medium",
      timeStyle: "short",
    }).format(new Date(parsed));
  } catch {
    return iso;
  }
}

function formatLocaleDateOnly(iso: string, locale?: string): string {
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return iso;
  }
  try {
    return new Intl.DateTimeFormat(locale, {
      dateStyle: "medium",
    }).format(new Date(parsed));
  } catch {
    return iso;
  }
}

function categoryDisplayLabel(category: CatalystPanelCategory): string {
  switch (category) {
    case "fomc":
      return "FOMC";
    case "bls_macro":
      return "BLS macro";
    case "sec_filing_window":
      return "SEC filing estimate";
    case "earnings_byo":
      return "BYO earnings";
    case "custom_byo":
      return "BYO calendar";
  }
}

function originDisplayLabel(origin: CatalystPanelTickerOrigin): string {
  switch (origin) {
    case "macro_public":
      return "Public macro";
    case "room_watched":
      return "Watched ticker";
    case "portfolio_granted":
      return "Portfolio holding";
  }
}

function confidenceBadgeModifier(confidence: CatalystPanelConfidence): string {
  switch (confidence) {
    case "official_schedule":
      return "tq-catalyst-confidence--official";
    case "estimated_from_filing_history":
      return "tq-catalyst-confidence--estimated";
    case "user_supplied":
      return "tq-catalyst-confidence--byo";
  }
}

function isSafeHttpUrl(url: string | null): url is string {
  if (!url) {
    return false;
  }
  return url.startsWith("https://") || url.startsWith("http://");
}

export function CatalystsPanel({
  data,
  loading,
  error,
  selectedCategory = "all",
  onSelectCategory,
  onRefresh,
  locale,
}: CatalystsPanelProps) {
  const items = data?.items ?? [];
  const totalCount = data?.total ?? 0;

  return (
    <section
      className="tq-inspector-section tq-catalysts-panel"
      aria-label="Upcoming catalysts"
      data-testid="catalysts-panel"
    >
      <div className="tq-inspector-section-head">
        <h3 className="tq-inspector-section-title">Upcoming catalysts</h3>
        <div className="tq-catalysts-head-actions">
          {data ? (
            <span className="tq-meta-line tq-catalysts-count" data-testid="catalysts-summary-meta">
              {totalCount} {totalCount === 1 ? "event" : "events"} · {data.horizon_days}d window
            </span>
          ) : null}
          {onRefresh ? (
            <button
              type="button"
              className="tq-button tq-catalysts-refresh-btn"
              onClick={onRefresh}
              disabled={loading}
              aria-label="Refresh catalysts"
            >
              {loading ? "Refreshing…" : "Refresh"}
            </button>
          ) : null}
        </div>
      </div>

      {data ? (
        <div className="tq-catalysts-context" data-testid="catalysts-context">
          <span className="tq-meta-line">
            {data.mode === "synthetic" ? "Synthetic schedule" : "Live schedule"} · Updated{" "}
            <time dateTime={data.generated_at}>
              {formatLocaleTimestamp(data.generated_at, locale)}
            </time>
          </span>
          {data.watched_tickers.length > 0 ? (
            <span className="tq-meta-line">
              Watched: {data.watched_tickers.join(", ")}
            </span>
          ) : null}
          <span className="tq-meta-line">
            {data.portfolio_grant_active
              ? "Portfolio holdings included"
              : "Portfolio holdings excluded (grant off)"}
          </span>
        </div>
      ) : null}

      {onSelectCategory ? (
        <div
          className="tq-catalysts-filters"
          role="group"
          aria-label="Filter catalysts by category"
        >
          {CATEGORY_FILTER_OPTIONS.map((option) => {
            const active = selectedCategory === option.id;
            return (
              <button
                key={option.id}
                type="button"
                className={`tq-catalysts-filter-btn${active ? " is-active" : ""}`}
                aria-pressed={active}
                onClick={() => onSelectCategory(option.id)}
              >
                {option.label}
              </button>
            );
          })}
        </div>
      ) : null}

      {loading && !data ? (
        <p
          className="tq-status-note tq-catalysts-loading"
          role="status"
          aria-live="polite"
          data-testid="catalysts-loading"
        >
          Loading upcoming catalysts…
        </p>
      ) : null}

      {error ? (
        <div className="tq-catalysts-error" role="alert" data-testid="catalysts-error">
          <p className="tq-status-note">{error}</p>
          {onRefresh ? (
            <button type="button" className="tq-button" onClick={onRefresh}>
              Try again
            </button>
          ) : null}
        </div>
      ) : null}

      {!loading && !error && data && items.length === 0 ? (
        <div className="tq-catalysts-empty" data-testid="catalysts-empty">
          <p className="tq-status-note">
            {selectedCategory === "all"
              ? "No upcoming catalysts are scheduled in this window."
              : "No upcoming catalysts match this category filter."}
          </p>
          {selectedCategory !== "all" && onSelectCategory ? (
            <button
              type="button"
              className="tq-button"
              onClick={() => onSelectCategory("all")}
            >
              Show all categories
            </button>
          ) : null}
        </div>
      ) : null}

      {items.length > 0 ? (
        <ul className="tq-catalysts-list" aria-label="Upcoming catalyst events">
          {items.map((item) => {
            const isEstimated = item.confidence === "estimated_from_filing_history";
            const hasWindow = Boolean(item.window_start_at && item.window_end_at);

            return (
              <li
                key={item.catalyst_id}
                className={`tq-catalyst-card${isEstimated ? " tq-catalyst-card--estimated" : ""}`}
                data-catalyst-id={item.catalyst_id}
                data-catalyst-category={item.category}
                data-confidence={item.confidence}
              >
                <div className="tq-catalyst-card-head">
                  <div className="tq-catalyst-badges">
                    <span className="tq-catalyst-category-tag">
                      {categoryDisplayLabel(item.category)}
                    </span>
                    {item.ticker ? (
                      <span className="tq-catalyst-ticker">{item.ticker}</span>
                    ) : null}
                  </div>
                  <span
                    className={`tq-catalyst-confidence ${confidenceBadgeModifier(item.confidence)}`}
                    data-testid={`catalyst-confidence-${item.catalyst_id}`}
                  >
                    {item.confidence_label}
                  </span>
                </div>

                <h4 className="tq-catalyst-title">{item.title}</h4>

                <div className="tq-catalyst-timing">
                  <span className="tq-catalyst-when">
                    {isEstimated ? "Estimated target: " : "Scheduled: "}
                    <time
                      dateTime={item.scheduled_at}
                      data-testid={`catalyst-time-${item.catalyst_id}`}
                    >
                      {formatLocaleTimestamp(item.scheduled_at, locale)}
                    </time>
                  </span>
                  {hasWindow && item.window_start_at && item.window_end_at ? (
                    <span
                      className="tq-catalyst-window"
                      data-testid={`catalyst-window-${item.catalyst_id}`}
                    >
                      Estimated window:{" "}
                      <time dateTime={item.window_start_at}>
                        {formatLocaleDateOnly(item.window_start_at, locale)}
                      </time>
                      {" – "}
                      <time dateTime={item.window_end_at}>
                        {formatLocaleDateOnly(item.window_end_at, locale)}
                      </time>
                    </span>
                  ) : null}
                </div>

                {item.filing_cadence_basis ? (
                  <p className="tq-catalyst-basis">{item.filing_cadence_basis}</p>
                ) : null}

                <p className="tq-catalyst-attribution">{item.attribution_text}</p>

                <div className="tq-catalyst-footer">
                  <span className="tq-meta-line">{originDisplayLabel(item.ticker_origin)}</span>
                  {item.recommended_workflow ? (
                    <span className="tq-meta-line">
                      Suggested: <code>/{item.recommended_workflow}</code>
                    </span>
                  ) : null}
                  {isSafeHttpUrl(item.source_url) ? (
                    <a
                      href={item.source_url}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="tq-catalyst-source-link"
                    >
                      Source calendar
                    </a>
                  ) : null}
                </div>
              </li>
            );
          })}
        </ul>
      ) : null}

      {data && data.disclaimers.length > 0 ? (
        <ul className="tq-catalysts-disclaimers" aria-label="Catalyst schedule disclaimers">
          {data.disclaimers.map((disclaimer, index) => (
            <li key={`${index}-${disclaimer}`} className="tq-meta-line">
              {disclaimer}
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}
