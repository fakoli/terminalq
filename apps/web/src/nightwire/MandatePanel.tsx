import { useEffect, useRef, useState } from "react";

import type { components } from "../api/schema";

export type MandateField = "risk_band" | "horizon" | "coverage";

export interface MandateRiskBandOptionView {
  readonly value: string;
  readonly label: string;
  readonly short: string;
  readonly cap_pct: number;
}

export interface MandateSelectOptionView {
  readonly value: string;
  readonly label: string;
  readonly short: string;
}

export interface MandateOptionsView {
  readonly risk_bands: readonly MandateRiskBandOptionView[];
  readonly horizons: readonly MandateSelectOptionView[];
  readonly coverages: readonly MandateSelectOptionView[];
}

export interface MandateCapView {
  readonly max_weight_pct: number;
  readonly cap_label: string;
  readonly cap_status: "within_cap" | "above_cap" | "not_evaluated";
  readonly cap_detail: string;
}

export interface MandateTargetView {
  readonly target_id: string;
  readonly label: string;
  readonly target_pct: number;
  readonly target_display: string;
  readonly status_label: string;
  readonly detail: string;
}

export interface MandateArtifactView {
  readonly artifact_id: string;
  readonly room_id: string;
  readonly kind: "mandate";
  readonly revision: number;
  readonly created_at: string;
  readonly mandate_text: string;
  readonly risk_band: string;
  readonly cap: MandateCapView;
  readonly targets: readonly MandateTargetView[];
  readonly status: "current" | "superseded";
  readonly horizon?: string;
  readonly coverage?: string;
  readonly summary?: string;
  readonly options?: MandateOptionsView;
}

export interface MandateUpdateResultView {
  readonly mandate: MandateArtifactView;
  readonly room_revision: number;
  readonly changed: boolean;
  readonly rebrief_status: "queued" | "completed" | "unchanged";
  readonly superseded_artifact_id?: string | null;
  readonly briefing_artifact_id?: string | null;
}

export interface MandateProblemFieldError {
  readonly field: string;
  readonly code: string;
  readonly message: string;
}

export interface MandateProblemView {
  readonly type: string;
  readonly title: string;
  readonly status: number;
  readonly detail: string;
  readonly code: string;
  readonly instance: string;
  readonly errors?: readonly MandateProblemFieldError[];
}

export interface MandateUpdatePatch {
  readonly risk_band?: string;
  readonly horizon?: string;
  readonly coverage?: string;
}

export interface MandateUpdateFailure {
  readonly ok: false;
  readonly problem: MandateProblemView;
}

export type MandateUpdateOutcome =
  | void
  | boolean
  | MandateUpdateResultView
  | MandateUpdateFailure;

export interface MandatePendingSelection {
  readonly field: MandateField;
  readonly value: string;
}

export interface MandateFlashState {
  readonly active: boolean;
  readonly token: number;
}

// Compile-time schema alignment checks against generated OpenAPI types.
type AssertAssignable<Source, Target> = Source extends Target ? true : never;
export type MandateSchemaContractChecks = readonly [
  AssertAssignable<components["schemas"]["MandateArtifact"], MandateArtifactView>,
  AssertAssignable<components["schemas"]["MandateOptions"], MandateOptionsView>,
  AssertAssignable<components["schemas"]["MandateUpdateResult"], MandateUpdateResultView>,
  AssertAssignable<components["schemas"]["Problem"], MandateProblemView>,
  AssertAssignable<MandateUpdatePatch, components["schemas"]["MandateUpdateRequest"]>,
];

