export type RecoveryStateKind =
  | "empty"
  | "interrupted"
  | "unavailable"
  | "unauthorized"
  | "partial";

interface StateDefaults {
  readonly title: string;
  readonly detail: string;
  readonly ariaLabel: string;
  readonly retryLabel: string;
  readonly toneClass: "nw-state-card-amber" | "nw-state-card-error";
  readonly announceStatus: boolean;
}

const STATE_DEFAULTS: Readonly<Record<RecoveryStateKind, StateDefaults>> = {
  empty: {
    title: "No saved room is selected.",
    detail:
      "Select a room or run local setup to create a Night Wire room.",
    ariaLabel: "Idle desk",
    retryLabel: "Check again",
    toneClass: "nw-state-card-amber",
    announceStatus: false,
  },
  interrupted: {
    title: "Could not restore saved room",
    detail: "Check your connection and try opening the room again.",
    ariaLabel: "Room status notice",
    retryLabel: "Retry restore",
    toneClass: "nw-state-card-error",
    announceStatus: true,
  },
  unavailable: {
    title: "Saved room unavailable",
    detail: "The saved room is no longer available.",
    ariaLabel: "Room status notice",
    retryLabel: "Retry restore",
    toneClass: "nw-state-card-error",
    announceStatus: true,
  },
  unauthorized: {
    title: "Session authorization required",
    detail: "Sign in to reopen your saved room.",
    ariaLabel: "Room status notice",
    retryLabel: "Retry restore",
    toneClass: "nw-state-card-error",
    announceStatus: true,
  },
  partial: {
    title: "Some optional panels could not be loaded",
    detail: "You can keep reading while you retry the missing panels.",
    ariaLabel: "Partial load notice",
    retryLabel: "Retry failed panels",
    toneClass: "nw-state-card-amber",
    announceStatus: true,
  },
};

export interface ErrorStateProps {
  readonly kind: RecoveryStateKind;
  readonly eyebrow?: string;
  readonly title?: string;
  readonly detail?: string | null;
  readonly guidance?: string;
  readonly ariaLabel?: string;
  readonly retryLabel?: string;
  readonly onRetry?: () => void;
  readonly retrying?: boolean;
  readonly secondaryActionLabel?: string;
  readonly onSecondaryAction?: () => void;
}

export function ErrorState({
  kind,
  eyebrow,
  title,
  detail,
  guidance,
  ariaLabel,
  retryLabel,
  onRetry,
  retrying = false,
  secondaryActionLabel,
  onSecondaryAction,
}: ErrorStateProps) {
  const defaults = STATE_DEFAULTS[kind];
  const resolvedTitle = title ?? defaults.title;
  const resolvedDetail = detail && detail.trim().length > 0 ? detail : defaults.detail;
  const resolvedAriaLabel = ariaLabel ?? defaults.ariaLabel;
  const resolvedRetryLabel = retryLabel ?? defaults.retryLabel;

  return (
    <section
      className={`nw-state-card ${defaults.toneClass}`}
      aria-label={resolvedAriaLabel}
      aria-busy={retrying || undefined}
      data-state={kind}
    >
      {eyebrow && <span className="nw-micro">{eyebrow}</span>}
      <h2 className="nw-state-title">{resolvedTitle}</h2>
      <p className="nw-state-copy" role={defaults.announceStatus ? "status" : undefined}>
        {resolvedDetail}
      </p>
      {guidance ? <p className="nw-state-guidance">{guidance}</p> : null}
      {onRetry || (onSecondaryAction && secondaryActionLabel) ? (
        <div className="nw-state-actions">
          {onRetry ? (
            <button
              type="button"
              className="nw-button-secondary"
              onClick={onRetry}
              disabled={retrying}
            >
              {retrying ? "Retrying…" : resolvedRetryLabel}
            </button>
          ) : null}
          {onSecondaryAction && secondaryActionLabel ? (
            <button
              type="button"
              className="nw-button-quiet"
              onClick={onSecondaryAction}
              disabled={retrying}
            >
              {secondaryActionLabel}
            </button>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}

export interface PanelErrorStateProps {
  readonly panelName: string;
  readonly title?: string;
  readonly detail: string;
  readonly code?: string;
  readonly onRetry?: () => void;
  readonly retryLabel?: string;
  readonly retrying?: boolean;
}

export function PanelErrorState({
  panelName,
  title,
  detail,
  code,
  onRetry,
  retryLabel,
  retrying = false,
}: PanelErrorStateProps) {
  const resolvedTitle = title ?? `${panelName} unavailable`;
  const resolvedRetryLabel = retryLabel ?? `Retry ${panelName}`;

  return (
    <div
      className="nw-panel-error"
      role="region"
      aria-label={`${panelName} error`}
      aria-busy={retrying || undefined}
      data-panel-state="error"
      data-panel-name={panelName}
    >
      <span className="nw-dissent-tag">{code ?? "Panel unavailable"}</span>
      <h3 className="nw-panel-error-title">{resolvedTitle}</h3>
      <p className="nw-panel-error-detail" role="status">
        {detail}
      </p>
      {onRetry ? (
        <div className="nw-state-actions">
          <button
            type="button"
            className="nw-button-secondary nw-panel-retry"
            onClick={onRetry}
            disabled={retrying}
          >
            {retrying ? `Retrying ${panelName}…` : resolvedRetryLabel}
          </button>
        </div>
      ) : null}
    </div>
  );
}

export interface PartialLoadNoticeProps {
  readonly failedPanels: readonly string[];
  readonly onRetryAll?: () => void;
  readonly retrying?: boolean;
}

export function PartialLoadNotice({
  failedPanels,
  onRetryAll,
  retrying = false,
}: PartialLoadNoticeProps) {
  if (failedPanels.length === 0) {
    return null;
  }

  return (
    <section
      className="nw-partial-notice"
      role="status"
      aria-label="Partial room notice"
      data-state="partial"
    >
      <div className="nw-partial-notice-body">
        <span className="nw-asset-tag">Partly loaded</span>
        <span>
          Optional {failedPanels.length === 1 ? "panel" : "panels"} unavailable:{" "}
          {failedPanels.join(", ")}. The wire remains visible.
        </span>
      </div>
      {onRetryAll ? (
        <button
          type="button"
          className="nw-button-secondary nw-partial-retry"
          onClick={onRetryAll}
          disabled={retrying}
        >
          {retrying ? "Retrying panels…" : "Retry failed panels"}
        </button>
      ) : null}
    </section>
  );
}
