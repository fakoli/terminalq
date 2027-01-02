import { useRef, type KeyboardEvent } from "react";
import type {
  CompareRange,
  MarketCompareResponse,
  YieldCurveResponse,
  YieldCurveSnapshot,
} from "../api/visualWorkbench";
import type { ChartSnapshotRequest } from "../api/chartSnapshot";
import { useChartSnapshot, type ChartSnapshotControls } from "../hooks/useChartSnapshot";
import { useMarketCompare, type MarketCompareControls } from "../hooks/useMarketCompare";
import { usePortfolioDesk, type PortfolioDeskState } from "../hooks/usePortfolioDesk";
import { useYieldCurve, type YieldCurveControls } from "../hooks/useYieldCurve";
import { PortfolioOverviewBars } from "./PortfolioCapsDrawer";

export type VisualWorkbenchTabId =
  | "price_technicals"
  | "compare"
  | "yield_curve"
  | "book_vs_caps";

interface TabItem {
  readonly id: VisualWorkbenchTabId;
  readonly label: string;
}

const COMPARE_RANGES: ReadonlyArray<readonly [CompareRange, string]> = [
  ["1mo", "1M"],
  ["3mo", "3M"],
  ["6mo", "6M"],
  ["1y", "1Y"],
];

const SERIES_CLASSES = [
  "is-series-0",
  "is-series-1",
  "is-series-2",
  "is-series-3",
  "is-series-4",
] as const;

const SERIES_DASHES = ["", "6 3", "2 3", "10 3 2 3", "4 2"] as const;

function buildTabs(isOwner: boolean): TabItem[] {
  const base: TabItem[] = [
    { id: "price_technicals", label: "Price & Technicals" },
    { id: "compare", label: "Compare" },
    { id: "yield_curve", label: "Yield Curve & Macro" },
  ];
  if (isOwner) {
    base.push({ id: "book_vs_caps", label: "Book vs. Caps" });
  }
  return base;
}

export function VisualWorkbenchTabs({
  activeTab,
  isOwner,
  panelPrefix,
  onSelectTab,
}: {
  activeTab: VisualWorkbenchTabId;
  isOwner: boolean;
  panelPrefix: string;
  onSelectTab: (tab: VisualWorkbenchTabId) => void;
}) {
  const tabs = buildTabs(isOwner);
  const buttonRefs = useRef<Array<HTMLButtonElement | null>>([]);

  function moveFocus(nextIndex: number) {
    const wrapped = (nextIndex + tabs.length) % tabs.length;
    const nextTab = tabs[wrapped];
    if (!nextTab) return;
    onSelectTab(nextTab.id);
    buttonRefs.current[wrapped]?.focus();
  }

  function handleKeyDown(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    if (event.key === "ArrowRight") {
      event.preventDefault();
      moveFocus(index + 1);
    } else if (event.key === "ArrowLeft") {
      event.preventDefault();
      moveFocus(index - 1);
    } else if (event.key === "Home") {
      event.preventDefault();
      moveFocus(0);
    } else if (event.key === "End") {
      event.preventDefault();
      moveFocus(tabs.length - 1);
    }
  }

  return (
    <div className="tq-wb-tablist" role="tablist" aria-label="Research workbench views">
      {tabs.map((tab, index) => {
        const selected = tab.id === activeTab;
        return (
          <button
            key={tab.id}
            ref={(node) => {
              buttonRefs.current[index] = node;
            }}
            type="button"
            role="tab"
            id={`${panelPrefix}-tab-${tab.id}`}
            aria-selected={selected}
            aria-controls={selected ? `${panelPrefix}-panel-${tab.id}` : undefined}
            tabIndex={selected ? 0 : -1}
            className={`tq-wb-tab${selected ? " is-active" : ""}`}
            onClick={() => onSelectTab(tab.id)}
            onKeyDown={(event) => handleKeyDown(event, index)}
          >
            {tab.label}
          </button>
        );
      })}
    </div>
  );
}