export interface MandatePanelProps {
  /** Authoritative current MandateArtifact from the server (null while loading or unconfigured). */
  readonly mandate: MandateArtifactView | null;
  /**
   * Callback invoked immediately when any mandate select changes.
   * Receives a patch with the changed field only.
   * Rejecting with an RFC 9457 Problem (or ApiProblemError) reverts the select and renders the Problem inline.
   */
  readonly onUpdateMandate?: (
    patch: MandateUpdatePatch,
  ) => MandateUpdateOutcome | Promise<MandateUpdateOutcome>;
  /** External in-flight PATCH state controlled by the parent hook (disables selects). */
  readonly isUpdating?: boolean;
  /** True when controls should remain disabled (e.g. read-only state). */
  readonly disabled?: boolean;
  /** External RFC 9457 Problem controlled by the parent hook. */
  readonly error?: MandateProblemView | null;
  /** Optional retry callback shown when initial load failed (`mandate === null`). */
  readonly onRetry?: () => void;
  /** True during first-paint skeleton loading when `mandate === null`. */
  readonly isLoading?: boolean;
  /** Optional prefix scoping select and error IDs. */
  readonly idPrefix?: string;
}

export interface MandatePanelViewProps {
  readonly mandate: MandateArtifactView | null;
  readonly pendingSelection: MandatePendingSelection | null;
  readonly summaryText: string;
  readonly isUpdating: boolean;
  readonly inFlight: boolean;
  readonly disabled: boolean;
  readonly hasUpdateHandler: boolean;
  readonly isLoading: boolean;
  readonly error: MandateProblemView | null;
  readonly localError: MandateProblemView | null;
  readonly errorField: MandateField | null;
  readonly flashState: MandateFlashState;
  readonly headingId: string;
  readonly riskId: string;
  readonly horizonId: string;
  readonly coverageId: string;
  readonly errorId: string;
  readonly onRiskElement: (element: HTMLElement | null) => void;
  readonly onHorizonElement: (element: HTMLElement | null) => void;
  readonly onCoverageElement: (element: HTMLElement | null) => void;
  readonly onFieldChange: (field: MandateField, nextValue: string) => void;
  readonly onFlashAnimationEnd: () => void;
  readonly onRetry?: () => void;
}

const FLASH_DURATION_MS = 700;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isProblemLike(value: unknown): value is MandateProblemView {
  if (!isRecord(value)) {
    return false;
  }
  return (
    typeof value.title === "string" &&
    typeof value.detail === "string" &&
    typeof value.code === "string" &&
    typeof value.status === "number"
  );
}

function extractProblemFromError(err: unknown): MandateProblemView {
  if (isRecord(err) && isProblemLike(err.problem)) {
    return err.problem;
  }
  if (isProblemLike(err)) {
    return err;
  }
  const detail =
    err instanceof Error && err.message.trim().length > 0
      ? err.message
      : "The mandate update could not be completed.";
  return {
    type: "about:blank",
    title: "Mandate update failed",
    status: 0,
    detail,
    code: "mandate_update_failed",
    instance: "",
  };
}

function extractProblemFromOutcome(outcome: unknown): MandateProblemView | null {
  if (isRecord(outcome) && outcome.ok === false && isProblemLike(outcome.problem)) {
    return outcome.problem;
  }
  return null;
}

function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function resolveHeaderSignature(mandate: MandateArtifactView): string {
  const matchedRisk = mandate.options?.risk_bands.find(
    (option) => option.value === mandate.risk_band,
  );
  if (matchedRisk) {
    return `${matchedRisk.label} · ${matchedRisk.cap_pct}%`;
  }
  return `${mandate.risk_band} · ${mandate.cap.max_weight_pct}%`;
}

function renderInlineProblem(
  problem: MandateProblemView,
  id: string,
  role: "alert" | "status",
  onRetry?: () => void,
) {
  return (
    <div id={id} className="nightwire-side-problem" role={role}>
      <span className="nightwire-side-problem-title">{problem.title}</span>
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
          <button type="button" className="nightwire-side-retry" onClick={onRetry}>
            Retry
          </button>
        </div>
      ) : null}
    </div>
  );
}

