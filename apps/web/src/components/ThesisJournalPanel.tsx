export type ThesisPanelStance = "watch" | "hold" | "trim" | "pass";

export type ThesisPanelFilterStance = "all" | ThesisPanelStance;

export type ThesisPanelReviewStatus =
  | "upcoming"
  | "due"
  | "reviewed"
  | "invalidated"
  | "archived";

export type ThesisPanelPersistedReviewStatus =
  | "upcoming"
  | "reviewed"
  | "invalidated"
  | "archived";

export interface ThesisPanelEntry {
  readonly thesis_id: string;
  readonly room_id: string;
  readonly author_principal_id: string;
  readonly ticker: string | null;
  readonly topic: string;
  readonly stance: ThesisPanelStance;
  readonly stance_label: string;
  readonly reference_price_cents: number | null;
  readonly reference_price_display: string | null;
  readonly reference_price_currency: string | null;
  readonly reference_as_of: string | null;
  readonly thesis_summary: string;
  readonly invalidation_trigger: string;
  readonly target_review_at: string;
  readonly review_status: ThesisPanelReviewStatus;
  readonly review_status_label: string;
  readonly reviewed_at: string | null;
  readonly outcome_note: string | null;
  readonly linked_brief_id: string | null;
  readonly linked_artifact_id: string | null;
  readonly revision: number;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface ThesisJournalPanelData {
  readonly room_id: string;
  readonly items: readonly ThesisPanelEntry[];
  readonly total: number;
  readonly due_count: number;
}

export interface ThesisPanelCreateDraft {
  readonly ticker: string;
  readonly topic: string;
  readonly stance: ThesisPanelStance;
  readonly thesis_summary: string;
  readonly invalidation_trigger: string;
  readonly target_review_date: string;
}

export interface ThesisPanelEditDraft {
  readonly thesis_id: string;
  readonly expected_revision: number;
  readonly topic: string;
  readonly stance: ThesisPanelStance;
  readonly thesis_summary: string;
  readonly invalidation_trigger: string;
  readonly target_review_date: string;
  readonly original_target_review_date: string;
  readonly review_status: ThesisPanelPersistedReviewStatus;
  readonly outcome_note: string;
}

export interface ThesisJournalPanelProps {
  readonly data: ThesisJournalPanelData | null;
  readonly dueTheses?: readonly ThesisPanelEntry[];
  readonly dueCount?: number;
  readonly loading: boolean;
  readonly error: string | null;
  readonly canMutate: boolean;
  readonly readOnlyReason?: string | null;
  readonly selectedStance?: ThesisPanelFilterStance;
  readonly dueOnly?: boolean;
  readonly mutating?: boolean;
  readonly mutationError?: string | null;
  readonly createOpen?: boolean;
  readonly createDraft?: ThesisPanelCreateDraft;
  readonly editDraft?: ThesisPanelEditDraft | null;
  readonly pendingDeleteId?: string | null;
  readonly locale?: string;
  readonly onSelectStance?: (stance: ThesisPanelFilterStance) => void;
  readonly onToggleDueOnly?: (dueOnly: boolean) => void;
  readonly onRefresh?: () => void;
  readonly onOpenCreate?: () => void;
  readonly onCancelCreate?: () => void;
  readonly onChangeCreateDraft?: (patch: Partial<ThesisPanelCreateDraft>) => void;
  readonly onSubmitCreate?: () => void;
  readonly onStartEdit?: (entry: ThesisPanelEntry) => void;
  readonly onCancelEdit?: () => void;
  readonly onChangeEditDraft?: (patch: Partial<ThesisPanelEditDraft>) => void;
  readonly onSubmitEdit?: () => void;
  readonly onMarkReviewed?: (entry: ThesisPanelEntry) => void;
  readonly onRequestDelete?: (thesisId: string | null) => void;
  readonly onConfirmDelete?: (thesisId: string) => void;
}

const STANCE_FILTER_OPTIONS: readonly {
  readonly id: ThesisPanelFilterStance;
  readonly label: string;
}[] = [
  { id: "all", label: "All" },
  { id: "watch", label: "Watch" },
  { id: "hold", label: "Hold" },
  { id: "trim", label: "Trim" },
  { id: "pass", label: "Pass" },
];

const STANCE_SELECT_OPTIONS: readonly {
  readonly value: ThesisPanelStance;
  readonly label: string;
}[] = [
  { value: "watch", label: "Watch" },
  { value: "hold", label: "Hold" },
  { value: "trim", label: "Trim" },
  { value: "pass", label: "Pass" },
];

const REVIEW_STATUS_SELECT_OPTIONS: readonly {
  readonly value: ThesisPanelPersistedReviewStatus;
  readonly label: string;
}[] = [
  { value: "upcoming", label: "Upcoming" },
  { value: "reviewed", label: "Reviewed" },
  { value: "invalidated", label: "Invalidated" },
  { value: "archived", label: "Archived" },
];

function formatThesisReviewDate(iso: string, locale?: string): string {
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

function reviewStatusModifier(status: ThesisPanelReviewStatus): string {
  switch (status) {
    case "due":
      return "tq-thesis-status--due";
    case "reviewed":
      return "tq-thesis-status--reviewed";
    case "invalidated":
      return "tq-thesis-status--invalidated";
    case "archived":
      return "tq-thesis-status--archived";
    default:
      return "tq-thesis-status--upcoming";
  }
}

function stanceModifier(stance: ThesisPanelStance): string {
  switch (stance) {
    case "hold":
      return "tq-thesis-stance--hold";
    case "trim":
      return "tq-thesis-stance--trim";
    case "pass":
      return "tq-thesis-stance--pass";
    default:
      return "tq-thesis-stance--watch";
  }
}

export function ThesisJournalPanel({
  data,
  loading,
  error,
  canMutate,
  readOnlyReason,
  selectedStance = "all",
  dueOnly = false,
  mutating = false,
  mutationError = null,
  createOpen = false,
  createDraft,
  editDraft = null,
  pendingDeleteId = null,
  locale,
  onSelectStance,
  onToggleDueOnly,
  onRefresh,
  onOpenCreate,
  onCancelCreate,
  onChangeCreateDraft,
  onSubmitCreate,
  onStartEdit,
  onCancelEdit,
  onChangeEditDraft,
  onSubmitEdit,
  onMarkReviewed,
  onRequestDelete,
  onConfirmDelete,
}: ThesisJournalPanelProps) {
  const items = data?.items ?? [];
  const totalCount = data?.total ?? 0;
  const dueCount = data?.due_count ?? 0;

  return (
    <section
      className="tq-inspector-section tq-thesis-panel"
      aria-label="Thesis and decision journal"
      data-testid="thesis-journal-panel"
    >
      <div className="tq-inspector-section-head">
        <h3 className="tq-inspector-section-title">Thesis journal</h3>
        <div className="tq-thesis-head-actions">
          {data ? (
            <span className="tq-meta-line tq-thesis-summary-meta" data-testid="thesis-summary-meta">
              {totalCount} {totalCount === 1 ? "entry" : "entries"}
              {dueCount > 0 ? ` · ${dueCount} due` : ""}
            </span>
          ) : null}
          {onRefresh ? (
            <button
              type="button"
              className="tq-button tq-thesis-refresh-btn"
              onClick={onRefresh}
              disabled={loading}
              aria-label="Refresh thesis journal"
            >
              {loading ? "Refreshing…" : "Refresh"}
            </button>
          ) : null}
          {canMutate && onOpenCreate && !createOpen ? (
            <button
              type="button"
              className="tq-button tq-button--primary tq-thesis-new-btn"
              onClick={onOpenCreate}
              disabled={mutating}
              data-testid="thesis-open-create-btn"
            >
              Record thesis
            </button>
          ) : null}
        </div>
      </div>

      {!canMutate ? (
        <p className="tq-status-note tq-thesis-readonly" role="status" data-testid="thesis-readonly-notice">
          {readOnlyReason ||
            "Read-only access: viewers can review room theses but cannot record, edit, or delete entries."}
        </p>
      ) : null}

      {onSelectStance || onToggleDueOnly ? (
        <div
          className="tq-thesis-filters"
          role="group"
          aria-label="Filter thesis entries"
        >
          {onSelectStance
            ? STANCE_FILTER_OPTIONS.map((option) => {
                const active = selectedStance === option.id;
                return (
                  <button
                    key={option.id}
                    type="button"
                    className={`tq-thesis-filter-btn${active ? " is-active" : ""}`}
                    aria-pressed={active}
                    onClick={() => onSelectStance(option.id)}
                  >
                    {option.label}
                  </button>
                );
              })
            : null}
          {onToggleDueOnly ? (
            <button
              type="button"
              className={`tq-thesis-filter-btn${dueOnly ? " is-active" : ""}`}
              aria-pressed={dueOnly}
              onClick={() => onToggleDueOnly(!dueOnly)}
              data-testid="thesis-due-only-toggle"
            >
              Due for review
            </button>
          ) : null}
        </div>
      ) : null}

      {mutationError ? (
        <div className="tq-thesis-error" role="alert" data-testid="thesis-mutation-error">
          <p className="tq-status-note">{mutationError}</p>
        </div>
      ) : null}

      {canMutate && createOpen && createDraft && onChangeCreateDraft && onSubmitCreate ? (
        <form
          className="tq-thesis-form"
          aria-label="Record new thesis entry"
          data-testid="thesis-create-form"
          onSubmit={(event) => {
            event.preventDefault();
            onSubmitCreate();
          }}
        >
          <div className="tq-thesis-form-row">
            <label className="tq-thesis-field">
              <span className="tq-thesis-field-label">Ticker (optional)</span>
              <input
                type="text"
                className="tq-thesis-input"
                value={createDraft.ticker}
                placeholder="NVDA"
                maxLength={16}
                disabled={mutating}
                onChange={(event) => onChangeCreateDraft({ ticker: event.target.value })}
              />
            </label>
            <label className="tq-thesis-field">
              <span className="tq-thesis-field-label">Stance</span>
              <select
                className="tq-thesis-input"
                value={createDraft.stance}
                disabled={mutating}
                onChange={(event) =>
                  onChangeCreateDraft({ stance: event.target.value as ThesisPanelStance })
                }
              >
                {STANCE_SELECT_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <label className="tq-thesis-field">
            <span className="tq-thesis-field-label">Topic</span>
            <input
              type="text"
              className="tq-thesis-input"
              value={createDraft.topic}
              placeholder="NVDA Data-Center Margin Durability"
              maxLength={160}
              required
              disabled={mutating}
              onChange={(event) => onChangeCreateDraft({ topic: event.target.value })}
            />
          </label>
          <label className="tq-thesis-field">
            <span className="tq-thesis-field-label">Thesis summary</span>
            <textarea
              className="tq-thesis-textarea"
              rows={3}
              value={createDraft.thesis_summary}
              placeholder="Key conviction rationale and assumptions"
              maxLength={2000}
              required
              disabled={mutating}
              onChange={(event) => onChangeCreateDraft({ thesis_summary: event.target.value })}
            />
          </label>
          <label className="tq-thesis-field">
            <span className="tq-thesis-field-label">Invalidation trigger</span>
            <textarea
              className="tq-thesis-textarea"
              rows={2}
              value={createDraft.invalidation_trigger}
              placeholder="What observable condition invalidates this thesis?"
              maxLength={600}
              required
              disabled={mutating}
              onChange={(event) =>
                onChangeCreateDraft({ invalidation_trigger: event.target.value })
              }
            />
          </label>
          <label className="tq-thesis-field">
            <span className="tq-thesis-field-label">Target review date (UTC)</span>
            <input
              type="date"
              className="tq-thesis-input"
              value={createDraft.target_review_date}
              required
              disabled={mutating}
              onChange={(event) => onChangeCreateDraft({ target_review_date: event.target.value })}
            />
          </label>
          <div className="tq-thesis-form-actions">
            <button
              type="submit"
              className="tq-button tq-button--primary"
              disabled={mutating}
              data-testid="thesis-create-submit"
            >
              {mutating ? "Saving…" : "Save thesis"}
            </button>
            {onCancelCreate ? (
              <button
                type="button"
                className="tq-button"
                disabled={mutating}
                onClick={onCancelCreate}
              >
                Cancel
              </button>
            ) : null}
          </div>
        </form>
      ) : null}

      {loading && !data ? (
        <p
          className="tq-status-note tq-thesis-loading"
          role="status"
          aria-live="polite"
          data-testid="thesis-loading"
        >
          Loading thesis journal…
        </p>
      ) : null}

      {error ? (
        <div className="tq-thesis-error" role="alert" data-testid="thesis-error">
          <p className="tq-status-note">{error}</p>
          {onRefresh ? (
            <button type="button" className="tq-button" onClick={onRefresh}>
              Try again
            </button>
          ) : null}
        </div>
      ) : null}

      {!loading && !error && data && items.length === 0 ? (
        <div className="tq-thesis-empty" data-testid="thesis-empty">
          <p className="tq-status-note">
            {dueOnly
              ? "No thesis entries are currently due for review."
              : selectedStance !== "all"
                ? "No thesis entries match this stance filter."
                : "No thesis entries recorded in this room yet."}
          </p>
          {(dueOnly || selectedStance !== "all") && (onSelectStance || onToggleDueOnly) ? (
            <button
              type="button"
              className="tq-button"
              onClick={() => {
                onSelectStance?.("all");
                onToggleDueOnly?.(false);
              }}
            >
              Clear filters
            </button>
          ) : null}
        </div>
      ) : null}

      {items.length > 0 ? (
        <ul className="tq-thesis-list" aria-label="Thesis journal entries">
          {items.map((entry) => {
            const isEditing = canMutate && editDraft?.thesis_id === entry.thesis_id;
            const isPendingDelete = canMutate && pendingDeleteId === entry.thesis_id;

            return (
              <li
                key={entry.thesis_id}
                className={`tq-thesis-card${entry.review_status === "due" ? " tq-thesis-card--due" : ""}`}
                data-thesis-id={entry.thesis_id}
                data-review-status={entry.review_status}
              >
                <div className="tq-thesis-card-head">
                  <div className="tq-thesis-badges">
                    {entry.ticker ? (
                      <span className="tq-thesis-ticker">{entry.ticker}</span>
                    ) : null}
                    <span className={`tq-thesis-stance ${stanceModifier(entry.stance)}`}>
                      {entry.stance_label}
                    </span>
                  </div>
                  <span
                    className={`tq-thesis-status ${reviewStatusModifier(entry.review_status)}`}
                    data-testid={`thesis-status-${entry.thesis_id}`}
                  >
                    {entry.review_status_label}
                  </span>
                </div>

                <h4 className="tq-thesis-topic">{entry.topic}</h4>

                {entry.reference_price_display ? (
                  <p className="tq-meta-line tq-thesis-ref-price">
                    Reference: <strong>{entry.reference_price_display}</strong>
                    {entry.reference_as_of ? (
                      <>
                        {" "}
                        as of{" "}
                        <time dateTime={entry.reference_as_of}>
                          {formatThesisReviewDate(entry.reference_as_of, locale)}
                        </time>
                      </>
                    ) : null}
                  </p>
                ) : null}

                <p className="tq-thesis-summary">{entry.thesis_summary}</p>

                <p className="tq-thesis-invalidation">
                  <strong>Invalidation trigger:</strong> {entry.invalidation_trigger}
                </p>

                <p className="tq-meta-line tq-thesis-dates">
                  Review target:{" "}
                  <time dateTime={entry.target_review_at}>
                    {formatThesisReviewDate(entry.target_review_at, locale)}
                  </time>{" "}
                  <span className="tq-thesis-utc-exact">({entry.target_review_at})</span>
                </p>

                {entry.outcome_note ? (
                  <p className="tq-meta-line tq-thesis-outcome">
                    <strong>Outcome:</strong> {entry.outcome_note}
                  </p>
                ) : null}

                {isEditing && editDraft && onChangeEditDraft && onSubmitEdit ? (
                  <form
                    className="tq-thesis-form tq-thesis-form--inline"
                    aria-label={`Edit thesis ${entry.topic}`}
                    data-testid={`thesis-edit-form-${entry.thesis_id}`}
                    onSubmit={(event) => {
                      event.preventDefault();
                      onSubmitEdit();
                    }}
                  >
                    <label className="tq-thesis-field">
                      <span className="tq-thesis-field-label">Topic</span>
                      <input
                        type="text"
                        className="tq-thesis-input"
                        value={editDraft.topic}
                        maxLength={160}
                        required
                        disabled={mutating}
                        onChange={(event) => onChangeEditDraft({ topic: event.target.value })}
                      />
                    </label>
                    <div className="tq-thesis-form-row">
                      <label className="tq-thesis-field">
                        <span className="tq-thesis-field-label">Stance</span>
                        <select
                          className="tq-thesis-input"
                          value={editDraft.stance}
                          disabled={mutating}
                          onChange={(event) =>
                            onChangeEditDraft({ stance: event.target.value as ThesisPanelStance })
                          }
                        >
                          {STANCE_SELECT_OPTIONS.map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </select>
                      </label>
                      <label className="tq-thesis-field">
                        <span className="tq-thesis-field-label">Review status</span>
                        <select
                          className="tq-thesis-input"
                          value={editDraft.review_status}
                          disabled={mutating}
                          onChange={(event) =>
                            onChangeEditDraft({
                              review_status: event.target
                                .value as ThesisPanelPersistedReviewStatus,
                            })
                          }
                        >
                          {REVIEW_STATUS_SELECT_OPTIONS.map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </select>
                      </label>
                    </div>
                    <label className="tq-thesis-field">
                      <span className="tq-thesis-field-label">Thesis summary</span>
                      <textarea
                        className="tq-thesis-textarea"
                        rows={2}
                        value={editDraft.thesis_summary}
                        maxLength={2000}
                        required
                        disabled={mutating}
                        onChange={(event) =>
                          onChangeEditDraft({ thesis_summary: event.target.value })
                        }
                      />
                    </label>
                    <label className="tq-thesis-field">
                      <span className="tq-thesis-field-label">Invalidation trigger</span>
                      <textarea
                        className="tq-thesis-textarea"
                        rows={2}
                        value={editDraft.invalidation_trigger}
                        maxLength={600}
                        required
                        disabled={mutating}
                        onChange={(event) =>
                          onChangeEditDraft({ invalidation_trigger: event.target.value })
                        }
                      />
                    </label>
                    <label className="tq-thesis-field">
                      <span className="tq-thesis-field-label">Target review date (UTC)</span>
                      <input
                        type="date"
                        className="tq-thesis-input"
                        value={editDraft.target_review_date}
                        required
                        disabled={mutating}
                        onChange={(event) =>
                          onChangeEditDraft({ target_review_date: event.target.value })
                        }
                      />
                    </label>
                    <label className="tq-thesis-field">
                      <span className="tq-thesis-field-label">Outcome note (optional)</span>
                      <textarea
                        className="tq-thesis-textarea"
                        rows={2}
                        value={editDraft.outcome_note}
                        maxLength={1000}
                        disabled={mutating}
                        onChange={(event) =>
                          onChangeEditDraft({ outcome_note: event.target.value })
                        }
                      />
                    </label>
                    <div className="tq-thesis-form-actions">
                      <button
                        type="submit"
                        className="tq-button tq-button--primary"
                        disabled={mutating}
                        data-testid={`thesis-edit-submit-${entry.thesis_id}`}
                      >
                        {mutating ? "Updating…" : "Save changes"}
                      </button>
                      {onCancelEdit ? (
                        <button
                          type="button"
                          className="tq-button"
                          disabled={mutating}
                          onClick={onCancelEdit}
                        >
                          Cancel
                        </button>
                      ) : null}
                    </div>
                  </form>
                ) : null}

                {canMutate && !isEditing ? (
                  <div className="tq-thesis-card-actions">
                    {entry.review_status === "due" && onMarkReviewed ? (
                      <button
                        type="button"
                        className="tq-button tq-button--primary"
                        disabled={mutating}
                        onClick={() => onMarkReviewed(entry)}
                        data-testid={`thesis-mark-reviewed-${entry.thesis_id}`}
                      >
                        Mark reviewed
                      </button>
                    ) : null}
                    {onStartEdit ? (
                      <button
                        type="button"
                        className="tq-button"
                        disabled={mutating}
                        onClick={() => onStartEdit(entry)}
                        data-testid={`thesis-edit-btn-${entry.thesis_id}`}
                      >
                        Edit
                      </button>
                    ) : null}
                    {onRequestDelete && !isPendingDelete ? (
                      <button
                        type="button"
                        className="tq-button tq-button--danger"
                        disabled={mutating}
                        onClick={() => onRequestDelete(entry.thesis_id)}
                        data-testid={`thesis-delete-btn-${entry.thesis_id}`}
                      >
                        Delete
                      </button>
                    ) : null}
                    {isPendingDelete && onConfirmDelete && onRequestDelete ? (
                      <div className="tq-thesis-delete-confirm" role="group" aria-label="Confirm thesis deletion">
                        <span className="tq-meta-line">Delete this thesis entry?</span>
                        <button
                          type="button"
                          className="tq-button tq-button--danger"
                          disabled={mutating}
                          onClick={() => onConfirmDelete(entry.thesis_id)}
                          data-testid={`thesis-confirm-delete-${entry.thesis_id}`}
                        >
                          Confirm delete
                        </button>
                        <button
                          type="button"
                          className="tq-button"
                          disabled={mutating}
                          onClick={() => onRequestDelete(null)}
                        >
                          Cancel
                        </button>
                      </div>
                    ) : null}
                  </div>
                ) : null}
              </li>
            );
          })}
        </ul>
      ) : null}
    </section>
  );
}