export function PinSnapshotControl({
  roomId,
  request,
  disabled = false,
}: {
  readonly roomId: string | null;
  readonly request: Omit<ChartSnapshotRequest, "idempotency_key">;
  readonly disabled?: boolean;
}) {
  const controls = useChartSnapshot(roomId);
  return (
    <PinSnapshotBar
      roomId={roomId}
      request={request}
      disabled={disabled}
      controls={controls}
    />
  );
}

function PinSnapshotBar({
  roomId,
  request,
  disabled,
  controls,
}: {
  readonly roomId: string | null;
  readonly request: Omit<ChartSnapshotRequest, "idempotency_key">;
  readonly disabled: boolean;
  readonly controls: ChartSnapshotControls;
}) {
  return (
    <div className="tq-wb-pin-bar">
      <button
        type="button"
        className="tq-button"
        disabled={!roomId || disabled || controls.pinBusy}
        onClick={() => controls.pin(request)}
      >
        {controls.pinBusy ? "Pinning…" : "Pin to Room"}
      </button>
      {controls.pinCard && (
        <span className="tq-wb-pin-ok" role="status">
          Pinned snapshot {controls.pinCard.snapshot_id} to room.
        </span>
      )}
      {controls.pinError && (
        <span className="tq-market-error" role="alert">
          {controls.pinError}
        </span>
      )}
    </div>
  );
}

export function CompareTabContainer({
  initialSymbols,
  roomId = null,
}: {
  readonly initialSymbols: string;
  readonly roomId?: string | null;
}) {
  const controls = useMarketCompare(initialSymbols);
  return <CompareTabView controls={controls} roomId={roomId} />;
}

