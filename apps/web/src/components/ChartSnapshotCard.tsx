import type { ChartSnapshotCard as ChartSnapshotCardData } from "../api/chartSnapshot";

const ROOM_ID_PATTERN = /^room_[a-z0-9][a-z0-9_.-]*$/;
const ID_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const VIEWS: ReadonlySet<string> = new Set([
  "price_technicals",
  "compare",
  "yield_curve",
  "book_vs_caps",
]);
const TONES: ReadonlySet<string> = new Set([
  "neutral",
  "positive",
  "negative",
  "warning",
]);
const DISCLOSURE_STATUSES: ReadonlySet<string> = new Set([
  "not_required",
  "approved",
  "pending_approval",
]);
const CARD_KEYS = [
  "snapshot_id",
  "room_id",
  "contribution_id",
  "view",
  "title",
  "subtitle",
  "summary_metrics",
  "series_preview",
  "formula_ids",
  "source_attributions",
  "disclaimers",
  "created_at",
  "disclosure_status",
  "disclosure_id",
] as const;

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasOnlyKeys(obj: Record<string, unknown>, required: readonly string[], optional: readonly string[] = []): boolean {
  const allowed = new Set([...required, ...optional]);
  for (const key of Object.keys(obj)) {
    if (!allowed.has(key)) return false;
  }
  return required.every((k) => Object.prototype.hasOwnProperty.call(obj, k));
}

function isUtcIso(value: unknown): value is string {
  return typeof value === "string" && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/.test(value);
}

function parseChartSnapshotBlock(rawJson: string): ChartSnapshotCardData | null {
  if (rawJson.length === 0 || rawJson.length > 262_144) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawJson);
  } catch {
    return null;
  }
  if (!isPlainObject(parsed) || !hasOnlyKeys(parsed, CARD_KEYS)) return null;
  if (typeof parsed.snapshot_id !== "string" || !ID_PATTERN.test(parsed.snapshot_id)) return null;
  if (typeof parsed.room_id !== "string" || !ROOM_ID_PATTERN.test(parsed.room_id)) return null;
  if (
    parsed.contribution_id !== null &&
    (typeof parsed.contribution_id !== "string" || !ID_PATTERN.test(parsed.contribution_id))
  ) {
    return null;
  }
  if (typeof parsed.view !== "string" || !VIEWS.has(parsed.view)) return null;
  if (typeof parsed.title !== "string" || parsed.title.length === 0) return null;
  if (typeof parsed.subtitle !== "string") return null;
  if (!Array.isArray(parsed.summary_metrics) || parsed.summary_metrics.length > 24) return null;
  for (const m of parsed.summary_metrics) {
    if (
      !isPlainObject(m) ||
      !hasOnlyKeys(m, ["label", "value_display"], ["tone"]) ||
      typeof m.label !== "string" ||
      typeof m.value_display !== "string" ||
      (m.tone !== undefined && (typeof m.tone !== "string" || !TONES.has(m.tone)))
    ) {
      return null;
    }
  }
  if (!Array.isArray(parsed.series_preview) || parsed.series_preview.length > 5) return null;
  for (const s of parsed.series_preview) {
    if (
      !isPlainObject(s) ||
      !hasOnlyKeys(s, ["series_label", "points"]) ||
      typeof s.series_label !== "string" ||
      !Array.isArray(s.points) ||
      s.points.length > 370
    ) {
      return null;
    }
    for (const p of s.points) {
      if (
        !isPlainObject(p) ||
        !hasOnlyKeys(p, ["x_label", "y_value"]) ||
        typeof p.x_label !== "string" ||
        typeof p.y_value !== "number" ||
        !Number.isFinite(p.y_value)
      ) {
        return null;
      }
    }
  }
  if (
    !Array.isArray(parsed.formula_ids) ||
    parsed.formula_ids.length > 16 ||
    !parsed.formula_ids.every((id) => typeof id === "string" && id.length > 0)
  ) {
    return null;
  }
  if (!Array.isArray(parsed.source_attributions)) return null;
  for (const a of parsed.source_attributions) {
    if (
      !isPlainObject(a) ||
      !hasOnlyKeys(
        a,
        ["provider_id", "license_class", "redistribution_allowed", "attribution_text", "observed_at"],
        ["source_url"],
      ) ||
      typeof a.provider_id !== "string" ||
      typeof a.license_class !== "string" ||
      typeof a.redistribution_allowed !== "boolean" ||
      typeof a.attribution_text !== "string" ||
      !isUtcIso(a.observed_at)
    ) {
      return null;
    }
  }
  if (
    !Array.isArray(parsed.disclaimers) ||
    !parsed.disclaimers.every((d) => typeof d === "string" && d.length > 0)
  ) {
    return null;
  }
  if (!isUtcIso(parsed.created_at)) return null;
  if (typeof parsed.disclosure_status !== "string" || !DISCLOSURE_STATUSES.has(parsed.disclosure_status)) {
    return null;
  }
  if (
    parsed.disclosure_id !== null &&
    (typeof parsed.disclosure_id !== "string" || !ID_PATTERN.test(parsed.disclosure_id))
  ) {
    return null;
  }
  return parsed as ChartSnapshotCardData;
}

