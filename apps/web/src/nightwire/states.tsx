import {
  formatWireUtcTimestamp,
  type WireFilingStep,
  type WireProblem,
  type WireStarterPrompt,
} from "./mentions";

export type { WireFilingStep, WireProblem, WireStarterPrompt };

export type NightWirePanelKey = "mandate" | "book" | "ledger" | "wire";

export interface FirstPaintSkeletonProps {
  /** Optional accessible label describing the loading wire region. */
  readonly label?: string;
}

/**
 * First-paint loading skeleton for the Center Wire.
 * Keeps chrome mounted immediately with `aria-busy="true"` and `aria-hidden` skeleton bars.
 */
export function FirstPaintSkeleton({
  label = "Loading Night Wire briefing",
}: FirstPaintSkeletonProps) {
  return (
    <div
      data-nightwire-state="loading"
      role="region"
      aria-label={label}
      aria-busy="true"
    >
      <span className="nightwire-sr-only">Loading Night Wire desk…</span>

      <section className="nightwire-question" aria-hidden="true">
        <div className="nightwire-micro nightwire-question-label">The question</div>
        <div className="nightwire-skeleton-bar nightwire-skeleton-bar-wide" />
        <div className="nightwire-skeleton-bar nightwire-skeleton-bar-mid" />
      </section>

      <section className="nightwire-lede" aria-hidden="true">
        <div className="nightwire-skeleton-bar nightwire-skeleton-bar-wide" />
        <div className="nightwire-skeleton-bar nightwire-skeleton-bar-mid" />
        <div className="nightwire-skeleton-bar nightwire-skeleton-bar-wide" />
      </section>

      <div className="nightwire-stack-head" aria-hidden="true">
        <span className="nightwire-micro">Dispatches filed</span>
        <span className="nightwire-micro">—</span>
      </div>

      <div className="nightwire-dispatch-stack" aria-hidden="true">
        <div className="nightwire-dispatch is-pending">
          <span className="nightwire-detent">·</span>
          <div className="nightwire-skeleton-bar nightwire-skeleton-bar-mid" />
          <div className="nightwire-skeleton-bar nightwire-skeleton-bar-wide" />
        </div>
        <div className="nightwire-dispatch is-pending">
          <span className="nightwire-detent">·</span>
          <div className="nightwire-skeleton-bar nightwire-skeleton-bar-mid" />
          <div className="nightwire-skeleton-bar nightwire-skeleton-bar-wide" />
        </div>
      </div>
    </div>
  );
}

export interface IdleDeskStateProps {
  /** Optional headline override for the idle desk card. */
  readonly headline?: string;
  /** Optional supporting detail note rendered in the card footer. */
  readonly detail?: string | null;
}

/**
 * Distinct idle desk state when a Night Wire room has no active thread yet.
 */
export function IdleDeskState({
  headline = "Ask the desk a question, or pick a scenario below.",
  detail = null,
}: IdleDeskStateProps) {
  return (
    <section
      className="nightwire-lede"
      data-nightwire-state="idle"
      aria-label="Idle desk"
    >
      <div className="nightwire-micro">THE DESK IS IDLE</div>
      <h2 className="nightwire-lede-state-title">{headline}</h2>
      {detail ? (
        <div className="nightwire-lede-foot">
          <span className="nightwire-foot-note">{detail}</span>
        </div>
      ) : null}
    </section>
  );
}

export interface ConveningStateProps {
  /** Desk chief display name (defaults to `Atlas`). */
  readonly chiefName?: string;
  /** Desk chief role label (defaults to `desk chief`). */
  readonly chiefRole?: string;
  /** Optional server-reported filing steps while specialists convene. */
  readonly steps?: readonly WireFilingStep[];
}

/**
 * Distinct convening state (`THE DESK IS READING…`) while a submitted question is filing.
 */
export function ConveningState({
  chiefName = "Atlas",
  chiefRole = "desk chief",
  steps = [],
}: ConveningStateProps) {
  return (
    <section
      className="nightwire-lede"
      data-nightwire-state="convening"
      aria-label="Desk convening"
      aria-busy="true"
    >
      <div className="nightwire-lede-slug">
        <span className="nightwire-lede-who">{chiefName}</span>
        <span className="nightwire-lede-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-lede-role">{chiefRole}</span>
        <span className="nightwire-lede-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-micro">THE DESK IS READING…</span>
      </div>

      <div className="nightwire-skeleton-bar nightwire-skeleton-bar-wide" aria-hidden="true" />
      <div className="nightwire-skeleton-bar nightwire-skeleton-bar-mid" aria-hidden="true" />

      {steps.length > 0 ? (
        <div className="nightwire-lede-foot">
          {steps.map((step) => (
            <span
              key={step.step_id}
              className="nightwire-foot-note"
              data-step-status={step.status}
            >
              {step.label} ({step.status})
            </span>
          ))}
        </div>
      ) : null}
    </section>
  );
}

export interface RebriefingNoticeProps {
  /** Optional target mandate label shown while the desk re-briefs. */
  readonly mandateLabel?: string | null;
}