function CompareTabView({
  controls,
  roomId,
}: {
  controls: MarketCompareControls;
  roomId: string | null;
}) {
  return (
    <div className="tq-wb-pane">
      <form
        className="tq-wb-form"
        onSubmit={(event) => {
          event.preventDefault();
          controls.load();
        }}
      >
        <label className="tq-form-field">
          <span>Compare 2–5 tickers</span>
          <input
            value={controls.symbolsText}
            autoComplete="off"
            autoCapitalize="characters"
            spellCheck={false}
            placeholder="e.g. NVDA, AMD, SPY"
            onChange={(event) => controls.setSymbolsText(event.target.value)}
          />
        </label>
        <button type="submit" className="tq-button tq-button-primary" disabled={controls.busy}>
          Compare
        </button>
      </form>

      <div className="tq-market-tools">
        <div role="group" aria-label="Comparison period">
          {COMPARE_RANGES.map(([period, label]) => (
            <button
              key={period}
              type="button"
              aria-pressed={controls.range === period}
              disabled={controls.busy}
              onClick={() => controls.chooseRange(period)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      {controls.busy && <p role="status">Loading comparison…</p>}
      {controls.error && (
        <p className="tq-market-error" role="alert">
          {controls.error}
        </p>
      )}
      {controls.data && (
        <>
          <PinSnapshotControl
            roomId={roomId}
            request={{
              view: "compare",
              symbols: controls.data.symbols,
              range: controls.range,
            }}
          />
          <CompareChartView
            data={controls.data}
            sessionIndex={controls.sessionIndex}
            setSessionIndex={controls.setSessionIndex}
          />
        </>
      )}
    </div>
  );
}

function CompareChartView({
  data,
  sessionIndex,
  setSessionIndex,
}: {
  data: MarketCompareResponse;
  sessionIndex: number;
  setSessionIndex: (index: number) => void;
}) {
  const sessions = data.aligned_sessions;
  const safeIndex = Math.min(Math.max(0, sessionIndex), Math.max(0, sessions.length - 1));
  const selectedDate = sessions[safeIndex] ?? "";

  const allValues: number[] = [];
  for (const s of data.series) {
    for (const p of s.points) {
      allValues.push(p.normalized_index);
    }
  }
  const minVal = allValues.length > 0 ? Math.min(...allValues) : 95;
  const maxVal = allValues.length > 0 ? Math.max(...allValues) : 105;
  const span = Math.max(0.01, maxVal - minVal);
  const padL = 16;
  const padR = 16;
  const padT = 16;
  const padB = 24;
  const w = 640;
  const h = 220;
  const plotW = w - padL - padR;
  const plotH = h - padT - padB;
  const denomX = Math.max(1, sessions.length - 1);
  const toX = (i: number) => padL + (i / denomX) * plotW;
  const toY = (v: number) => padT + ((maxVal - v) / span) * plotH;
  const baseLineY = toY(100);

  const readoutText = data.series
    .map((s) => {
      const pt = s.points.find((p) => p.date === selectedDate);
      return pt ? `${s.symbol} ${pt.normalized_index.toFixed(2)} (close ${pt.close})` : `${s.symbol} unavailable`;
    })
    .join(", ");

  return (
    <div className="tq-wb-results">
      <div className="tq-wb-meta-row">
        <span className="tq-wb-badge">Base {data.base_index}</span>
        <span className="tq-wb-badge">{data.currency}</span>
        <span>{sessions.length} intersecting sessions</span>
        <span className="tq-wb-badge">
          Omitted sessions: {data.omitted_sessions_count}
        </span>
      </div>

      <div className="tq-wb-legend" aria-label="Series legend">
        {data.series.map((s, idx) => (
          <span key={s.symbol} className={`tq-wb-legend-item ${SERIES_CLASSES[idx % SERIES_CLASSES.length]}`}>
            <span className="tq-wb-swatch" aria-hidden="true" />
            <strong>{s.symbol}</strong> {s.return_display}
          </span>
        ))}
      </div>

      {sessions.length > 0 && (
        <figure className="tq-wb-figure">
          <figcaption className="tq-wb-caption">
            <span>{selectedDate}</span>
            <span>{readoutText}</span>
          </figcaption>
          <svg
            className="tq-wb-svg"
            viewBox={`0 0 ${w} ${h}`}
            role="img"
            aria-label={`Normalized base-100 comparison for ${data.symbols.join(", ")}`}
          >
            {baseLineY >= padT && baseLineY <= h - padB && (
              <line className="tq-wb-baseline" x1={padL} x2={w - padR} y1={baseLineY} y2={baseLineY} />
            )}
            <line
              className="tq-price-cursor"
              x1={toX(safeIndex)}
              x2={toX(safeIndex)}
              y1={padT}
              y2={h - padB}
            />
            {data.series.map((s, idx) => {
              const pts = s.points
                .map((p) => {
                  const pos = sessions.indexOf(p.date);
                  if (pos < 0) return null;
                  return `${toX(pos).toFixed(1)},${toY(p.normalized_index).toFixed(1)}`;
                })
                .filter((pair): pair is string => pair !== null)
                .join(" ");
              if (!pts) return null;
              return (
                <polyline
                  key={s.symbol}
                  className={`tq-wb-line ${SERIES_CLASSES[idx % SERIES_CLASSES.length]}`}
                  strokeDasharray={SERIES_DASHES[idx % SERIES_DASHES.length] || undefined}
                  points={pts}
                />
              );
            })}
          </svg>
          <input
            type="range"
            className="tq-wb-scrubber"
            aria-label="Comparison session"
            aria-valuetext={`${selectedDate}. ${readoutText}`}
            min={0}
            max={sessions.length - 1}
            value={safeIndex}
            onChange={(event) => setSessionIndex(event.currentTarget.valueAsNumber)}
          />
        </figure>
      )}

      <div className="tq-portfolio-table-wrap">
        <table className="tq-portfolio-table">
          <thead>
            <tr>
              <th scope="col">Symbol</th>
              <th scope="col" className="is-num">Volatility</th>
              <th scope="col" className="is-num">Max drawdown</th>
              <th scope="col" className="is-num">Sharpe</th>
              <th scope="col" className="is-num">Sortino</th>
              <th scope="col" className="is-num">Beta</th>
              <th scope="col">Status</th>
            </tr>
          </thead>
          <tbody>
            {data.risk_summary.metrics.map((m) => (
              <tr key={m.symbol}>
                <td><strong>{m.symbol}</strong></td>
                <td className="is-num">{m.annualized_volatility_display ?? "—"}</td>
                <td className="is-num">{m.max_drawdown_display ?? "—"}</td>
                <td className="is-num">{m.sharpe_ratio === null || m.sharpe_ratio === undefined ? "—" : m.sharpe_ratio}</td>
                <td className="is-num">{m.sortino_ratio === null || m.sortino_ratio === undefined ? "—" : m.sortino_ratio}</td>
                <td className="is-num">{m.beta_vs_benchmark === null || m.beta_vs_benchmark === undefined ? "—" : m.beta_vs_benchmark}</td>
                <td>{m.status}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {data.risk_summary.correlation_matrix.length > 0 && (
        <details className="tq-wb-details">
          <summary>Pairwise correlation matrix</summary>
          <div className="tq-portfolio-table-wrap">
            <table className="tq-portfolio-table">
              <thead>
                <tr>
                  <th scope="col">Pair</th>
                  <th scope="col" className="is-num">Correlation</th>
                  <th scope="col">Status</th>
                </tr>
              </thead>
              <tbody>
                {data.risk_summary.correlation_matrix.map((cell) => (
                  <tr key={`${cell.row_symbol}-${cell.col_symbol}`}>
                    <td>{cell.row_symbol} / {cell.col_symbol}</td>
                    <td className="is-num">{cell.correlation_display ?? "—"}</td>
                    <td>{cell.status}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </details>
      )}

      <details className="tq-wb-details">
        <summary>Comparison data table</summary>
        <div className="tq-portfolio-table-wrap">
          <table className="tq-portfolio-table">
            <thead>
              <tr>
                <th scope="col">Date</th>
                {data.series.map((s) => (
                  <th key={s.symbol} scope="col" className="is-num">{s.symbol}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {sessions.map((date) => (
                <tr key={date}>
                  <td>{date}</td>
                  {data.series.map((s) => {
                    const pt = s.points.find((p) => p.date === date);
                    return (
                      <td key={s.symbol} className="is-num">
                        {pt ? `${pt.normalized_index} (${pt.close})` : "—"}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>

      <p className="tq-market-note">
        Formula: <code>{data.formula_id}</code> · {data.price_return_disclaimer}
      </p>
      {data.source_attributions.map((attr, i) => (
        <p className="tq-market-note" key={`${attr.provider_id}-${i}`}>
          {attr.attribution_text} · Observed{" "}
          <time dateTime={attr.observed_at}>{attr.observed_at.slice(0, 16).replace("T", " ")} UTC</time>
        </p>
      ))}
    </div>
  );
}

export function YieldCurveTabContainer({
  initialAsOf,
  roomId = null,
}: {
  readonly initialAsOf: string;
  readonly roomId?: string | null;
}) {
  const controls = useYieldCurve(initialAsOf);
  return <YieldCurveTabView controls={controls} roomId={roomId} />;
}

function YieldCurveTabView({
  controls,
  roomId,
}: {
  controls: YieldCurveControls;
  roomId: string | null;
}) {
  return (
    <div className="tq-wb-pane">
      <form
        className="tq-wb-form"
        onSubmit={(event) => {
          event.preventDefault();
          controls.load();
        }}
      >
        <label className="tq-form-field">
          <span>As-of date (optional)</span>
          <input
            value={controls.asOf}
            placeholder="YYYY-MM-DD"
            onChange={(event) => controls.setAsOf(event.target.value)}
          />
        </label>
        <button type="submit" className="tq-button tq-button-primary" disabled={controls.busy}>
          Load curve
        </button>
      </form>

      {controls.busy && <p role="status">Loading yield curve…</p>}
      {controls.error && (
        <p className="tq-market-error" role="alert">
          {controls.error}
        </p>
      )}
      {controls.data && (
        <>
          <PinSnapshotControl
            roomId={roomId}
            request={{
              view: "yield_curve",
              ...(controls.data.nominal_today.as_of_date
                ? { as_of: controls.data.nominal_today.as_of_date }
                : {}),
            }}
          />
          <YieldCurvePlotView
            data={controls.data}
            tenorIndex={controls.tenorIndex}
            setTenorIndex={controls.setTenorIndex}
          />
        </>
      )}
    </div>
  );
}

function YieldCurvePlotView({
  data,
  tenorIndex,
  setTenorIndex,
}: {
  data: YieldCurveResponse;
  tenorIndex: number;
  setTenorIndex: (index: number) => void;
}) {
  const curves: ReadonlyArray<{ snapshot: YieldCurveSnapshot; cls: string; dash?: string }> = [
    { snapshot: data.nominal_today, cls: "is-series-0" },
    { snapshot: data.nominal_1m_ago, cls: "is-series-1", dash: "6 3" },
    { snapshot: data.nominal_1y_ago, cls: "is-series-2", dash: "2 3" },
    { snapshot: data.tips_real, cls: "is-series-3", dash: "10 3 2 3" },
  ];

  const allMonths: number[] = [];
  const allYields: number[] = [];
  for (const c of curves) {
    for (const t of c.snapshot.tenors) {
      allMonths.push(t.maturity_months);
      if (t.yield_pct !== null) allYields.push(t.yield_pct);
    }
  }
  const uniqueMonths = Array.from(new Set(allMonths)).sort((a, b) => a - b);
  const minM = uniqueMonths[0] ?? 12;
  const maxM = uniqueMonths[uniqueMonths.length - 1] ?? 120;
  const spanM = Math.max(1, maxM - minM);
  const minY = allYields.length > 0 ? Math.min(...allYields) : 0;
  const maxY = allYields.length > 0 ? Math.max(...allYields) : 5;
  const spanY = Math.max(0.1, maxY - minY);
  const padL = 20;
  const padR = 20;
  const padT = 16;
  const padB = 24;
  const w = 640;
  const h = 220;
  const toX = (m: number) => padL + ((m - minM) / spanM) * (w - padL - padR);
  const toY = (y: number) => padT + ((maxY - y) / spanY) * (h - padT - padB);

  const safeIdx = Math.min(Math.max(0, tenorIndex), Math.max(0, data.breakeven_inflation.length - 1));
  const activeTenor = data.breakeven_inflation[safeIdx];

  return (
    <div className="tq-wb-results">
      <div className="tq-wb-legend" aria-label="Yield curve legend">
        {curves.map((c) => (
          <span key={c.snapshot.label} className={`tq-wb-legend-item ${c.cls}`}>
            <span className="tq-wb-swatch" aria-hidden="true" />
            <strong>{c.snapshot.label}</strong>{" "}
            <span>{c.snapshot.as_of_date ?? "Unavailable"}</span>
          </span>
        ))}
      </div>

      <figure className="tq-wb-figure">
        {activeTenor && (
          <figcaption className="tq-wb-caption">
            <strong>{activeTenor.tenor_label}</strong>
            <span>
              Nominal: {activeTenor.nominal_pct === null ? "Unavailable" : `${activeTenor.nominal_pct}%`} ·{" "}
              TIPS: {activeTenor.tips_real_pct === null ? "Unavailable" : `${activeTenor.tips_real_pct}%`} ·{" "}
              Breakeven: {activeTenor.breakeven_display}
            </span>
          </figcaption>
        )}
        <svg
          className="tq-wb-svg"
          viewBox={`0 0 ${w} ${h}`}
          role="img"
          aria-label="Treasury nominal, 1-month, 1-year, and TIPS real yield curves"
        >
          {curves.map((c) => {
            const pts = c.snapshot.tenors
              .filter((t) => t.yield_pct !== null)
              .map((t) => `${toX(t.maturity_months).toFixed(1)},${toY(t.yield_pct!).toFixed(1)}`)
              .join(" ");
            if (!pts) return null;
            return (
              <polyline
                key={c.snapshot.label}
                className={`tq-wb-line ${c.cls}`}
                strokeDasharray={c.dash}
                points={pts}
              />
            );
          })}
          {activeTenor && (
            <line
              className="tq-price-cursor"
              x1={toX(activeTenor.maturity_months)}
              x2={toX(activeTenor.maturity_months)}
              y1={padT}
              y2={h - padB}
            />
          )}
        </svg>
        {data.breakeven_inflation.length > 0 && (
          <input
            type="range"
            className="tq-wb-scrubber"
            aria-label="Yield curve tenor"
            aria-valuetext={
              activeTenor
                ? `${activeTenor.tenor_label}: breakeven ${activeTenor.breakeven_display}`
                : ""
            }
            min={0}
            max={data.breakeven_inflation.length - 1}
            value={safeIdx}
            onChange={(event) => setTenorIndex(event.currentTarget.valueAsNumber)}
          />
        )}
      </figure>

      <div className="tq-portfolio-table-wrap">
        <table className="tq-portfolio-table">
          <thead>
            <tr>
              <th scope="col">Tenor</th>
              <th scope="col" className="is-num">Nominal</th>
              <th scope="col" className="is-num">TIPS Real</th>
              <th scope="col" className="is-num">Breakeven</th>
              <th scope="col">Status</th>
            </tr>
          </thead>
          <tbody>
            {data.breakeven_inflation.map((row) => (
              <tr key={row.tenor_label}>
                <td><strong>{row.tenor_label}</strong></td>
                <td className="is-num">{row.nominal_pct === null ? "Unavailable" : `${row.nominal_pct}%`}</td>
                <td className="is-num">{row.tips_real_pct === null ? "Unavailable" : `${row.tips_real_pct}%`}</td>
                <td className="is-num">{row.breakeven_display}</td>
                <td>{row.status}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {data.recent_macro_prints.length > 0 && (
        <section className="tq-wb-macro-list" aria-label="Recent macro prints">
          <h3>Recent macro prints</h3>
          <ul>
            {data.recent_macro_prints.map((item) => (
              <li key={`${item.series_id}-${item.period_label}`}>
                <div>
                  <strong>{item.label}</strong> ({item.period_label})
                  <span className="tq-portfolio-subtext">{item.source_name}</span>
                </div>
                <div className="is-num">
                  <strong>{item.value_display}</strong>
                  {item.delta_display && <span className="tq-portfolio-subtext">{item.delta_display}</span>}
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}

      <details className="tq-wb-details">
        <summary>Yield curve data table</summary>
        <div className="tq-portfolio-table-wrap">
          <table className="tq-portfolio-table">
            <thead>
              <tr>
                <th scope="col">Curve</th>
                <th scope="col">As of</th>
                <th scope="col">Tenors</th>
              </tr>
            </thead>
            <tbody>
              {curves.map((c) => (
                <tr key={c.snapshot.label}>
                  <td><strong>{c.snapshot.label}</strong></td>
                  <td>{c.snapshot.as_of_date ?? "Unavailable"}</td>
                  <td>
                    {c.snapshot.tenors.map((t) => `${t.tenor_label}: ${t.yield_display}`).join(" · ") || "Unavailable"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>

      <p className="tq-market-note">
        Formula: <code>{data.formula_id}</code> · As of{" "}
        <time dateTime={data.as_of}>{data.as_of.slice(0, 16).replace("T", " ")} UTC</time>
      </p>
      {data.source_attributions.map((attr, i) => (
        <p className="tq-market-note" key={`${attr.provider_id}-${i}`}>
          {attr.attribution_text}
        </p>
      ))}
    </div>
  );
}

export function BookVsCapsTabContainer({ roomId }: { roomId: string | null }) {
  const desk = usePortfolioDesk(roomId);
  return <BookVsCapsTabView desk={desk} roomId={roomId} />;
}

function BookVsCapsTabView({
  desk,
  roomId,
}: {
  desk: PortfolioDeskState;
  roomId: string | null;
}) {
  if (desk.loading && !desk.data) {
    return <p role="status">Loading portfolio…</p>;
  }
  if (desk.error) {
    return (
      <p className="tq-market-error" role="alert">
        {desk.error}
      </p>
    );
  }
  if (!desk.data) {
    return <p className="tq-modal-note">No portfolio holdings loaded yet.</p>;
  }
  return (
    <div className="tq-wb-pane">
      <PinSnapshotControl roomId={roomId} request={{ view: "book_vs_caps" }} />
      <PortfolioOverviewBars data={desk.data} />
    </div>
  );
}
