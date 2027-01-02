import { useEffect, useId, useRef, useState, type PointerEvent } from "react";
import type { MarketHistory } from "../api/marketHistory";
import { useMarketHistory, type MarketHistoryControls } from "../hooks/useMarketHistory";
import { CloseIcon } from "./Icons";
import { ModalFrame } from "./ModalFrame";
import {
  BookVsCapsTabContainer,
  CompareTabContainer,
  PinSnapshotControl,
  VisualWorkbenchTabs,
  YieldCurveTabContainer,
  type VisualWorkbenchTabId,
} from "./VisualWorkbench";

const periods = [["1mo", "1M"], ["3mo", "3M"], ["6mo", "6M"], ["1y", "1Y"]] as const;
const movement = { up: "Higher", down: "Lower", flat: "Unchanged" };
const prices = ["open", "high", "low", "close", "volume"] as const;

export interface MarketChartExternalRequest {
  readonly symbol: string;
  readonly nonce: number;
}

export function MarketChartButton({
  compact,
  externalRequest,
  roomId = null,
  isOwner = true,
}: {
  compact: boolean;
  externalRequest?: MarketChartExternalRequest | null;
  roomId?: string | null;
  isOwner?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [selectedSymbol, setSelectedSymbol] = useState<string | null>(null);
  const lastNonceRef = useRef<number | null>(null);

  useEffect(() => {
    if (externalRequest && externalRequest.nonce !== lastNonceRef.current) {
      lastNonceRef.current = externalRequest.nonce;
      setSelectedSymbol(externalRequest.symbol);
      setOpen(true);
    }
  }, [externalRequest]);

  return (
    <MarketChartView
      compact={compact}
      open={open}
      initialSymbol={selectedSymbol}
      roomId={roomId}
      isOwner={isOwner}
      setOpen={(next) => {
        setOpen(next);
        if (!next) setSelectedSymbol(null);
      }}
    />
  );
}

function MarketChartView({
  compact,
  open,
  initialSymbol,
  roomId,
  isOwner,
  setOpen,
}: {
  compact: boolean;
  open: boolean;
  initialSymbol?: string | null;
  roomId: string | null;
  isOwner: boolean;
  setOpen: (open: boolean) => void;
}) {
  return (
    <>
      <button
        type="button"
        className="tq-market-trigger"
        aria-label="Market chart"
        aria-haspopup="dialog"
        title="Market chart"
        onClick={() => setOpen(true)}
      >
        <svg width="18" height="18" viewBox="0 0 18 18" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
          <path d="M3 6v3m0 5v2M9 2v2m0 6v3m6-9v3m0 5v3M1.5 9h3v5h-3zM7.5 4h3v6h-3zM13.5 7h3v5h-3z" />
        </svg>
        {!compact && <span>Chart</span>}
      </button>
      {open && (
        <MarketDialog
          key={initialSymbol ?? "manual"}
          initialSymbol={initialSymbol}
          roomId={roomId}
          isOwner={isOwner}
          dismiss={() => setOpen(false)}
        />
      )}
    </>
  );
}

function MarketDialog({
  initialSymbol,
  roomId,
  isOwner,
  dismiss,
}: {
  initialSymbol?: string | null;
  roomId: string | null;
  isOwner: boolean;
  dismiss: () => void;
}) {
  const titleId = useId();
  const panelPrefix = useId();
  const [activeTab, setActiveTab] = useState<VisualWorkbenchTabId>("price_technicals");
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    field.current?.focus();
  }, []);
  const chart = useMarketHistory(initialSymbol);
  return (
    <MarketDialogView
      titleId={titleId}
      panelPrefix={panelPrefix}
      activeTab={activeTab}
      setActiveTab={setActiveTab}
      roomId={roomId}
      isOwner={isOwner}
      field={field}
      chart={chart}
      dismiss={dismiss}
    />
  );
}