/**
 * Non-destructive inline notice shown above the retained lede while a mandate
 * change is re-briefing the desk.
 */
export function RebriefingNotice({ mandateLabel = null }: RebriefingNoticeProps) {
  const normalized = mandateLabel?.trim() ?? "";
  return (
    <div
      className="nightwire-version-compare"
      data-nightwire-state="rebriefing"
      aria-busy="true"
    >
      <div className="nightwire-version-compare-head">
        <span className="nightwire-micro">RE-BRIEFING THE DESK…</span>
        <span className="nightwire-micro">
          {normalized
            ? `updating for ${normalized.toLowerCase()} mandate · prior briefing preserved`
            : "prior briefing preserved"}
        </span>
      </div>
    </div>
  );
}

export interface ScopeSheetCardProps {
  /** Authoritative server scope explanation for an unmatched synthetic prompt (D007). */
  readonly scopeExplanation: string;
  /** Optional RFC 3339 timestamp when the scope sheet was returned. */
  readonly filedAt?: string | null;
  /** Desk chief display name (defaults to `Atlas`). */
  readonly chiefName?: string;
  /** Desk chief role label (defaults to `desk chief`). */
  readonly chiefRole?: string;
  /** Optional authored starters offered as quick-pick buttons below the explanation. */
  readonly starters?: readonly WireStarterPrompt[];
  /** Optional callback invoked when the reader chooses one of the authored scenarios. */
  readonly onSelectStarter?: (starter: WireStarterPrompt) => void;
  /** True while another submission is currently in flight. */
  readonly isSubmitting?: boolean;
}

/**
 * Honest scope-sheet card rendered when a free-form synthetic prompt returns
 * `status: "unsupported"` (D007) — zero fabricated claims or synthetic dispatches.
 */
export function ScopeSheetCard({
  scopeExplanation,
  filedAt = null,
  chiefName = "Atlas",
  chiefRole = "desk chief",
  starters = [],
  onSelectStarter,
  isSubmitting = false,
}: ScopeSheetCardProps) {
  const explanation =
    scopeExplanation.trim() ||
    "This synthetic desk files full dispatches for its authored demo scenarios.";

  return (
    <section
      className="nightwire-lede"
      data-nightwire-state="scope-sheet"
      data-lede-kind="scope-sheet"
      aria-label="Synthetic desk scope sheet"
    >
      <div className="nightwire-lede-slug">
        <span className="nightwire-lede-who">{chiefName}</span>
        <span className="nightwire-lede-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-lede-role">{chiefRole}</span>
        <span className="nightwire-lede-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-lede-role">scope sheet</span>
        <span className="nightwire-lede-stamp">{formatWireUtcTimestamp(filedAt)}</span>
      </div>

      <h2 className="nightwire-lede-head">The desk is on it.</h2>
      <p className="nightwire-lede-body">{explanation}</p>

      {starters.length > 0 && onSelectStarter ? (
        <div className="nightwire-lede-foot" role="group" aria-label="Try an authored scenario">
          {starters.map((starter) => (
            <button
              key={starter.starter_id}
              type="button"
              className="nightwire-chip"
              disabled={isSubmitting}
              onClick={() => onSelectStarter(starter)}
            >
              {starter.label}
            </button>
          ))}
        </div>
      ) : null}

      <div className="nightwire-lede-foot">
        <span className="nightwire-foot-note">
          scope sheet · no market claims made · synthetic demo
        </span>
      </div>
    </section>
  );
}

export interface ThreadErrorCardProps {
  /** Authoritative RFC 9457 Problem describing the failed thread filing. */
  readonly problem: WireProblem;
  /** Optional retry action to resubmit or refresh the failed thread. */
  readonly onRetry?: () => void;
  /** Optional dismiss action to return to the last valid briefing. */
  readonly onDismiss?: () => void;
  /** True while a retry request is in flight. */
  readonly retrying?: boolean;
}

/**
 * Distinct failed-thread recovery card surfaced when filing fails at the desk/server level.
 */
export function ThreadErrorCard({
  problem,
  onRetry,
  onDismiss,
  retrying = false,
}: ThreadErrorCardProps) {
  return (
    <section
      className="nightwire-lede"
      data-nightwire-state="failed"
      aria-label="Desk error"
      aria-busy={retrying || undefined}
    >
      <div className="nightwire-lede-slug">
        <span className="nightwire-lede-who">DESK ERROR</span>
        <span className="nightwire-lede-sep" aria-hidden="true">
          ·
        </span>
        <span className="nightwire-lede-role">{problem.code}</span>
      </div>

      <h2 className="nightwire-lede-head">{problem.title}</h2>
      <p className="nightwire-lede-body">{problem.detail}</p>

      {problem.errors && problem.errors.length > 0 ? (
        <ul className="nightwire-problem-fields">
          {problem.errors.map((fieldError, index) => (
            <li key={`${fieldError.field}-${fieldError.code}-${index}`}>
              {fieldError.field}: {fieldError.message}
            </li>
          ))}
        </ul>
      ) : null}

      <div className="nightwire-lede-foot">
        <span className="nightwire-foot-note">
          Ask the question again, or adjust the mandate.
        </span>
        {onRetry ? (
          <button
            type="button"
            className="nightwire-side-retry"
            disabled={retrying}
            onClick={onRetry}
          >
            {retrying ? "Retrying…" : "Retry filing"}
          </button>
        ) : null}
        {onDismiss ? (
          <button
            type="button"
            className="nightwire-side-retry"
            disabled={retrying}
            onClick={onDismiss}
          >
            Dismiss
          </button>
        ) : null}
      </div>
    </section>
  );
}