export function MandatePanelView({
  mandate,
  pendingSelection,
  summaryText,
  isUpdating,
  inFlight,
  disabled,
  hasUpdateHandler,
  isLoading,
  error,
  localError,
  errorField,
  flashState,
  headingId,
  riskId,
  horizonId,
  coverageId,
  errorId,
  onRiskElement,
  onHorizonElement,
  onCoverageElement,
  onFieldChange,
  onFlashAnimationEnd,
  onRetry,
}: MandatePanelViewProps) {
  const isBusy = Boolean(isUpdating || inFlight);
  const activeError = error ?? localError;
  const controlsDisabled = isBusy || disabled || !hasUpdateHandler;

  if (!mandate) {
    return (
      <section
        className="nightwire-panel nightwire-panel-mandate"
        aria-labelledby={headingId}
        aria-busy={isLoading || undefined}
      >
        <div className="nightwire-panel-head">
          <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
            Mandate
          </h2>
        </div>
        {isLoading ? (
          <div className="nightwire-side-skeleton" aria-hidden="true">
            <div className="nightwire-side-skeleton-bar nightwire-side-skeleton-bar-wide" />
            <div className="nightwire-side-skeleton-bar nightwire-side-skeleton-bar-mid" />
          </div>
        ) : activeError ? (
          renderInlineProblem(activeError, errorId, "status", onRetry)
        ) : (
          <p className="nightwire-panel-empty">Mandate not configured.</p>
        )}
      </section>
    );
  }

  const riskOptions = mandate.options?.risk_bands ?? [];
  const horizonOptions = mandate.options?.horizons ?? [];
  const coverageOptions = mandate.options?.coverages ?? [];
  const hasProblem = activeError !== null;

  const riskValue =
    pendingSelection?.field === "risk_band" ? pendingSelection.value : mandate.risk_band;
  const horizonValue =
    pendingSelection?.field === "horizon" ? pendingSelection.value : (mandate.horizon ?? "");
  const coverageValue =
    pendingSelection?.field === "coverage" ? pendingSelection.value : (mandate.coverage ?? "");

  const isFieldInvalid = (field: MandateField): boolean | undefined => {
    if (!activeError) {
      return undefined;
    }
    if (errorField === field) {
      return true;
    }
    if (activeError.errors?.some((item) => item.field === field)) {
      return true;
    }
    return undefined;
  };

  return (
    <section
      className="nightwire-panel nightwire-panel-mandate"
      aria-labelledby={headingId}
      data-mandate-id={mandate.artifact_id}
      data-mandate-revision={mandate.revision}
    >
      <div className="nightwire-panel-head">
        <h2 id={headingId} className="nightwire-micro nightwire-panel-title">
          Mandate
        </h2>
        <span className="nightwire-micro nightwire-panel-meta">
          {resolveHeaderSignature(mandate)}
        </span>
      </div>

      <p className="nightwire-panel-note">Changing it re-briefs the whole desk.</p>

      <label className="nightwire-field" htmlFor={riskId}>
        <span className="nightwire-micro nightwire-field-label">Risk band</span>
        <span
          className={
            controlsDisabled || riskOptions.length === 0
              ? "nightwire-select-wrap is-disabled"
              : "nightwire-select-wrap"
          }
        >
          <select
            id={riskId}
            ref={onRiskElement}
            className="nightwire-field-select"
            value={riskValue}
            disabled={controlsDisabled || riskOptions.length === 0}
            aria-busy={isBusy || undefined}
            aria-invalid={isFieldInvalid("risk_band")}
            aria-describedby={hasProblem ? errorId : undefined}
            onChange={(event) => onFieldChange("risk_band", event.target.value)}
          >
            {riskOptions.map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
        </span>
      </label>

      <label className="nightwire-field" htmlFor={horizonId}>
        <span className="nightwire-micro nightwire-field-label">Horizon</span>
        <span
          className={
            controlsDisabled || horizonOptions.length === 0
              ? "nightwire-select-wrap is-disabled"
              : "nightwire-select-wrap"
          }
        >
          <select
            id={horizonId}
            ref={onHorizonElement}
            className="nightwire-field-select"
            value={horizonValue}
            disabled={controlsDisabled || horizonOptions.length === 0}
            aria-busy={isBusy || undefined}
            aria-invalid={isFieldInvalid("horizon")}
            aria-describedby={hasProblem ? errorId : undefined}
            onChange={(event) => onFieldChange("horizon", event.target.value)}
          >
            {horizonOptions.map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
        </span>
      </label>

      <label className="nightwire-field" htmlFor={coverageId}>
        <span className="nightwire-micro nightwire-field-label">Coverage</span>
        <span
          className={
            controlsDisabled || coverageOptions.length === 0
              ? "nightwire-select-wrap is-disabled"
              : "nightwire-select-wrap"
          }
        >
          <select
            id={coverageId}
            ref={onCoverageElement}
            className="nightwire-field-select"
            value={coverageValue}
            disabled={controlsDisabled || coverageOptions.length === 0}
            aria-busy={isBusy || undefined}
            aria-invalid={isFieldInvalid("coverage")}
            aria-describedby={hasProblem ? errorId : undefined}
            onChange={(event) => onFieldChange("coverage", event.target.value)}
          >
            {coverageOptions.map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
        </span>
      </label>

      <div className="nightwire-mandate-status-wrap" aria-live="polite">
        {isBusy ? <span className="nightwire-sr-only">Updating mandate…</span> : null}
        <div
          key={flashState.token}
          className={
            flashState.active ? "nightwire-mandate-status is-flash" : "nightwire-mandate-status"
          }
          onAnimationEnd={onFlashAnimationEnd}
        >
          {summaryText}
        </div>
      </div>

      {activeError ? renderInlineProblem(activeError, errorId, "alert") : null}
    </section>
  );
}

export function MandatePanel({
  mandate,
  onUpdateMandate,
  isUpdating = false,
  disabled = false,
  error = null,
  onRetry,
  isLoading = false,
  idPrefix = "nightwire",
}: MandatePanelProps) {
  const headingId = `${idPrefix}-mandate-heading`;
  const riskId = `${idPrefix}-mandate-risk`;
  const horizonId = `${idPrefix}-mandate-horizon`;
  const coverageId = `${idPrefix}-mandate-coverage`;
  const errorId = `${idPrefix}-mandate-error`;

  const riskSelectRef = useRef<HTMLElement | null>(null);
  const horizonSelectRef = useRef<HTMLElement | null>(null);
  const coverageSelectRef = useRef<HTMLElement | null>(null);
  const mountedRef = useRef(true);
  const isUpdatingRef = useRef(isUpdating);
  const inFlightRef = useRef(false);
  const focusRestoreFieldRef = useRef<MandateField | null>(null);
  const previousMandateKeyRef = useRef<string | null>(null);

  const [inFlight, setInFlight] = useState(false);
  const [pendingSelection, setPendingSelection] = useState<MandatePendingSelection | null>(null);
  const [localError, setLocalError] = useState<MandateProblemView | null>(null);
  const [errorField, setErrorField] = useState<MandateField | null>(null);
  const [flashState, setFlashState] = useState<MandateFlashState>({ active: false, token: 0 });

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    isUpdatingRef.current = isUpdating;
    if (!isUpdating && !inFlightRef.current) {
      setPendingSelection(null);
    }
  }, [isUpdating]);

  const summaryText = mandate
    ? mandate.summary && mandate.summary.trim().length > 0
      ? mandate.summary
      : mandate.mandate_text
    : "";
  const mandateChangeKey = mandate
    ? `${mandate.artifact_id}|${mandate.revision}|${summaryText}`
    : null;

  useEffect(() => {
    if (mandateChangeKey === null) {
      previousMandateKeyRef.current = null;
      setLocalError(null);
      setErrorField(null);
      return;
    }

    const previous = previousMandateKeyRef.current;
    previousMandateKeyRef.current = mandateChangeKey;

    if (previous === null || previous === mandateChangeKey) {
      return;
    }

    setLocalError(null);
    setErrorField(null);

    if (prefersReducedMotion()) {
      setFlashState((current) => ({ active: false, token: current.token }));
      return;
    }

    setFlashState((current) => ({ active: true, token: current.token + 1 }));
    const timer = window.setTimeout(() => {
      if (mountedRef.current) {
        setFlashState((current) => ({ active: false, token: current.token }));
      }
    }, FLASH_DURATION_MS);

    return () => {
      window.clearTimeout(timer);
    };
  }, [mandateChangeKey]);

  // Restore keyboard focus to the changed select once disabling clears after commit.
  useEffect(() => {
    if (isUpdatingRef.current || inFlightRef.current) {
      return;
    }
    const fieldToFocus = focusRestoreFieldRef.current;
    if (fieldToFocus === null) {
      return;
    }
    focusRestoreFieldRef.current = null;
    const target =
      fieldToFocus === "risk_band"
        ? riskSelectRef.current
        : fieldToFocus === "horizon"
          ? horizonSelectRef.current
          : coverageSelectRef.current;

    if (
      target &&
      !(target instanceof HTMLSelectElement && target.disabled) &&
      (document.activeElement === null ||
        document.activeElement === document.body ||
        document.activeElement === target)
    ) {
      target.focus();
    }
  });

  const handleFieldChange = (field: MandateField, nextValue: string) => {
    if (isUpdatingRef.current || inFlightRef.current || disabled || !mandate || !onUpdateMandate) {
      return;
    }

    const committedValue =
      field === "risk_band"
        ? mandate.risk_band
        : field === "horizon"
          ? (mandate.horizon ?? "")
          : (mandate.coverage ?? "");

    if (nextValue === committedValue) {
      return;
    }

    const patch: MandateUpdatePatch =
      field === "risk_band"
        ? { risk_band: nextValue }
        : field === "horizon"
          ? { horizon: nextValue }
          : { coverage: nextValue };

    focusRestoreFieldRef.current = field;
    inFlightRef.current = true;
    setLocalError(null);
    setErrorField(null);
    setPendingSelection({ field, value: nextValue });
    setInFlight(true);

    let outcome: MandateUpdateOutcome | Promise<MandateUpdateOutcome>;
    try {
      outcome = onUpdateMandate(patch);
    } catch (err) {
      inFlightRef.current = false;
      setPendingSelection(null);
      setInFlight(false);
      setLocalError(extractProblemFromError(err));
      setErrorField(field);
      return;
    }

    void Promise.resolve(outcome)
      .then((resolved) => {
        if (!mountedRef.current) {
          return;
        }
        inFlightRef.current = false;
        const problemFromOutcome = extractProblemFromOutcome(resolved);
        if (problemFromOutcome) {
          setPendingSelection(null);
          setLocalError(problemFromOutcome);
          setErrorField(field);
        } else if (resolved === false) {
          setPendingSelection(null);
          setErrorField(field);
        } else if (!isUpdatingRef.current) {
          setPendingSelection(null);
        }
        setInFlight(false);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) {
          return;
        }
        inFlightRef.current = false;
        setPendingSelection(null);
        setLocalError(extractProblemFromError(err));
        setErrorField(field);
        setInFlight(false);
      });
  };

  const handleRiskElement = (element: HTMLElement | null) => {
    riskSelectRef.current = element;
  };

  const handleHorizonElement = (element: HTMLElement | null) => {
    horizonSelectRef.current = element;
  };

  const handleCoverageElement = (element: HTMLElement | null) => {
    coverageSelectRef.current = element;
  };

  const handleFlashAnimationEnd = () => {
    setFlashState((current) =>
      current.active ? { active: false, token: current.token } : current,
    );
  };

  return (
    <MandatePanelView
      mandate={mandate}
      pendingSelection={pendingSelection}
      summaryText={summaryText}
      isUpdating={isUpdating}
      inFlight={inFlight}
      disabled={disabled}
      hasUpdateHandler={Boolean(onUpdateMandate)}
      isLoading={isLoading}
      error={error}
      localError={localError}
      errorField={errorField}
      flashState={flashState}
      headingId={headingId}
      riskId={riskId}
      horizonId={horizonId}
      coverageId={coverageId}
      errorId={errorId}
      onRiskElement={handleRiskElement}
      onHorizonElement={handleHorizonElement}
      onCoverageElement={handleCoverageElement}
      onFieldChange={handleFieldChange}
      onFlashAnimationEnd={handleFlashAnimationEnd}
      onRetry={onRetry}
    />
  );
}