function MarketDialogView({
  titleId,
  panelPrefix,
  activeTab,
  setActiveTab,
  roomId,
  isOwner,
  field,
  chart,
  dismiss,
}: {
  titleId: string;
  panelPrefix: string;
  activeTab: VisualWorkbenchTabId;
  setActiveTab: (tab: VisualWorkbenchTabId) => void;
  roomId: string | null;
  isOwner: boolean;
  field: { current: HTMLInputElement | null };
  chart: MarketHistoryControls;
  dismiss: () => void;
}) {
  const { ticker, range, candles, busy, error, history } = chart;
  const effectiveTab: VisualWorkbenchTabId =
    !isOwner && activeTab === "book_vs_caps" ? "price_technicals" : activeTab;
  return (
    <ModalFrame titleId={titleId} onDismiss={dismiss} dismissOnBackdrop>
      <section className="tq-modal tq-market tq-workbench" data-testid="visual-workbench-dialog">
        <header className="tq-modal-header">
          <h2 className="tq-modal-title" id={titleId}>Market chart</h2>
          <button type="button" className="tq-icon-btn" aria-label="Close chart" onClick={dismiss}>
            <CloseIcon size={18} />
          </button>
        </header>
        <VisualWorkbenchTabs
          activeTab={effectiveTab}
          isOwner={isOwner}
          panelPrefix={panelPrefix}
          onSelectTab={setActiveTab}
        />
        <div className="tq-market-body">
          {effectiveTab === "price_technicals" && (
            <div
              role="tabpanel"
              id={`${panelPrefix}-panel-price_technicals`}
              aria-labelledby={`${panelPrefix}-tab-price_technicals`}
              tabIndex={0}
            >
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  chart.load();
                }}
              >
                <label className="tq-form-field">
                  <span>Stock or ETF ticker</span>
                  <input
                    ref={field}
                    value={ticker}
                    autoComplete="off"
                    autoCapitalize="characters"
                    spellCheck={false}
                    placeholder="e.g. MSFT"
                    maxLength={16}
                    onChange={(event) => chart.setTicker(event.target.value)}
                  />
                </label>
                <button className="tq-button tq-button-primary" type="submit" aria-disabled={busy}>
                  View chart
                </button>
              </form>
              <p className="tq-market-note">
                Yahoo Finance receives the ticker and period. This chart stays private to you.
              </p>
              <div className="tq-market-tools">
                <div role="group" aria-label="Chart period">
                  {periods.map(([period, label]) => (
                    <button
                      type="button"
                      key={period}
                      aria-disabled={busy}
                      aria-pressed={range === period}
                      onClick={() => chart.choosePeriod(period)}
                    >
                      {label}
                    </button>
                  ))}
                </div>
                <div role="group" aria-label="Chart style">
                  <button type="button" aria-pressed={candles} onClick={() => chart.setCandles(true)}>
                    Candles
                  </button>
                  <button type="button" aria-pressed={!candles} onClick={() => chart.setCandles(false)}>
                    Line
                  </button>
                </div>
              </div>
              {busy && <p role="status">Loading daily prices…</p>}
              {error && <p className="tq-market-error" role="alert">{error}</p>}
              {history && (
                <>
                  <PinSnapshotControl
                    roomId={roomId}
                    request={{
                      view: "price_technicals",
                      symbols: [history.symbol],
                      range: chart.range,
                    }}
                  />
                  <DailyChart history={history} candles={candles} index={chart.index} setIndex={chart.setIndex} />
                </>
              )}
            </div>
          )}

          {effectiveTab === "compare" && (
            <div
              role="tabpanel"
              id={`${panelPrefix}-panel-compare`}
              aria-labelledby={`${panelPrefix}-tab-compare`}
              tabIndex={0}
            >
              <CompareTabContainer initialSymbols="NVDA,AMD" roomId={roomId} />
            </div>
          )}

          {effectiveTab === "yield_curve" && (
            <div
              role="tabpanel"
              id={`${panelPrefix}-panel-yield_curve`}
              aria-labelledby={`${panelPrefix}-tab-yield_curve`}
              tabIndex={0}
            >
              <YieldCurveTabContainer initialAsOf="" roomId={roomId} />
            </div>
          )}

          {isOwner && effectiveTab === "book_vs_caps" && (
            <div
              role="tabpanel"
              id={`${panelPrefix}-panel-book_vs_caps`}
              aria-labelledby={`${panelPrefix}-tab-book_vs_caps`}
              tabIndex={0}
            >
              <BookVsCapsTabContainer roomId={roomId} />
            </div>
          )}
        </div>
      </section>
    </ModalFrame>
  );
}