const SERIES_CLASSES = [
  "is-series-0",
  "is-series-1",
  "is-series-2",
  "is-series-3",
  "is-series-4",
] as const;

const SERIES_DASHES = ["", "6 3", "2 3", "10 3 2 3", "4 2"] as const;

const VIEW_LABELS: Record<ChartSnapshotCardData["view"], string> = {
  price_technicals: "Price & Technicals",
  compare: "Compare",
  yield_curve: "Yield Curve & Macro",
  book_vs_caps: "Book vs. Caps",
};

const DISCLOSURE_LABELS: Record<ChartSnapshotCardData["disclosure_status"], string> = {
  not_required: "Room snapshot",
  approved: "Disclosure approved",
  pending_approval: "Approval required",
};

export function ChartSnapshotBlock({
  rawJson,
  contributionId,
}: {
  readonly rawJson: string;
  readonly contributionId: string;
}) {
  const card = parseChartSnapshotBlock(rawJson);
  if (!card || card.contribution_id !== contributionId) {
    return (
      <pre>
        <code>{rawJson}</code>
      </pre>
    );
  }
  return <ChartSnapshotCard card={card} />;
}

export function ChartSnapshotCard({ card }: { readonly card: ChartSnapshotCardData }) {
  const allValues: number[] = [];
  let maxLen = 0;
  for (const s of card.series_preview) {
    maxLen = Math.max(maxLen, s.points.length);
    for (const p of s.points) {
      allValues.push(p.y_value);
    }
  }
  const hasPlot = allValues.length > 0 && maxLen >= 2;
  const minVal = hasPlot ? Math.min(...allValues) : 0;
  const maxVal = hasPlot ? Math.max(...allValues) : 1;
  const span = Math.max(0.01, maxVal - minVal);
  const w = 520;
  const h = 140;
  const padL = 12;
  const padR = 12;
  const padT = 12;
  const padB = 18;
  const plotW = w - padL - padR;
  const plotH = h - padT - padB;
  const toY = (v: number) => padT + ((maxVal - v) / span) * plotH;

  return (
    <section
      className="tq-snapshot-card"
      data-snapshot-id={card.snapshot_id}
      aria-label={`Pinned chart snapshot: ${card.title}`}
    >
      <header className="tq-snapshot-head">
        <div>
          <div className="tq-wb-meta-row">
            <span className="tq-wb-badge">{VIEW_LABELS[card.view]}</span>
            <span className="tq-wb-badge">{DISCLOSURE_LABELS[card.disclosure_status]}</span>
            <time dateTime={card.created_at}>
              {card.created_at.slice(0, 16).replace("T", " ")} UTC
            </time>
          </div>
          <h4 className="tq-snapshot-title">{card.title}</h4>
          <p className="tq-snapshot-subtitle">{card.subtitle}</p>
        </div>
      </header>

      {card.summary_metrics.length > 0 && (
        <dl className="tq-snapshot-metrics">
          {card.summary_metrics.map((row) => (
            <div
              key={`${row.label}-${row.value_display}`}
              className={`tq-snapshot-metric${row.tone ? ` is-${row.tone}` : ""}`}
            >
              <dt>{row.label}</dt>
              <dd>{row.value_display}</dd>
            </div>
          ))}
        </dl>
      )}

      {hasPlot && (
        <svg
          className="tq-wb-svg tq-snapshot-svg"
          viewBox={`0 0 ${w} ${h}`}
          role="img"
          aria-label={`Snapshot plot for ${card.title}`}
        >
          <line className="tq-wb-axis" x1={padL} x2={w - padR} y1={h - padB} y2={h - padB} />
          {card.series_preview.map((series, idx) => {
            if (series.points.length < 2) return null;
            const denom = Math.max(1, series.points.length - 1);
            const path = series.points
              .map((p, i) => {
                const x = padL + (i / denom) * plotW;
                const y = toY(p.y_value);
                return `${i === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`;
              })
              .join(" ");
            return (
              <path
                key={series.series_label}
                className={`tq-wb-line ${SERIES_CLASSES[idx % SERIES_CLASSES.length]}`}
                strokeDasharray={SERIES_DASHES[idx % SERIES_DASHES.length] || undefined}
                d={path}
                fill="none"
              />
            );
          })}
        </svg>
      )}

      <footer className="tq-snapshot-foot">
        <div className="tq-wb-meta-row">
          {card.formula_ids.map((id) => (
            <code key={id} className="tq-wb-badge">
              {id}
            </code>
          ))}
          {card.source_attributions.map((attr, idx) => (
            <span key={`${attr.provider_id}-${idx}`} className="tq-wb-badge">
              {attr.provider_id} ({attr.license_class})
            </span>
          ))}
        </div>
        {card.disclaimers.map((text, idx) => (
          <p key={idx} className="tq-market-note">
            {text}
          </p>
        ))}
      </footer>
    </section>
  );
}
