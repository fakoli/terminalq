import {
  useId,
  useState,
  type DragEvent,
} from "react";
import type {
  PortfolioAssetClass,
  PortfolioPositionsResponse,
} from "../api/portfolioDesk";
import {
  usePortfolioCapsDialog,
  type PortfolioCapsDialogControls,
} from "../hooks/usePortfolioDesk";
import { CloseIcon } from "./Icons";
import { ModalFrame } from "./ModalFrame";

interface AssetClassOption {
  readonly value: PortfolioAssetClass;
  readonly label: string;
}

const ASSET_CLASS_OPTIONS: ReadonlyArray<AssetClassOption> = [
  { value: "single_name_equity", label: "Single-name equity" },
  { value: "equity_etf", label: "Equity ETF" },
  { value: "fixed_income_etf", label: "Fixed-income ETF" },
  { value: "bond", label: "Bond" },
  { value: "cash", label: "Cash" },
];

function clampPctBar(tenthsPct: number): number {
  if (!Number.isFinite(tenthsPct)) return 0;
  return Math.max(0, Math.min(100, tenthsPct / 10));
}

export function PortfolioOverviewBars({ data }: { data: PortfolioPositionsResponse }) {
  return (
    <section className="tq-portfolio-overview" aria-label="Portfolio weights, drift, and cap breaches">
      <div className="tq-portfolio-summary-strip">
        <div>
          <span className="tq-portfolio-eyebrow">Total market value</span>
          <strong className="tq-portfolio-total">{data.total_market_value_display}</strong>
        </div>
        <div>
          <span className="tq-portfolio-eyebrow">Base currency</span>
          <strong>{data.base_currency}</strong>
        </div>
        <div>
          <span className="tq-portfolio-eyebrow">Revision</span>
          <strong>{data.revision}</strong>
        </div>
        <div>
          <span className="tq-portfolio-eyebrow">Updated</span>
          <time dateTime={data.updated_at}>{data.updated_at.slice(0, 16).replace("T", " ")} UTC</time>
        </div>
      </div>

      <p className="tq-portfolio-drift-summary">{data.drift.summary_display}</p>

      {data.breaches.length > 0 && (
        <div className="tq-portfolio-breach-box" role="region" aria-label="Single-name cap breaches">
          <h3>Cap breaches</h3>
          <ul>
            {data.breaches.map((breach) => (
              <li key={breach.symbol}>
                <span>{breach.display}</span>
                <div className="tq-portfolio-bar-track" aria-hidden="true">
                  <div
                    className="tq-portfolio-bar-fill is-breach"
                    style={{ inlineSize: `${clampPctBar(breach.weight_tenths_pct)}%` }}
                  />
                  <div
                    className="tq-portfolio-bar-marker"
                    style={{ insetInlineStart: `${clampPctBar(breach.cap_tenths_pct)}%` }}
                  />
                </div>
              </li>
            ))}
          </ul>
        </div>
      )}

      <div className="tq-portfolio-drift-list" role="region" aria-label="Asset allocation drift">
        <h3>Allocation vs target</h3>
        <ul>
          {data.drift.rows.map((row) => (
            <li key={row.asset_class_group}>
              <div className="tq-portfolio-bar-label">
                <span>{row.display}</span>
              </div>
              <div className="tq-portfolio-bar-track" aria-hidden="true">
                <div
                  className="tq-portfolio-bar-fill"
                  style={{ inlineSize: `${clampPctBar(row.actual_tenths_pct)}%` }}
                />
                <div
                  className="tq-portfolio-bar-marker"
                  style={{ insetInlineStart: `${clampPctBar(row.target_tenths_pct)}%` }}
                />
              </div>
            </li>
          ))}
        </ul>
      </div>

      {data.positions.length > 0 && (
        <div className="tq-portfolio-table-wrap">
          <table className="tq-portfolio-table">
            <thead>
              <tr>
                <th scope="col">Symbol</th>
                <th scope="col">Class</th>
                <th scope="col" className="is-num">Weight</th>
                <th scope="col">Cap status</th>
              </tr>
            </thead>
            <tbody>
              {data.positions.map((pos) => (
                <tr key={pos.symbol}>
                  <td>
                    <strong>{pos.symbol}</strong>
                    <span className="tq-portfolio-subtext">{pos.name}</span>
                  </td>
                  <td>{pos.asset_class.replaceAll("_", " ")}</td>
                  <td className="is-num">{pos.weight_display}</td>
                  <td className={pos.cap_status === "over_cap" ? "tq-portfolio-cap-over" : undefined}>
                    {pos.cap_status.replaceAll("_", " ")}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <p className="tq-portfolio-disclaimer">{data.disclaimer}</p>
    </section>
  );
}

export function PortfolioCapsButton({
  compact,
  roomId,
  roomTitle,
  mode,
}: {
  compact: boolean;
  roomId: string | null;
  roomTitle: string;
  mode: "synthetic" | "live";
}) {
  const [open, setOpen] = useState(false);
  return (
    <PortfolioCapsButtonView
      compact={compact}
      open={open}
      roomId={roomId}
      roomTitle={roomTitle}
      mode={mode}
      setOpen={setOpen}
    />
  );
}

function PortfolioCapsButtonView({
  compact,
  open,
  roomId,
  roomTitle,
  mode,
  setOpen,
}: {
  compact: boolean;
  open: boolean;
  roomId: string | null;
  roomTitle: string;
  mode: "synthetic" | "live";
  setOpen: (next: boolean) => void;
}) {
  return (
    <>
      <button
        type="button"
        className="tq-market-trigger"
        data-testid="portfolio-caps-trigger"
        aria-label="Portfolio and caps"
        aria-haspopup="dialog"
        title="Portfolio & Caps (owner only)"
        onClick={() => setOpen(true)}
      >
        <svg
          width="18"
          height="18"
          viewBox="0 0 18 18"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.5"
          aria-hidden="true"
        >
          <path d="M2.5 5.5h13v9.5h-13zM6 5.5V4a1.5 1.5 0 0 1 1.5-1.5h3A1.5 1.5 0 0 1 12 4v1.5M2.5 9.5h13" />
        </svg>
        {!compact && <span>Portfolio</span>}
      </button>
      {open && (
        <PortfolioCapsDialog
          roomId={roomId}
          roomTitle={roomTitle}
          mode={mode}
          dismiss={() => setOpen(false)}
        />
      )}
    </>
  );
}

export function PortfolioCapsDialog({
  roomId,
  roomTitle,
  mode,
  dismiss,
}: {
  roomId: string | null;
  roomTitle: string;
  mode: "synthetic" | "live";
  dismiss: () => void;
}) {
  const titleId = useId();
  const controls = usePortfolioCapsDialog(roomId);
  return (
    <PortfolioCapsDialogView
      titleId={titleId}
      controls={controls}
      roomId={roomId}
      roomTitle={roomTitle}
      mode={mode}
      dismiss={dismiss}
    />
  );
}

function PortfolioCapsDialogView({
  titleId,
  controls,
  roomId,
  roomTitle,
  mode,
  dismiss,
}: {
  titleId: string;
  controls: PortfolioCapsDialogControls;
  roomId: string | null;
  roomTitle: string;
  mode: "synthetic" | "live";
  dismiss: () => void;
}) {
  const {
    desk,
    refreshBtnRef,
    baseCurrency,
    setBaseCurrency,
    capTenths,
    setCapTenths,
    equityPct,
    setEquityPct,
    fixedIncomePct,
    setFixedIncomePct,
    cashPct,
    setCashPct,
    positions,
    updateRow,
    addRow,
    removeRow,
    csvAccountLabel,
    setCsvAccountLabel,
    csvAsOf,
    setCsvAsOf,
    csvCurrency,
    setCsvCurrency,
    csvText,
    setCsvText,
    fileReadError,
    reportFileReadError,
    dragActive,
    setDragActive,
    applyCsvContent,
    submitImport,
    submitSave,
    refresh,
  } = controls;
  const toggleDisabled =
    !roomId || !desk.portfolioBinding || desk.togglingRoomGrant || Boolean(desk.bindingLoadError);
  function handleDrop(event: DragEvent<HTMLDivElement>) {
    event.preventDefault();
    setDragActive(false);
    const file = event.dataTransfer.files?.[0];
    if (file) {
      void file.text().then(applyCsvContent).catch(() => {
        reportFileReadError("Could not read the selected CSV file.");
      });
    }
  }

  return (
    <ModalFrame titleId={titleId} onDismiss={dismiss} dismissOnBackdrop>
      <section className="tq-modal tq-portfolio-modal" data-testid="portfolio-caps-dialog">
        <header className="tq-modal-header">
          <div>
            <h2 className="tq-modal-title" id={titleId}>Portfolio &amp; Caps</h2>
            <p className="tq-modal-note">Owner-private desk · {mode === "live" ? "Live store" : "Synthetic fixture"}</p>
          </div>
          <div className="tq-portfolio-header-actions">
            <button
              ref={refreshBtnRef}
              type="button"
              className="tq-button"
              disabled={desk.loading}
              onClick={refresh}
            >
              Refresh portfolio
            </button>
            <button
              type="button"
              className="tq-icon-btn"
              aria-label="Close portfolio desk"
              onClick={dismiss}
            >
              <CloseIcon size={18} />
            </button>
          </div>
        </header>

        <div className="tq-portfolio-body">
          {desk.conflictMessage && (
            <div className="tq-portfolio-alert is-conflict" role="alert" data-testid="portfolio-conflict-banner">
              <p>{desk.conflictMessage}</p>
            </div>
          )}

          {desk.error && (
            <div className="tq-portfolio-alert is-error" role="alert" data-testid="portfolio-error-banner">
              <p>{desk.error}</p>
              {desk.fieldErrors.length > 0 && (
                <ul className="tq-portfolio-field-errors">
                  {desk.fieldErrors.map((err, idx) => (
                    <li key={`${err.field}-${err.code}-${idx}`}>
                      <strong>{err.field}</strong>: {err.message}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          {desk.statusMessage && (
            <p className="tq-portfolio-status" role="status">{desk.statusMessage}</p>
          )}

          {desk.loading && !desk.data && <p role="status">Loading portfolio…</p>}

          {desk.data && <PortfolioOverviewBars data={desk.data} />}

          <section className="tq-portfolio-section" aria-label="Per-room bot read access">
            <h3>Room bot access</h3>
            <label className="tq-form-checkbox tq-portfolio-toggle">
              <input
                type="checkbox"
                data-testid="portfolio-room-bot-read-toggle"
                checked={desk.botReadAllowedForRoom}
                disabled={toggleDisabled}
                onChange={(event) => void desk.setRoomBotRead(event.target.checked)}
              />
              <span>
                Allow bots to read portfolio in <strong>{roomTitle || "this room"}</strong>
              </span>
            </label>
            <p className="tq-modal-note">
              Defaults to off for every room. Even when enabled, posting any private holding into a shared room requires separate disclosure approval.
            </p>
            {desk.bindingLoadError && (
              <p className="tq-portfolio-inline-warn" role="status">{desk.bindingLoadError}</p>
            )}
            {!desk.portfolioBinding && !desk.bindingLoadError && (
              <p className="tq-modal-note">
                Import a live portfolio CSV or connect a portfolio service in Privacy → Services before granting room bot read access.
              </p>
            )}
          </section>

          <section className="tq-portfolio-section" aria-label="Import holdings CSV">
            <h3>CSV import</h3>
            {mode !== "live" ? (
              <p className="tq-modal-note">
                CSV import commits only to the isolated live portfolio store. Switch to live mode to import brokerage CSV files.
              </p>
            ) : (
              <form
                className="tq-portfolio-csv-form"
                onSubmit={(event) => {
                  event.preventDefault();
                  void submitImport();
                }}
              >
                <div
                  className={`tq-portfolio-dropzone${dragActive ? " is-active" : ""}`}
                  data-testid="portfolio-csv-dropzone"
                  onDragOver={(event) => {
                    event.preventDefault();
                    setDragActive(true);
                  }}
                  onDragLeave={() => setDragActive(false)}
                  onDrop={handleDrop}
                >
                  <p>Drop a CSV file here, or choose a file below.</p>
                  <label className="tq-button tq-portfolio-file-label">
                    Choose CSV file
                    <input
                      type="file"
                      accept=".csv,text/csv"
                      onChange={(event) => {
                        const file = event.target.files?.[0];
                        if (file) {
                          void file.text().then(applyCsvContent).catch(() => {
                            reportFileReadError("Could not read the selected CSV file.");
                          });
                        }
                      }}
                    />
                  </label>
                </div>
                <div className="tq-portfolio-meta-grid">
                  <label className="tq-form-field">
                    <span>Account label</span>
                    <input
                      value={csvAccountLabel}
                      maxLength={120}
                      onChange={(event) => setCsvAccountLabel(event.target.value)}
                    />
                  </label>
                  <label className="tq-form-field">
                    <span>As-of date</span>
                    <input
                      value={csvAsOf}
                      placeholder="YYYY-MM-DD"
                      onChange={(event) => setCsvAsOf(event.target.value)}
                    />
                  </label>
                  <label className="tq-form-field">
                    <span>Currency</span>
                    <input
                      value={csvCurrency}
                      maxLength={3}
                      autoCapitalize="characters"
                      onChange={(event) => setCsvCurrency(event.target.value)}
                    />
                  </label>
                </div>
                {fileReadError && (
                  <p className="tq-portfolio-inline-warn" role="alert">{fileReadError}</p>
                )}
                <label className="tq-form-field">
                  <span>Holdings CSV</span>
                  <textarea
                    rows={4}
                    data-testid="portfolio-csv-textarea"
                    placeholder="symbol,asset_class,quantity,market_value,currency"
                    value={csvText}
                    onChange={(event) => {
                      setCsvText(event.target.value);
                    }}
                  />
                </label>
                <button
                  type="submit"
                  className="tq-button tq-button-primary"
                  disabled={desk.importing}
                >
                  {desk.importing ? "Importing…" : "Import CSV"}
                </button>
              </form>
            )}
            {desk.importResult && (
              <div className="tq-portfolio-status" role="status" data-testid="portfolio-import-summary">
                <p>
                  Committed <strong>{desk.importResult.account_label}</strong> as of{" "}
                  {desk.importResult.as_of}: {desk.importResult.holding_count} holdings (
                  {desk.importResult.total_market_value_display}) · Auto-granted bots:{" "}
                  {desk.importResult.auto_granted_bot_count}.
                </p>
                {desk.importResult.warnings.length > 0 && (
                  <ul className="tq-portfolio-warnings">
                    {desk.importResult.warnings.map((warning, idx) => (
                      <li key={idx}>{warning}</li>
                    ))}
                  </ul>
                )}
              </div>
            )}
          </section>

          {desk.data && (
            <section className="tq-portfolio-section" aria-label="Edit positions and cap policy">
              <h3>Positions &amp; cap policy</h3>
              <form
                className="tq-portfolio-edit-form"
                onSubmit={(event) => {
                  event.preventDefault();
                  void submitSave();
                }}
              >
                <div className="tq-portfolio-meta-grid">
                  <label className="tq-form-field">
                    <span>Base currency</span>
                    <input
                      value={baseCurrency}
                      maxLength={3}
                      autoCapitalize="characters"
                      onChange={(event) => setBaseCurrency(event.target.value)}
                    />
                  </label>
                  <label className="tq-form-field">
                    <span>Single-name cap (tenths %)</span>
                    <input
                      value={capTenths}
                      inputMode="numeric"
                      onChange={(event) => setCapTenths(event.target.value)}
                    />
                  </label>
                  <label className="tq-form-field">
                    <span>Target equity %</span>
                    <input
                      value={equityPct}
                      inputMode="decimal"
                      onChange={(event) => setEquityPct(event.target.value)}
                    />
                  </label>
                  <label className="tq-form-field">
                    <span>Target fixed income %</span>
                    <input
                      value={fixedIncomePct}
                      inputMode="decimal"
                      onChange={(event) => setFixedIncomePct(event.target.value)}
                    />
                  </label>
                  <label className="tq-form-field">
                    <span>Target cash %</span>
                    <input
                      value={cashPct}
                      inputMode="decimal"
                      onChange={(event) => setCashPct(event.target.value)}
                    />
                  </label>
                </div>

                <div className="tq-portfolio-positions-list">
                  {positions.map((row, idx) => (
                    <fieldset className="tq-portfolio-pos-row" key={idx}>
                      <legend>Position {idx + 1}</legend>
                      <div className="tq-portfolio-pos-grid">
                        <label className="tq-form-field">
                          <span>Symbol</span>
                          <input
                            value={row.symbol}
                            maxLength={16}
                            autoCapitalize="characters"
                            onChange={(event) => updateRow(idx, { symbol: event.target.value })}
                          />
                        </label>
                        <label className="tq-form-field">
                          <span>Name</span>
                          <input
                            value={row.name}
                            onChange={(event) => updateRow(idx, { name: event.target.value })}
                          />
                        </label>
                        <label className="tq-form-field">
                          <span>Asset class</span>
                          <select
                            value={row.asset_class}
                            onChange={(event) =>
                              updateRow(idx, {
                                asset_class: event.target.value as PortfolioAssetClass,
                              })
                            }
                          >
                            {ASSET_CLASS_OPTIONS.map((opt) => (
                              <option key={opt.value} value={opt.value}>{opt.label}</option>
                            ))}
                          </select>
                        </label>
                        <label className="tq-form-field">
                          <span>Shares</span>
                          <input
                            value={row.shares}
                            inputMode="decimal"
                            onChange={(event) => updateRow(idx, { shares: event.target.value })}
                          />
                        </label>
                        <label className="tq-form-field">
                          <span>Last price (cents)</span>
                          <input
                            value={row.last_price_cents}
                            inputMode="numeric"
                            onChange={(event) => updateRow(idx, { last_price_cents: event.target.value })}
                          />
                        </label>
                        <label className="tq-form-field">
                          <span>Cost basis (cents)</span>
                          <input
                            value={row.cost_basis_cents}
                            inputMode="numeric"
                            onChange={(event) => updateRow(idx, { cost_basis_cents: event.target.value })}
                          />
                        </label>
                        <label className="tq-form-field">
                          <span>Sector</span>
                          <input
                            value={row.sector}
                            onChange={(event) => updateRow(idx, { sector: event.target.value })}
                          />
                        </label>
                        <button
                          type="button"
                          className="tq-button tq-portfolio-remove-btn"
                          onClick={() => removeRow(idx)}
                        >
                          Remove position
                        </button>
                      </div>
                    </fieldset>
                  ))}
                </div>

                <div className="tq-portfolio-form-actions">
                  <button type="button" className="tq-button" onClick={addRow}>
                    Add position
                  </button>
                  <button
                    type="submit"
                    className="tq-button tq-button-primary"
                    disabled={desk.saving}
                  >
                    {desk.saving ? "Saving…" : "Save changes"}
                  </button>
                </div>
              </form>
            </section>
          )}
        </div>
      </section>
    </ModalFrame>
  );
}
