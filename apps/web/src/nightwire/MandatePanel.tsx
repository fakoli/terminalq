import { useEffect, useRef, useState } from "react";

import type { components } from "../api/schema";
import type { WireProblem, WireProblemFieldError } from "./mentions";

export type MandateField = "risk_band" | "horizon" | "coverage";
export type MandateProblemView = WireProblem;
export type MandateProblemFieldError = WireProblemFieldError;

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

export interface MandateUpdatePatch {
  readonly risk_band?: string;
  readonly horizon?: string;
  readonly coverage?: string;
}

export interface MandateUpdateFailure {
  readonly ok: false;
  readonly problem: WireProblem;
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
  AssertAssignable<components["schemas"]["Problem"], WireProblem>,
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
  readonly error?: WireProblem | null;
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
  readonly error: WireProblem | null;
  readonly localError: WireProblem | null;
  readonly errorField: MandateField | null;
  readonly flashState: MandateFlashState;
  readonly headingId: string;
  readonly riskId: string;
  readonly horizonId: string;
  readonly coverageId: string;
  readonly errorId: string;
  readonly onSelectElement: (field: MandateField, element: HTMLElement | null) => void;
  readonly onFieldChange: (field: MandateField, nextValue: string) => void;
  readonly onFlashAnimationEnd: () => void;
  readonly onRetry?: () => void;
}

const FLASH_DURATION_MS = 700;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isPromiseLike<T>(value: unknown): value is PromiseLike<T> {
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    typeof (value as { then?: unknown }).then === "function"
  );
}

function isProblemFieldErrorLike(value: unknown): value is WireProblemFieldError {
  return (
    isRecord(value) &&
    typeof value.field === "string" &&
    typeof value.code === "string" &&
    typeof value.message === "string"
  );
}

function isProblemLike(value: unknown): value is WireProblem {
  if (!isRecord(value)) {
    return false;
  }
  if (
    typeof value.title !== "string" ||
    typeof value.detail !== "string" ||
    typeof value.code !== "string" ||
    typeof value.status !== "number" ||
    !Number.isFinite(value.status)
  ) {
    return false;
  }
  if (value.errors !== undefined) {
    if (!Array.isArray(value.errors) || !value.errors.every(isProblemFieldErrorLike)) {
      return false;
    }
  }
  return true;
}

function normalizeProblemErrors(
  errors: readonly WireProblemFieldError[] | undefined,
): readonly WireProblemFieldError[] {
  if (!Array.isArray(errors)) {
    return [];
  }
  return errors.filter(isProblemFieldErrorLike);
}

