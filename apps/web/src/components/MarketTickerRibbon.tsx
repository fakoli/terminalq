import { useId } from "react";
import type { MarketTickerQuote, MarketTickerResponse } from "../api/marketTicker";
import { useMarketTicker } from "../hooks/useMarketTicker";
import { CloseIcon, SlidersIcon } from "./Icons";

export interface MarketTickerRibbonProps {
  readonly roomId: string | null;
  readonly mode: "synthetic" | "live";
  readonly canOpenChart: boolean;
  readonly onSelectSymbol?: (symbol: string) => void;
}

interface MarketTickerRibbonViewProps {
  readonly data: MarketTickerResponse | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly paused: boolean;
  readonly hidden: boolean;
  readonly roomAware: boolean;
  readonly customSymbols: readonly string[];
  readonly mode: "synthetic" | "live";
  readonly canOpenChart: boolean;
  readonly customizeOpen: boolean;
  readonly inputValue: string;
  readonly inputError: string | null;
  readonly popoverId: string;
  readonly onSelectSymbol?: (symbol: string) => void;
  readonly onTogglePaused: () => void;
  readonly onToggleHidden: () => void;
  readonly onToggleRoomAware: () => void;
  readonly onToggleCustomize: () => void;
  readonly onCloseCustomize: () => void;
  readonly onInputChange: (next: string) => void;
  readonly onSubmitSymbol: () => void;
  readonly onRemoveSymbol: (symbol: string) => void;
  readonly onResetSymbols: () => void;
}

function TrendArrow({ direction }: { readonly direction: MarketTickerQuote["direction"] }) {
  if (direction === "up") {
    return (
      <svg
        width="10"
        height="10"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth="2.2"
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
      >
        <path d="M3.5 11.5L12.5 4.5" />
        <path d="M6.5 4.5H12.5V10.5" />
      </svg>
    );
  }
  if (direction === "down") {
    return (
      <svg
        width="10"
        height="10"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth="2.2"
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
      >
        <path d="M3.5 4.5L12.5 11.5" />
        <path d="M12.5 5.5V11.5H6.5" />
      </svg>
    );
  }
  return null;
}

function PausePlayIcon({ paused }: { readonly paused: boolean }) {
  if (paused) {
    return (
      <svg width="11" height="11" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
        <path d="M4.5 2.75L13 8L4.5 13.25V2.75Z" />
      </svg>
    );
  }
  return (
    <svg
      width="11"
      height="11"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.9"
      strokeLinecap="round"
      aria-hidden="true"
    >
      <path d="M5.5 3.5V12.5M10.5 3.5V12.5" />
    </svg>
  );
}

function TickerStripItem({
  quote,
  canOpenChart,
  duplicate,
  onSelectSymbol,
}: {
  readonly quote: MarketTickerQuote;
  readonly canOpenChart: boolean;
  readonly duplicate: boolean;
  readonly onSelectSymbol?: (symbol: string) => void;
}) {
  const originHint =
    quote.origin === "room"
      ? " (mentioned in room)"
      : quote.origin === "portfolio"
        ? " (from portfolio)"
        : quote.origin === "custom"
          ? " (pinned)"
          : "";
  const titleText = `${quote.name ?? quote.symbol}${originHint}${quote.status === "stale" ? " · stale" : quote.status === "unavailable" ? " · unavailable" : ""}`;
  const canClick =
    canOpenChart &&
    Boolean(onSelectSymbol) &&
    /^[A-Z0-9][A-Z0-9.-]{0,15}$/.test(quote.symbol);

  const inner = (
    <>
      {quote.origin === "room" ? (
        <span className="tq-ticker-origin-dot" aria-hidden="true" />
      ) : null}
      <span className="tq-ticker-sym">{quote.symbol}</span>
      <span className="tq-ticker-price">{quote.price_display}</span>
      <span className={`tq-ticker-chg is-${quote.direction}`}>
        <TrendArrow direction={quote.direction} />
        <span>{quote.change_pct_display}</span>
      </span>
    </>
  );

  if (canClick) {
    return (
      <button
        type="button"
        className={`tq-ticker-item tq-ticker-item--btn${quote.status === "stale" ? " is-stale" : ""}`}
        title={titleText}
        tabIndex={duplicate ? -1 : undefined}
        onClick={() => onSelectSymbol?.(quote.symbol)}
      >
        {inner}
      </button>
    );
  }

  return (
    <span
      className={`tq-ticker-item${quote.status === "stale" ? " is-stale" : ""}`}
      title={titleText}
    >
      {inner}
    </span>
  );
}

