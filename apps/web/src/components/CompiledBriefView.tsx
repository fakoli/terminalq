import "../nightwire/print.css";

export type CompiledBriefViewRedactionMode =
  | "owner_private_excluded"
  | "approved_disclosure_included"
  | "owner_room_unredacted";

export interface CompiledBriefViewKeyNumber {
  readonly metric: string;
  readonly value_display: string;
  readonly as_of?: string | null;
  readonly source_label: string;
  readonly citation_id?: string | null;
}

export interface CompiledBriefViewCitation {
  readonly citation_id: string;
  readonly title: string;
  readonly source_label: string;
  readonly provider_id?: string | null;
  readonly locator?: string | null;
  readonly source_url?: string | null;
  readonly license_class: string;
  readonly redistribution_allowed: boolean;
  readonly observed_at?: string | null;
}

export interface CompiledBriefViewArtifact {
  readonly brief_id: string;
  readonly room_id: string;
  readonly version: number;
  readonly supersedes_brief_id: string | null;
  readonly title: string;
  readonly subject_tickers: readonly string[];
  readonly compiled_by_principal_id: string;
  readonly room_visibility: "owner_private" | "shared";
  readonly redaction_mode: CompiledBriefViewRedactionMode;
  readonly verdict: string;
  readonly stance_label: string | null;
  readonly bull_case: readonly string[];
  readonly dissent_bear_case: readonly string[];
  readonly key_numbers: readonly CompiledBriefViewKeyNumber[];
  readonly cited_sources: readonly CompiledBriefViewCitation[];
  readonly open_risks: readonly string[];
  readonly disclaimers: readonly string[];
  readonly source_watermark_seq: number;
  readonly markdown_url: string;
  readonly compiled_at: string;
}

export interface CompiledBriefViewProps {
  readonly briefs: readonly CompiledBriefViewArtifact[];
  readonly selectedBriefId: string | null;
  readonly loading: boolean;
  readonly compiling: boolean;
  readonly downloading: boolean;
  readonly canCompile: boolean;
  readonly error: string | null;
  readonly onSelectBrief?: (briefId: string) => void;
  readonly onCompile?: () => void;
  readonly onDownloadMarkdown?: (brief: CompiledBriefViewArtifact) => void;
  readonly onPrint?: () => void;
  readonly onClose?: () => void;
  readonly locale?: string;
}

function redactionPolicyLabel(mode: CompiledBriefViewRedactionMode): string {
  switch (mode) {
    case "owner_private_excluded":
      return "Shared room — owner-private data excluded";
    case "approved_disclosure_included":
      return "Shared room — approved disclosures included";
    case "owner_room_unredacted":
      return "Owner-private room — unredacted";
  }
}