export interface WorkspaceUnavailableStateProps {
  /** Room-level failure kind preventing snapshot load. */
  readonly kind: "unauthorized" | "unavailable" | "error";
  /** Safe user-facing detail message. */
  readonly detail?: string | null;
  /** Optional retry handler (e.g. re-fetching the snapshot). */
  readonly onRetry?: () => void;
  /** True while a retry request is in flight. */
  readonly retrying?: boolean;
}

/**
 * Room-level recovery card rendered when the Night Wire workspace cannot load a snapshot.
 */
export function WorkspaceUnavailableState({
  kind,
  detail = null,
  onRetry,
  retrying = false,
}: WorkspaceUnavailableStateProps) {
  const eyebrow =
    kind === "unauthorized"
      ? "SIGN-IN REQUIRED"
      : kind === "unavailable"
        ? "ROOM UNAVAILABLE"
        : "DESK INTERRUPTED";

  const heading =
    kind === "unauthorized"
      ? "Session authorization required."
      : kind === "unavailable"
        ? "This Night Wire room is unavailable."
        : "The Night Wire desk could not be loaded.";

  const fallbackDetail =
    kind === "unauthorized"
      ? "Sign in again to reopen this Night Wire desk."
      : kind === "unavailable"
        ? "The requested room is no longer accessible."
        : "The desk snapshot failed to load. Retry to reconnect.";

  return (
    <section
      className="nightwire-lede"
      data-nightwire-state={kind}
      aria-label={heading}
      aria-busy={retrying || undefined}
    >
      <div className="nightwire-lede-slug">
        <span className="nightwire-lede-who">{eyebrow}</span>
      </div>
      <h2 className="nightwire-lede-head">{heading}</h2>
      <p className="nightwire-lede-body">{detail?.trim() || fallbackDetail}</p>
      {onRetry ? (
        <div className="nightwire-lede-foot">
          <button
            type="button"
            className="nightwire-side-retry"
            disabled={retrying}
            onClick={onRetry}
          >
            {retrying ? "Retrying…" : "Retry desk"}
          </button>
        </div>
      ) : null}
    </section>
  );
}

export interface PanelErrorCardProps {
  /** Isolated panel identifier (`mandate`, `book`, `ledger`, or `wire`). */
  readonly panelKey: NightWirePanelKey;
  /** Human-readable panel heading (e.g. `Mandate`, `The book`, `Ledger`). */
  readonly panelName: string;
  /** RFC 9457 Problem describing the panel failure. */
  readonly problem: WireProblem;
  /** Panel-scoped retry callback; retrying one panel never tears down siblings. */
  readonly onRetry?: () => void;
  /** True while this specific panel is retrying. */
  readonly retrying?: boolean;
  /** Optional prefix scoping the section heading ID. */
  readonly idPrefix?: string;
}

/**
 * Isolated panel error card keeping sibling panels and the Center Wire readable
 * while exposing a panel-scoped retry button.
 */
export function PanelErrorCard({
  panelKey,
  panelName,
  problem,
  onRetry,
  retrying = false,
  idPrefix = "nightwire",
}: PanelErrorCardProps) {
  const headingId = `${idPrefix}-${panelKey}-error-heading`;

  return (
    <section
      className={`nightwire-panel nightwire-panel-${panelKey}`}
      data-nightwire-state="panel-error"
      data-panel={panelKey}
      aria-labelledby={headingId}
      aria-busy={retrying || undefined}
    >
      <div className="nightwire-panel-head">
        <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
          {panelName}
        </h2>
        <span className="nightwire-micro nightwire-panel-meta">UNAVAILABLE</span>
      </div>

      <div className="nightwire-side-problem">
        <span className="nightwire-side-problem-title">
          {problem.title || `${panelName} unavailable`}
        </span>
        <span className="nightwire-side-problem-detail">{problem.detail}</span>
        {problem.errors && problem.errors.length > 0 ? (
          <ul className="nightwire-side-problem-fields">
            {problem.errors.map((fieldError, index) => (
              <li key={`${fieldError.field}-${fieldError.code}-${index}`}>
                {fieldError.field}: {fieldError.message}
              </li>
            ))}
          </ul>
        ) : null}
        {onRetry ? (
          <div>
            <button
              type="button"
              className="nightwire-side-retry"
              disabled={retrying}
              onClick={onRetry}
            >
              {retrying ? `Retrying ${panelName}…` : `Retry ${panelName}`}
            </button>
          </div>
        ) : null}
      </div>
    </section>
  );
}