export function MarketTickerRibbonView({
  data,
  loading,
  error,
  paused,
  hidden,
  roomAware,
  customSymbols,
  mode,
  canOpenChart,
  customizeOpen,
  inputValue,
  inputError,
  popoverId,
  onSelectSymbol,
  onTogglePaused,
  onToggleHidden,
  onToggleRoomAware,
  onToggleCustomize,
  onCloseCustomize,
  onInputChange,
  onSubmitSymbol,
  onRemoveSymbol,
  onResetSymbols,
}: MarketTickerRibbonViewProps) {
  if (hidden) {
    return (
      <div className="tq-ticker-restore-bar" data-testid="market-ticker-hidden-bar">
        <button
          type="button"
          className="tq-ticker-restore-btn"
          data-testid="ticker-restore-btn"
          onClick={onToggleHidden}
        >
          Show market tape
        </button>
      </div>
    );
  }

  const quotes = data?.quotes ?? [];
  const sourceLabel =
    data?.source_label ?? (mode === "synthetic" ? "Synthetic tape" : "Yahoo Finance · delayed");
  const updatedTime = data?.fetched_at ? `${data.fetched_at.slice(11, 16)} UTC` : "";
  const activeSymbols =
    customSymbols.length > 0 ? customSymbols : data?.default_symbols ?? [];
  const durationSec = Math.max(24, quotes.length * 4.5);

  return (
    <div
      className="tq-ticker-bar"
      role="region"
      aria-label="Market ticker tape"
      aria-live="off"
      data-testid="market-ticker-ribbon"
      data-paused={paused ? "true" : "false"}
      data-mode={data?.mode ?? mode}
    >
      <div
        className="tq-ticker-label"
        title={`${sourceLabel}${updatedTime ? ` · Updated ${updatedTime}` : ""}${error ? ` · ${error}` : ""}`}
      >
        <span
          className={`tq-ticker-status-dot${error ? " is-error" : (data?.mode ?? mode) === "live" ? " is-live" : ""}`}
          aria-hidden="true"
        />
        <span>Tape</span>
        {error && quotes.length > 0 ? (
          <span
            className="tq-ticker-stale-badge"
            data-testid="ticker-stale-badge"
            title={error}
          >
            Stale
          </span>
        ) : null}
      </div>

      <div className="tq-ticker-viewport">
        {quotes.length > 0 ? (
          <div
            className={`tq-ticker-track${paused ? " is-paused" : ""}`}
            style={{ animationDuration: `${durationSec}s` }}
          >
            <div className="tq-ticker-sequence">
              {quotes.map((quote) => (
                <span key={`p-${quote.symbol}`} className="tq-ticker-entry">
                  <TickerStripItem
                    quote={quote}
                    canOpenChart={canOpenChart}
                    duplicate={false}
                    onSelectSymbol={onSelectSymbol}
                  />
                  <span className="tq-ticker-sep" aria-hidden="true">
                    ·
                  </span>
                </span>
              ))}
            </div>
            <div className="tq-ticker-sequence tq-ticker-sequence--dup" aria-hidden="true">
              {quotes.map((quote) => (
                <span key={`d-${quote.symbol}`} className="tq-ticker-entry">
                  <TickerStripItem
                    quote={quote}
                    canOpenChart={canOpenChart}
                    duplicate
                    onSelectSymbol={onSelectSymbol}
                  />
                  <span className="tq-ticker-sep" aria-hidden="true">
                    ·
                  </span>
                </span>
              ))}
            </div>
          </div>
        ) : (
          <span className="tq-ticker-empty">
            {error ?? (loading ? "Loading market tape…" : "No tickers selected")}
          </span>
        )}
      </div>

      {error && quotes.length > 0 ? (
        <span
          className="tq-ticker-stale-mobile"
          role="status"
          aria-label={error}
          title={error}
        >
          Stale
        </span>
      ) : null}

      <div className="tq-ticker-controls">
        <button
          type="button"
          className={`tq-ticker-ctrl-btn${paused ? " is-active" : ""}`}
          data-testid="ticker-pause-btn"
          aria-pressed={paused}
          aria-label={paused ? "Resume ticker tape" : "Pause ticker tape"}
          data-tooltip={paused ? "Resume tape" : "Pause tape"}
          onClick={onTogglePaused}
        >
          <PausePlayIcon paused={paused} />
        </button>
        <button
          type="button"
          className={`tq-ticker-ctrl-btn${customizeOpen ? " is-active" : ""}`}
          data-testid="ticker-customize-btn"
          aria-expanded={customizeOpen}
          aria-controls={customizeOpen ? popoverId : undefined}
          aria-label="Customize ticker tape"
          data-tooltip="Customize tape"
          onClick={onToggleCustomize}
        >
          <SlidersIcon size={12} />
        </button>
      </div>

      {customizeOpen ? (
        <div
          id={popoverId}
          className="tq-ticker-popover"
          role="dialog"
          aria-label="Ticker tape settings"
          data-testid="ticker-customize-popover"
        >
          <div className="tq-ticker-popover-head">
            <strong>Market tape</strong>
            <button
              type="button"
              className="tq-ticker-ctrl-btn"
              aria-label="Close ticker settings"
              onClick={onCloseCustomize}
            >
              <CloseIcon size={14} />
            </button>
          </div>

          <label className="tq-ticker-toggle-row">
            <span>Include tickers mentioned in room ($TICKER)</span>
            <input
              type="checkbox"
              data-testid="ticker-room-aware-toggle"
              checked={roomAware}
              onChange={onToggleRoomAware}
            />
          </label>

          <form
            className="tq-ticker-add-form"
            onSubmit={(event) => {
              event.preventDefault();
              onSubmitSymbol();
            }}
          >
            <input
              type="text"
              value={inputValue}
              maxLength={16}
              autoCapitalize="characters"
              autoComplete="off"
              spellCheck={false}
              placeholder="Add ticker (e.g. AMD, ^TNX)"
              aria-label="Add ticker symbol"
              data-testid="ticker-add-input"
              onChange={(event) => onInputChange(event.target.value)}
            />
            <button type="submit" className="tq-button tq-button-primary" data-testid="ticker-add-btn">
              Add
            </button>
          </form>
          {inputError ? (
            <p className="tq-ticker-error" role="alert">
              {inputError}
            </p>
          ) : null}

          <div className="tq-ticker-chip-list">
            {activeSymbols.map((symbol) => (
              <span key={symbol} className="tq-ticker-chip">
                <span>{symbol}</span>
                <button
                  type="button"
                  aria-label={`Remove ${symbol}`}
                  onClick={() => onRemoveSymbol(symbol)}
                >
                  ×
                </button>
              </span>
            ))}
          </div>

          <div className="tq-ticker-popover-foot">
            <span className="tq-ticker-source-meta">
              {sourceLabel}
              {updatedTime ? ` · ${updatedTime}` : ""}
            </span>
            <div className="tq-ticker-popover-actions">
              {customSymbols.length > 0 ? (
                <button
                  type="button"
                  className="tq-button"
                  data-testid="ticker-reset-btn"
                  onClick={onResetSymbols}
                >
                  Reset
                </button>
              ) : null}
              <button
                type="button"
                className="tq-button"
                data-testid="ticker-hide-btn"
                onClick={() => {
                  onCloseCustomize();
                  onToggleHidden();
                }}
              >
                Hide tape
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}

export function MarketTickerRibbon({
  roomId,
  mode,
  canOpenChart,
  onSelectSymbol,
}: MarketTickerRibbonProps) {
  const ticker = useMarketTicker({ roomId, enabled: true });
  const popoverId = useId();
  return (
    <MarketTickerRibbonView
      data={ticker.data}
      loading={ticker.loading}
      error={ticker.error}
      paused={ticker.paused}
      hidden={ticker.hidden}
      roomAware={ticker.roomAware}
      customSymbols={ticker.customSymbols}
      mode={mode}
      canOpenChart={canOpenChart}
      customizeOpen={ticker.customizeOpen}
      inputValue={ticker.inputValue}
      inputError={ticker.inputError}
      popoverId={popoverId}
      onSelectSymbol={onSelectSymbol}
      onTogglePaused={ticker.togglePaused}
      onToggleHidden={ticker.toggleHidden}
      onToggleRoomAware={ticker.toggleRoomAware}
      onToggleCustomize={ticker.toggleCustomize}
      onCloseCustomize={ticker.closeCustomize}
      onInputChange={ticker.setInputValue}
      onSubmitSymbol={ticker.submitInputSymbol}
      onRemoveSymbol={ticker.removeSymbol}
      onResetSymbols={ticker.resetSymbols}
    />
  );
}