function formatBriefTimestamp(iso: string, locale?: string): string {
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

export function CompiledBriefView({
  briefs,
  selectedBriefId,
  loading,
  compiling,
  downloading,
  canCompile,
  error,
  onSelectBrief,
  onCompile,
  onDownloadMarkdown,
  onPrint,
  onClose,
  locale,
}: CompiledBriefViewProps) {
  const activeBrief =
    (selectedBriefId
      ? briefs.find((item) => item.brief_id === selectedBriefId)
      : undefined) ??
    briefs[0] ??
    null;

  return (
    <div
      className="tq-compiled-brief-dialog"
      role="region"
      aria-label="Compiled investment brief"
      data-testid="compiled-brief-view"
    >
      <div className="tq-compiled-brief-toolbar tq-print-hidden">
        <div className="tq-compiled-brief-toolbar-group">
          <h2 className="tq-compiled-brief-heading">Compiled briefs</h2>
          {briefs.length > 0 && (
            <label>
              <span className="sr-only">Brief version</span>
              <select
                className="tq-compiled-brief-select"
                aria-label="Brief version"
                value={activeBrief?.brief_id ?? ""}
                onChange={(event) => onSelectBrief?.(event.target.value)}
              >
                {briefs.map((item) => (
                  <option key={item.brief_id} value={item.brief_id}>
                    v{item.version} — {item.title}
                  </option>
                ))}
              </select>
            </label>
          )}
        </div>

        <div className="tq-compiled-brief-toolbar-group">
          <button
            type="button"
            className="tq-compiled-brief-btn-primary"
            disabled={!canCompile || compiling}
            onClick={() => onCompile?.()}
          >
            {compiling ? "Compiling…" : "Compile brief"}
          </button>
          <button
            type="button"
            className="tq-compiled-brief-btn-secondary"
            disabled={!activeBrief || downloading}
            onClick={() => {
              if (activeBrief) {
                onDownloadMarkdown?.(activeBrief);
              }
            }}
          >
            {downloading ? "Exporting…" : "Export Markdown"}
          </button>
          <button
            type="button"
            className="tq-compiled-brief-btn-secondary"
            disabled={!activeBrief}
            onClick={() => onPrint?.()}
          >
            Print / Export PDF
          </button>
          {onClose && (
            <button
              type="button"
              className="tq-compiled-brief-btn-secondary"
              onClick={onClose}
            >
              Close
            </button>
          )}
        </div>
      </div>

      <div className="tq-compiled-brief-scroll">
        {error && (
          <div className="tq-compiled-brief-error tq-print-hidden" role="alert">
            {error}
          </div>
        )}

        {loading && !activeBrief ? (
          <p className="tq-compiled-brief-empty" aria-live="polite">
            Loading compiled briefs…
          </p>
        ) : !activeBrief ? (
          <div className="tq-compiled-brief-empty">
            <p>
              No compiled brief exists for this room yet. Compile a versioned brief from
              room-visible evidence to export offline Markdown or print to PDF.
            </p>
            {!canCompile && (
              <p>Read-only viewers can read and export existing briefs but cannot compile new versions.</p>
            )}
          </div>
        ) : (
          <article className="tq-compiled-brief-sheet" data-testid="compiled-brief-sheet">
            <header className="tq-compiled-brief-masthead">
              <h1 className="tq-compiled-brief-title">{activeBrief.title}</h1>
              <div className="tq-compiled-brief-meta">
                <span className="tq-compiled-brief-badge">Version {activeBrief.version}</span>
                {activeBrief.stance_label && (
                  <span className="tq-compiled-brief-badge tq-compiled-brief-badge-stance">
                    {activeBrief.stance_label}
                  </span>
                )}
                <span className="tq-compiled-brief-badge">
                  {redactionPolicyLabel(activeBrief.redaction_mode)}
                </span>
                {activeBrief.subject_tickers.length > 0 && (
                  <span>Tickers: {activeBrief.subject_tickers.join(", ")}</span>
                )}
                <span>Compiled: {formatBriefTimestamp(activeBrief.compiled_at, locale)}</span>
                <span>Watermark seq: {activeBrief.source_watermark_seq}</span>
                {activeBrief.supersedes_brief_id && (
                  <span>Supersedes: {activeBrief.supersedes_brief_id}</span>
                )}
              </div>
            </header>

            <section className="tq-compiled-brief-section" aria-labelledby="tq-brief-verdict-h">
              <h3 id="tq-brief-verdict-h" className="tq-compiled-brief-section-title">
                Verdict
              </h3>
              <p className="tq-compiled-brief-verdict">{activeBrief.verdict}</p>
            </section>

            <section className="tq-compiled-brief-section" aria-labelledby="tq-brief-bull-h">
              <h3 id="tq-brief-bull-h" className="tq-compiled-brief-section-title">
                Bull Case
              </h3>
              {activeBrief.bull_case.length === 0 ? (
                <p className="tq-compiled-brief-empty">
                  No supporting bull-case points recorded in room-visible evidence.
                </p>
              ) : (
                <ul className="tq-compiled-brief-list">
                  {activeBrief.bull_case.map((point, index) => (
                    <li key={`${activeBrief.brief_id}-bull-${index}`}>{point}</li>
                  ))}
                </ul>
              )}
            </section>

            <section
              className="tq-compiled-brief-section tq-compiled-brief-dissent"
              aria-labelledby="tq-brief-dissent-h"
            >
              <h3 id="tq-brief-dissent-h" className="tq-compiled-brief-section-title">
                Dissent / Bear Case
              </h3>
              {activeBrief.dissent_bear_case.length === 0 ? (
                <p>No dissent or bear-case challenges recorded in room-visible evidence.</p>
              ) : (
                <ul className="tq-compiled-brief-list">
                  {activeBrief.dissent_bear_case.map((point, index) => (
                    <li key={`${activeBrief.brief_id}-dissent-${index}`}>{point}</li>
                  ))}
                </ul>
              )}
            </section>

            <section className="tq-compiled-brief-section" aria-labelledby="tq-brief-numbers-h">
              <h3 id="tq-brief-numbers-h" className="tq-compiled-brief-section-title">
                Key Numbers
              </h3>
              {activeBrief.key_numbers.length === 0 ? (
                <p className="tq-compiled-brief-empty">
                  No structured key numbers recorded in room-visible evidence.
                </p>
              ) : (
                <div className="tq-compiled-brief-table-wrap">
                  <table className="tq-compiled-brief-table">
                    <thead>
                      <tr>
                        <th scope="col">Metric</th>
                        <th scope="col" className="tq-num-cell">
                          Value
                        </th>
                        <th scope="col">As Of</th>
                        <th scope="col">Source</th>
                        <th scope="col">Citation</th>
                      </tr>
                    </thead>
                    <tbody>
                      {activeBrief.key_numbers.map((row, index) => (
                        <tr key={`${activeBrief.brief_id}-num-${index}`}>
                          <td>{row.metric}</td>
                          <td className="tq-num-cell">{row.value_display}</td>
                          <td>{row.as_of ?? "—"}</td>
                          <td>{row.source_label}</td>
                          <td>
                            {row.citation_id ? (
                              <span className="tq-compiled-brief-citation-id">
                                {row.citation_id}
                              </span>
                            ) : (
                              "—"
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </section>

            <section className="tq-compiled-brief-section" aria-labelledby="tq-brief-sources-h">
              <h3 id="tq-brief-sources-h" className="tq-compiled-brief-section-title">
                Cited Sources
              </h3>
              {activeBrief.cited_sources.length === 0 ? (
                <p className="tq-compiled-brief-empty">
                  No external or vault sources cited in room-visible evidence.
                </p>
              ) : (
                <ul className="tq-compiled-brief-citations">
                  {activeBrief.cited_sources.map((src) => (
                    <li key={`${activeBrief.brief_id}-cit-${src.citation_id}`}>
                      <span className="tq-compiled-brief-citation-id">[{src.citation_id}]</span>{" "}
                      <strong>{src.title}</strong> — {src.source_label} ({src.license_class}
                      {src.locator ? `, ${src.locator}` : ""})
                    </li>
                  ))}
                </ul>
              )}
            </section>

            <section className="tq-compiled-brief-section" aria-labelledby="tq-brief-risks-h">
              <h3 id="tq-brief-risks-h" className="tq-compiled-brief-section-title">
                Open Risks
              </h3>
              {activeBrief.open_risks.length === 0 ? (
                <p className="tq-compiled-brief-empty">
                  No open risks flagged in room-visible evidence.
                </p>
              ) : (
                <ul className="tq-compiled-brief-list">
                  {activeBrief.open_risks.map((risk, index) => (
                    <li key={`${activeBrief.brief_id}-risk-${index}`}>{risk}</li>
                  ))}
                </ul>
              )}
            </section>

            <section className="tq-compiled-brief-section" aria-labelledby="tq-brief-disclaimers-h">
              <h3 id="tq-brief-disclaimers-h" className="tq-compiled-brief-section-title">
                License &amp; Disclaimers
              </h3>
              <ul className="tq-compiled-brief-disclaimers">
                {activeBrief.disclaimers.map((item, index) => (
                  <li key={`${activeBrief.brief_id}-disc-${index}`}>{item}</li>
                ))}
              </ul>
            </section>
          </article>
        )}
      </div>
    </div>
  );
}