// Only project the server's drawing coordinates onto the SVG. Prices, dates,
// trading direction, volume heights and axis labels arrive ready for display.
function DailyChart({ history, candles, index, setIndex }: {
  history: MarketHistory;
  candles: boolean;
  index: number;
  setIndex: (index: number) => void;
}) {
  const { bars, currency, scale, symbol } = history;
  const day = bars[index];
  const first = bars[0];
  const last = bars[bars.length - 1];
  const slots = last.slot - first.slot + 1;
  const x = (slot: number) => slot - first.slot + 0.5;
  const path = candles ? "" : bars.map((bar, i) =>
    `${i && bar.slot === bars[i - 1].slot + 1 ? "L" : "M"}${x(bar.slot)} ${bar.close_y}`).join(" ");
  function pointToSession(event: PointerEvent<SVGSVGElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    const slot = Math.floor((event.clientX - rect.left) * slots / rect.width) + first.slot;
    const next = bars.findIndex(bar => bar.slot === slot);
    if (next >= 0) setIndex(next);
  }
  const reading = `${day.date}. ${movement[day.direction]} against open. ${currency}. ${prices.map(field =>
    `${field} ${day[field]}`).join(", ")}`;
  return (
    <figure className="tq-market-series">
      <figcaption>
        <strong>{symbol} <span>{currency}</span></strong>
        <span>{day.date} · {movement[day.direction]} vs open</span>
      </figcaption>
      <dl>{prices.map(field => <div key={field}><dt>{field}</dt><dd>{day[field]}</dd></div>)}</dl>
      <div className="tq-chart-grid">
        <svg className="tq-price-plot" role="img" aria-label={`${symbol} daily ${candles ? "candles" : "closing prices"} and volume. ${first.date} to ${last.date}.`}
          viewBox={`0 -350 ${slots} 13000`} preserveAspectRatio="none"
          onPointerMove={pointToSession} onPointerDown={pointToSession}>
          {[0, 5000, 10000, 12500].map(y =>
            <line className="tq-price-gridline" key={y} x2={slots} y1={y} y2={y} />)}
          <line className="tq-price-cursor" x1={x(day.slot)} x2={x(day.slot)} y2={12500} />
          {bars.map((bar, i) => (
            <g key={bar.date} data-direction={bar.direction} transform={`translate(${x(bar.slot)} 0)`}>
              <rect className="tq-volume" x={-0.32} width={0.64} y={12500 - bar.volume_height / 5} height={bar.volume_height / 5} />
              {candles && <>
                <line y1={bar.high_y} y2={bar.low_y} />
                <rect className="tq-candle" x={-0.32} width={0.64} y={Math.min(bar.open_y, bar.close_y)}
                  height={Math.max(1, Math.abs(bar.open_y - bar.close_y))} />
              </>}
              {!candles && (index === i || ((!i || bars[i - 1].slot !== bar.slot - 1)
                && bars[i + 1]?.slot !== bar.slot + 1)) &&
                <line className="tq-price-point" y1={bar.close_y} y2={bar.close_y} />}
            </g>
          ))}
          {!candles && <path className="tq-price-line" d={path} />}
        </svg>
        <div className="tq-chart-scale">{scale.map((price, i) => <span key={i}>{price}</span>)}<span>Vol.</span></div>
      </div>
      <div className="tq-chart-dates"><span>{first.date}</span><span>{last.date}</span></div>
      <input type="range" aria-label="Trading session" aria-valuetext={reading} min={0} max={bars.length - 1}
        value={index} onChange={event => setIndex(event.currentTarget.valueAsNumber)} />
      <p className="tq-market-guide">
        {candles ? "Hollow candles rose, solid candles fell. The wicks show each day’s high and low."
          : "The line follows each day’s closing price."} Bars below show volume.
      </p>
      <p className="tq-market-note">{history.source} · Retrieved <time dateTime={history.fetched_at}>{history.fetched_at.slice(0, 16).replace("T", " ")} UTC</time>.
        {" "}{history.note}</p>
    </figure>
  );
}