function extractProblemFromError(err: unknown): WireProblem {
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

function extractProblemFromOutcome(outcome: unknown): WireProblem | null {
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
  problem: WireProblem,
  id: string,
  role: "alert" | "status",
  onRetry?: () => void,
) {
  const fieldErrors = normalizeProblemErrors(problem.errors);
  return (
    <div id={id} className="nightwire-side-problem" role={role}>
      <span className="nightwire-side-problem-title">{problem.title}</span>
      <span className="nightwire-side-problem-detail">{problem.detail}</span>
      {fieldErrors.length > 0 ? (
        <ul className="nightwire-side-problem-fields">
          {fieldErrors.map((fieldError, index) => (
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

interface SelectFieldConfig {
  readonly field: MandateField;
  readonly id: string;
  readonly label: string;
  readonly value: string;
  readonly options: readonly MandateSelectOptionView[];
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
  onSelectElement,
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

  const hasProblem = activeError !== null;
  const activeFieldErrors = activeError ? normalizeProblemErrors(activeError.errors) : [];

  const fieldConfigs: readonly SelectFieldConfig[] = [
    {
      field: "risk_band",
      id: riskId,
      label: "Risk band",
      value:
        pendingSelection?.field === "risk_band" ? pendingSelection.value : mandate.risk_band,
      options: mandate.options?.risk_bands ?? [],
    },
    {
      field: "horizon",
      id: horizonId,
      label: "Horizon",
      value:
        pendingSelection?.field === "horizon"
          ? pendingSelection.value
          : (mandate.horizon ?? ""),
      options: mandate.options?.horizons ?? [],
    },
    {
      field: "coverage",
      id: coverageId,
      label: "Coverage",
      value:
        pendingSelection?.field === "coverage"
          ? pendingSelection.value
          : (mandate.coverage ?? ""),
      options: mandate.options?.coverages ?? [],
    },
  ];

  const isFieldInvalid = (field: MandateField): boolean | undefined => {
    if (!activeError) {
      return undefined;
    }
    if (errorField === field) {
      return true;
    }
    if (activeFieldErrors.some((item) => item.field === field)) {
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

      {fieldConfigs.map((config) => {
        const isDisabled = controlsDisabled || config.options.length === 0;
        const hasMatchingOption = config.options.some((option) => option.value === config.value);
        const selectValue = hasMatchingOption ? config.value : "";
        const needsPlaceholder = config.options.length > 0 && !hasMatchingOption;

        return (
          <label key={config.field} className="nightwire-field" htmlFor={config.id}>
            <span className="nightwire-micro nightwire-field-label">{config.label}</span>
            <span
              className={
                isDisabled ? "nightwire-select-wrap is-disabled" : "nightwire-select-wrap"
              }
            >
              <select
                id={config.id}
                ref={(element) => onSelectElement(config.field, element)}
                className="nightwire-field-select"
                value={selectValue}
                disabled={isDisabled}
                aria-busy={isBusy || undefined}
                aria-invalid={isFieldInvalid(config.field)}
                aria-describedby={hasProblem ? errorId : undefined}
                onChange={(event) => onFieldChange(config.field, event.target.value)}
              >
                {needsPlaceholder ? (
                  <option value="" disabled>
                    Select…
                  </option>
                ) : null}
                {config.options.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            </span>
          </label>
        );
      })}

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

  const selectRefs = useRef<Record<MandateField, HTMLElement | null>>({
    risk_band: null,
    horizon: null,
    coverage: null,
  });
  const mountedRef = useRef(true);
  const isUpdatingRef = useRef(isUpdating);
  const inFlightRef = useRef(false);
  const requestIdRef = useRef(0);
  const focusRestoreFieldRef = useRef<MandateField | null>(null);
  const previousRoomIdRef = useRef<string | null>(null);
  const previousMandateKeyRef = useRef<string | null>(null);

  const [inFlight, setInFlight] = useState(false);
  const [pendingSelection, setPendingSelection] = useState<MandatePendingSelection | null>(null);
  const [localError, setLocalError] = useState<WireProblem | null>(null);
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

  // Clear stale local errors whenever the parent updates or clears its controlled error prop.
  useEffect(() => {
    setLocalError(null);
    if (error === null) {
      setErrorField(null);
    }
  }, [error]);

  const summaryText = mandate
    ? mandate.summary && mandate.summary.trim().length > 0
      ? mandate.summary
      : mandate.mandate_text
    : "";
  const currentRoomId = mandate?.room_id ?? null;
  const mandateChangeKey = mandate
    ? `${mandate.room_id}|${mandate.artifact_id}|${mandate.revision}|${summaryText}`
    : null;

  // Invalidate in-flight requests and reset transient UI state on room navigation or unload.
  useEffect(() => {
    const previousRoomId = previousRoomIdRef.current;
    previousRoomIdRef.current = currentRoomId;

    if (previousRoomId === null || previousRoomId === currentRoomId) {
      return;
    }

    requestIdRef.current += 1;
    inFlightRef.current = false;
    focusRestoreFieldRef.current = null;
    previousMandateKeyRef.current = mandateChangeKey;
    setInFlight(false);
    setPendingSelection(null);
    setLocalError(null);
    setErrorField(null);
    setFlashState((current) => ({ active: false, token: current.token }));
  }, [currentRoomId, mandateChangeKey]);

  // Flash live summary amber only on same-room mandate updates (never on mount or room switch).
  useEffect(() => {
    if (mandateChangeKey === null) {
      previousMandateKeyRef.current = null;
      setLocalError(null);
      setErrorField(null);
      setPendingSelection(null);
      return;
    }

    const previous = previousMandateKeyRef.current;
    previousMandateKeyRef.current = mandateChangeKey;

    if (previous === null || previous === mandateChangeKey) {
      return;
    }

    setLocalError(null);
    setErrorField(null);
    setPendingSelection(null);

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

  // Restore keyboard focus to the changed select once disabling clears after commit,
  // and clear transient pendingSelection for sync no-op callbacks.
  useEffect(() => {
    if (isUpdatingRef.current || inFlightRef.current) {
      return;
    }

    setPendingSelection((current) => (current === null ? current : null));

    const fieldToFocus = focusRestoreFieldRef.current;
    if (fieldToFocus === null) {
      return;
    }
    focusRestoreFieldRef.current = null;
    const target = selectRefs.current[fieldToFocus];

    if (
      target &&
      !target.hasAttribute("disabled") &&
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

    if (nextValue === committedValue || nextValue === "") {
      return;
    }

    const patch: MandateUpdatePatch =
      field === "risk_band"
        ? { risk_band: nextValue }
        : field === "horizon"
          ? { horizon: nextValue }
          : { coverage: nextValue };

    const myRequestId = requestIdRef.current + 1;
    requestIdRef.current = myRequestId;
    focusRestoreFieldRef.current = field;
    setLocalError(null);
    setErrorField(null);
    setPendingSelection({ field, value: nextValue });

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

    if (!isPromiseLike<MandateUpdateOutcome>(outcome)) {
      const problemFromOutcome = extractProblemFromOutcome(outcome);
      if (problemFromOutcome) {
        setPendingSelection(null);
        setLocalError(problemFromOutcome);
        setErrorField(field);
      } else if (outcome === false) {
        setPendingSelection(null);
      }
      return;
    }

    inFlightRef.current = true;
    setInFlight(true);

    void Promise.resolve(outcome)
      .then((resolved) => {
        if (!mountedRef.current || requestIdRef.current !== myRequestId) {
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
        } else if (!isUpdatingRef.current) {
          setPendingSelection(null);
        }
        setInFlight(false);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current || requestIdRef.current !== myRequestId) {
          return;
        }
        inFlightRef.current = false;
        setPendingSelection(null);
        setLocalError(extractProblemFromError(err));
        setErrorField(field);
        setInFlight(false);
      });
  };

  const handleSelectElement = (field: MandateField, element: HTMLElement | null) => {
    selectRefs.current[field] = element;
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
      onSelectElement={handleSelectElement}
      onFieldChange={handleFieldChange}
      onFlashAnimationEnd={handleFlashAnimationEnd}
      onRetry={onRetry}
    />
  );
}
