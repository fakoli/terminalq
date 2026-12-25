const SKELETON_ROSTER_SLOTS = [1, 2, 3] as const;
const SKELETON_DISPATCH_SLOTS = [1, 2] as const;
const SKELETON_SIDE_SLOTS = [1, 2, 3] as const;

export type LoadingStateVariant = "wire" | "convening" | "roster" | "panel";

export interface LoadingStateProps {
  readonly variant?: LoadingStateVariant;
  readonly label?: string;
  readonly panelName?: string;
  readonly barWidth?: "full" | "80" | "65";
  readonly eyebrow?: string;
  readonly detail?: string;
}

export function LoadingState({
  variant = "wire",
  label,
  panelName,
  barWidth = "full",
  eyebrow,
  detail,
}: LoadingStateProps) {
  if (variant === "roster") {
    return (
      <div
        className="nw-roster-list"
        data-state="loading"
        data-loading-variant="roster"
      >
        <p className="nw-sr-only">{label ?? "Loading desk roster…"}</p>
        {SKELETON_ROSTER_SLOTS.map((slot) => (
          <div key={slot} className="nw-skeleton-row" aria-hidden="true">
            <span className="nw-skeleton-square" />
            <span className="nw-skeleton-stack">
              <span className="nw-skeleton-bar nw-skeleton-w-65" />
              <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-80" />
            </span>
          </div>
        ))}
      </div>
    );
  }

  if (variant === "panel") {
    const resolvedPanelName = panelName ?? "panel";
    const widthClass =
      barWidth === "80"
        ? "nw-skeleton-w-80"
        : barWidth === "65"
          ? "nw-skeleton-w-65"
          : "nw-skeleton-w-full";
    return (
      <div
        className="nw-skeleton-stack"
        data-state="loading"
        data-loading-variant="panel"
      >
        <p className="nw-sr-only">{label ?? `Loading ${resolvedPanelName}…`}</p>
        {SKELETON_SIDE_SLOTS.map((slot) => (
          <span
            key={slot}
            className={`nw-skeleton-bar ${widthClass}`}
            aria-hidden="true"
          />
        ))}
      </div>
    );
  }

  if (variant === "convening") {
    return (
      <section
        className="nw-lede-card"
        aria-label={label ?? "Desk convening"}
        aria-busy="true"
        data-state="loading"
        data-loading-variant="convening"
      >
        <div className="nw-lede-slug">
          <div className="nw-lede-slug-left">
            <span className="nw-lede-heading">{eyebrow ?? "THE DESK IS READING…"}</span>
            <span className="nw-slug-sep" aria-hidden="true">
              ·
            </span>
            <span className="nw-slug-italic">{detail ?? "convening dispatches"}</span>
          </div>
          <span className="nw-micro">UTC</span>
        </div>
        <div className="nw-skeleton-stack" aria-hidden="true">
          <span className="nw-skeleton-bar nw-skeleton-bar-lg nw-skeleton-w-65" />
          <span className="nw-skeleton-bar nw-skeleton-w-full" />
          <span className="nw-skeleton-bar nw-skeleton-w-80" />
        </div>
        <div className="nw-verdict-strip" aria-hidden="true">
          <div className="nw-verdict-cell">
            <span className="nw-micro">VERDICT</span>
            <span className="nw-skeleton-bar nw-skeleton-w-65" />
          </div>
          <div className="nw-verdict-cell">
            <span className="nw-micro">POSTURE</span>
            <span className="nw-skeleton-bar nw-skeleton-w-45" />
          </div>
          <div className="nw-verdict-cell">
            <span className="nw-micro">CONFIDENCE</span>
            <span className="nw-skeleton-bar nw-skeleton-w-65" />
          </div>
        </div>
      </section>
    );
  }

  return (
    <div
      className="nw-loading-wire"
      data-state="loading"
      data-loading-variant="wire"
    >
      <section className="nw-room-header" aria-label={label ?? "Restoring room"}>
        <span className="nw-micro">{eyebrow ?? "THE QUESTION"}</span>
        <p className="nw-question-meta">{detail ?? "Restoring your saved room…"}</p>
        <div className="nw-skeleton-stack" aria-hidden="true">
          <span className="nw-skeleton-bar nw-skeleton-bar-lg nw-skeleton-w-80" />
          <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-45" />
        </div>
      </section>

      <section className="nw-lede-card" aria-label="Loading briefing">
        <div className="nw-lede-slug">
          <div className="nw-lede-slug-left">
            <span className="nw-lede-heading">THE DESK IS READING…</span>
            <span className="nw-slug-sep" aria-hidden="true">
              ·
            </span>
            <span className="nw-slug-italic">awaiting snapshot</span>
          </div>
          <span className="nw-micro">UTC</span>
        </div>
        <div className="nw-skeleton-stack" aria-hidden="true">
          <span className="nw-skeleton-bar nw-skeleton-bar-lg nw-skeleton-w-65" />
          <span className="nw-skeleton-bar nw-skeleton-w-full" />
          <span className="nw-skeleton-bar nw-skeleton-w-80" />
        </div>
        <div className="nw-verdict-strip" aria-hidden="true">
          <div className="nw-verdict-cell">
            <span className="nw-micro">VERDICT</span>
            <span className="nw-skeleton-bar nw-skeleton-w-65" />
          </div>
          <div className="nw-verdict-cell">
            <span className="nw-micro">POSTURE</span>
            <span className="nw-skeleton-bar nw-skeleton-w-45" />
          </div>
          <div className="nw-verdict-cell">
            <span className="nw-micro">CONFIDENCE</span>
            <span className="nw-skeleton-bar nw-skeleton-w-65" />
          </div>
        </div>
      </section>

      <section className="nw-dispatch-section" aria-label="Loading dispatches">
        <div className="nw-section-head">
          <h2 className="nw-section-heading">DISPATCHES FILED</h2>
          <span className="nw-micro">loading rail…</span>
        </div>
        <div className="nw-dispatch-stack" aria-hidden="true">
          {SKELETON_DISPATCH_SLOTS.map((slot) => (
            <div key={slot} className="nw-dispatch-card">
              <span className="nw-detent nw-detent-pending">·</span>
              <div className="nw-skeleton-stack">
                <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-45" />
                <span className="nw-skeleton-bar nw-skeleton-bar-lg nw-skeleton-w-65" />
                <span className="nw-skeleton-bar nw-skeleton-w-full" />
              </div>
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
