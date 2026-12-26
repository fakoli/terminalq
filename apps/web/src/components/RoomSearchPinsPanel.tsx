import { useId, useState } from "react";
import type { FormEvent, FormEventHandler } from "react";

export interface SearchPanelHit {
  readonly hit_id: string;
  readonly kind: "message" | "artifact";
  readonly entity_id: string;
  readonly room_seq: number;
  readonly title: string;
  readonly snippet: string;
  readonly author_principal_id?: string | null;
  readonly author_display_name?: string | null;
  readonly created_at: string;
}

export interface SearchPanelResult {
  readonly room_id: string;
  readonly query: string;
  readonly history_visible_from_seq: number;
  readonly total_hits: number;
  readonly hits: readonly SearchPanelHit[];
  readonly next_cursor?: string | null;
}

export interface SearchPanelQuery {
  readonly q: string;
  readonly bot_name?: string;
  readonly from_utc?: string;
  readonly to_utc?: string;
  readonly cursor?: string;
}

export type PinPanelScope = "personal" | "room";

export interface PinPanelItem {
  readonly pin_id: string;
  readonly room_id: string;
  readonly scope: PinPanelScope;
  readonly target_kind: "contribution" | "artifact";
  readonly target_id: string;
  readonly target_seq: number;
  readonly revision: number;
  readonly label?: string | null;
  readonly created_by_principal_id: string;
  readonly created_at: string;
}

export interface PinCreateInput {
  readonly scope: PinPanelScope;
  readonly target_kind: "contribution" | "artifact";
  readonly target_id: string;
  readonly label?: string | null;
}

export interface AuthorizedSearchItem {
  readonly id: string;
  readonly kind: "message" | "artifact";
  readonly room_seq: number;
  readonly title: string;
  readonly body: string;
  readonly author_principal_id?: string | null;
  readonly author_display_name?: string | null;
  readonly author_handle?: string | null;
  readonly created_at: string;
}

export interface SearchBotOption {
  readonly principal_id: string;
  readonly display_name: string;
  readonly handle?: string;
}

export interface RoomSearchPinsPanelProps {
  readonly roomId: string;
  readonly currentPrincipalId: string | null;
  readonly currentUserRole: "owner" | "member" | "viewer";
  readonly historyVisibleFromSeq?: number;
  readonly availableBots?: readonly SearchBotOption[];
  readonly searchResult?: SearchPanelResult | null;
  readonly authorizedItems?: readonly AuthorizedSearchItem[];
  readonly searchLoading?: boolean;
  readonly searchError?: string | null;
  readonly onSearch?: (query: SearchPanelQuery) => Promise<void> | void;
  readonly onClearSearch?: () => void;
  readonly personalPins: readonly PinPanelItem[];
  readonly roomPins: readonly PinPanelItem[];
  readonly pinsLoading?: boolean;
  readonly pinsError?: string | null;
  readonly onCreatePin?: (input: PinCreateInput) => Promise<void> | void;
  readonly onRemovePin?: (pinId: string, scope: PinPanelScope) => Promise<void> | void;
  readonly onJumpToTarget?: (
    targetKind: "contribution" | "artifact",
    targetId: string,
    seq?: number,
  ) => void;
  readonly activePinTarget?: {
    readonly target_kind: "contribution" | "artifact";
    readonly target_id: string;
    readonly label?: string;
  } | null;
}

export interface RoomSearchPinsPanelViewProps extends RoomSearchPinsPanelProps {
  readonly queryInputId: string;
  readonly botFilterId: string;
  readonly fromUtcId: string;
  readonly toUtcId: string;
  readonly pinLabelId: string;
  readonly queryText: string;
  readonly botFilter: string;
  readonly fromUtc: string;
  readonly toUtc: string;
  readonly customPinLabel: string;
  readonly submittedLocalFilter: SearchPanelQuery | null;
  readonly validationError: string | null;
  readonly onQueryTextChange: (value: string) => void;
  readonly onBotFilterChange: (value: string) => void;
  readonly onFromUtcChange: (value: string) => void;
  readonly onToUtcChange: (value: string) => void;
  readonly onCustomPinLabelChange: (value: string) => void;
  readonly onSubmitSearch: FormEventHandler<HTMLElement>;
  readonly onResetSearch: () => void;
  readonly onLoadMore: (cursor: string) => void;
  readonly onPinItem: (
    scope: PinPanelScope,
    targetKind: "contribution" | "artifact",
    targetId: string,
    defaultLabel?: string,
  ) => void;
}

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcTimestamp(iso: string | null | undefined): string {
  if (!iso) {
    return "— UTC";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "— UTC";
  }
  const date = new Date(parsed);
  return `${date.getUTCFullYear()}-${pad2(date.getUTCMonth() + 1)}-${pad2(date.getUTCDate())} ${pad2(date.getUTCHours())}:${pad2(date.getUTCMinutes())} UTC`;
}

function parseDateBoundMs(raw: string, isEndOfDay: boolean): number | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) {
    const suffix = isEndOfDay ? "T23:59:59.999Z" : "T00:00:00.000Z";
    const parsed = Date.parse(`${trimmed}${suffix}`);
    return Number.isFinite(parsed) ? parsed : null;
  }
  const parsed = Date.parse(trimmed);
  return Number.isFinite(parsed) ? parsed : null;
}

function normalizeUtcBound(raw: string, isEndOfDay: boolean): string | undefined {
  const trimmed = raw.trim();
  if (!trimmed) {
    return undefined;
  }
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) {
    return `${trimmed}${isEndOfDay ? "T23:59:59Z" : "T00:00:00Z"}`;
  }
  return trimmed;
}

function computeLocalSearchResult(
  roomId: string,
  historyVisibleFromSeq: number,
  authorizedItems: readonly AuthorizedSearchItem[],
  filter: SearchPanelQuery,
): SearchPanelResult {
  const qLower = filter.q.trim().toLowerCase();
  const botLower = (filter.bot_name ?? "").trim().toLowerCase();
  const fromMs = parseDateBoundMs(filter.from_utc ?? "", false);
  const toMs = parseDateBoundMs(filter.to_utc ?? "", true);

  const hits: SearchPanelHit[] = [];
  for (const item of authorizedItems) {
    if (item.room_seq < historyVisibleFromSeq) {
      continue;
    }
    if (qLower.length > 0) {
      const haystack = `${item.title} ${item.body}`.toLowerCase();
      if (!haystack.includes(qLower)) {
        continue;
      }
    }
    if (botLower.length > 0) {
      const authorMatch = `${item.author_display_name ?? ""} ${item.author_handle ?? ""}`
        .trim()
        .toLowerCase();
      if (!authorMatch.includes(botLower)) {
        continue;
      }
    }
    const createdMs = Date.parse(item.created_at);
    if (fromMs !== null && (!Number.isFinite(createdMs) || createdMs < fromMs)) {
      continue;
    }
    if (toMs !== null && (!Number.isFinite(createdMs) || createdMs > toMs)) {
      continue;
    }
    hits.push({
      hit_id: `hit_${item.kind}_${item.id}`,
      kind: item.kind,
      entity_id: item.id,
      room_seq: item.room_seq,
      title: item.title,
      snippet: item.body.length > 180 ? `${item.body.slice(0, 179)}…` : item.body,
      author_principal_id: item.author_principal_id ?? null,
      author_display_name: item.author_display_name ?? null,
      created_at: item.created_at,
    });
  }

  return {
    room_id: roomId,
    query: filter.q,
    history_visible_from_seq: historyVisibleFromSeq,
    total_hits: hits.length,
    hits,
    next_cursor: null,
  };
}

function buildPinCreateInput(
  scope: PinPanelScope,
  targetKind: "contribution" | "artifact",
  targetId: string,
  label: string | null,
): PinCreateInput {
  return {
    scope,
    target_kind: targetKind,
    target_id: targetId,
    label,
  };
}

export function RoomSearchPinsPanelView({
  roomId,
  currentPrincipalId,
  currentUserRole,
  historyVisibleFromSeq = 0,
  availableBots = [],
  searchResult = null,
  authorizedItems = [],
  searchLoading = false,
  searchError = null,
  onSearch,
  personalPins,
  roomPins,
  pinsLoading = false,
  pinsError = null,
  onCreatePin,
  onRemovePin,
  onJumpToTarget,
  activePinTarget = null,
  queryInputId,
  botFilterId,
  fromUtcId,
  toUtcId,
  pinLabelId,
  queryText,
  botFilter,
  fromUtc,
  toUtc,
  customPinLabel,
  submittedLocalFilter,
  validationError,
  onQueryTextChange,
  onBotFilterChange,
  onFromUtcChange,
  onToUtcChange,
  onCustomPinLabelChange,
  onSubmitSearch,
  onResetSearch,
  onLoadMore,
  onPinItem,
}: RoomSearchPinsPanelViewProps) {
  const isOwner = currentUserRole === "owner";

  const visibleRoomPins = roomPins.filter(
    (pin) =>
      pin.room_id === roomId &&
      pin.scope === "room" &&
      pin.target_seq >= historyVisibleFromSeq,
  );

  const visiblePersonalPins = personalPins.filter(
    (pin) =>
      pin.room_id === roomId &&
      pin.scope === "personal" &&
      pin.target_seq >= historyVisibleFromSeq &&
      (currentPrincipalId === null || pin.created_by_principal_id === currentPrincipalId),
  );

  const rawResult =
    searchResult ??
    (submittedLocalFilter !== null
      ? computeLocalSearchResult(roomId, historyVisibleFromSeq, authorizedItems, submittedLocalFilter)
      : null);

  const effectiveSearchResult: SearchPanelResult | null = rawResult
    ? (() => {
        const boundary = Math.max(historyVisibleFromSeq, rawResult.history_visible_from_seq);
        const boundedHits = rawResult.hits.filter((hit) => hit.room_seq >= boundary);
        return {
          ...rawResult,
          history_visible_from_seq: boundary,
          hits: boundedHits,
          total_hits:
            boundedHits.length < rawResult.hits.length ? boundedHits.length : rawResult.total_hits,
        };
      })()
    : null;

  const canCreatePin = Boolean(onCreatePin);

  return (
    <section
      className="tq-search-pins"
      aria-label="Room search and pins"
      data-testid="room-search-pins-panel"
    >
      <form
        className="tq-search-form"
        aria-label="Authorized room search"
        onSubmit={onSubmitSearch}
      >
        <div className="tq-inspector-section-head">
          <h3 className="tq-inspector-section-title">Authorized room search</h3>
          {historyVisibleFromSeq > 0 ? (
            <span className="tq-meta-line" data-history-boundary-seq={historyVisibleFromSeq}>
              History boundary: seq #{historyVisibleFromSeq}+
            </span>
          ) : (
            <span className="tq-meta-line">Full room history</span>
          )}
        </div>

        <div className="tq-field">
          <label htmlFor={queryInputId}>Search messages and artifacts</label>
          <input
            id={queryInputId}
            type="search"
            className="tq-input"
            value={queryText}
            placeholder="Keywords in messages, artifact titles or body"
            onChange={(event) => onQueryTextChange(event.target.value)}
          />
        </div>

        <div className="tq-search-grid">
          <div className="tq-field">
            <label htmlFor={botFilterId}>Bot filter</label>
            {availableBots.length > 0 ? (
              <select
                id={botFilterId}
                className="tq-select"
                value={botFilter}
                onChange={(event) => onBotFilterChange(event.target.value)}
              >
                <option value="">All bots</option>
                {availableBots.map((bot) => (
                  <option key={bot.principal_id} value={bot.display_name}>
                    {bot.display_name}
                    {bot.handle ? ` (${bot.handle})` : ""}
                  </option>
                ))}
              </select>
            ) : (
              <input
                id={botFilterId}
                type="text"
                className="tq-input"
                value={botFilter}
                placeholder="Bot name or @handle"
                onChange={(event) => onBotFilterChange(event.target.value)}
              />
            )}
          </div>

          <div className="tq-field">
            <label htmlFor={fromUtcId}>From (UTC)</label>
            <input
              id={fromUtcId}
              type="text"
              className="tq-input"
              value={fromUtc}
              placeholder="2026-01-10 or ISO UTC"
              onChange={(event) => onFromUtcChange(event.target.value)}
            />
          </div>

          <div className="tq-field">
            <label htmlFor={toUtcId}>To (UTC)</label>
            <input
              id={toUtcId}
              type="text"
              className="tq-input"
              value={toUtc}
              placeholder="2026-01-16 or ISO UTC"
              onChange={(event) => onToUtcChange(event.target.value)}
            />
          </div>
        </div>

        {validationError ? (
          <div className="tq-error-alert" role="alert">
            {validationError}
          </div>
        ) : null}

        {searchError ? (
          <div className="tq-error-alert" role="alert">
            {searchError}
          </div>
        ) : null}

        <div className="tq-chip-row">
          <button
            type="submit"
            className="tq-button tq-button--primary"
            disabled={searchLoading}
            aria-busy={searchLoading || undefined}
          >
            {searchLoading ? "Searching…" : "Search room"}
          </button>
          <button type="button" className="tq-button" onClick={onResetSearch}>
            Clear filters
          </button>
        </div>

        {effectiveSearchResult ? (
          <div
            role="region"
            aria-label="Search results"
            data-testid="search-results-region"
          >
            <p className="tq-meta-line" role="status">
              {effectiveSearchResult.hits.length}{" "}
              {effectiveSearchResult.hits.length === 1 ? "authorized match" : "authorized matches"}
              {effectiveSearchResult.history_visible_from_seq > 0
                ? ` within your permitted history (seq #${effectiveSearchResult.history_visible_from_seq}+)`
                : ""}
            </p>
            {effectiveSearchResult.hits.length === 0 ? (
              <p className="tq-status-note">No authorized messages or artifacts matched.</p>
            ) : (
              <ul className="tq-inspector-list">
                {effectiveSearchResult.hits.map((hit) => {
                  const targetKind = hit.kind === "message" ? "contribution" : "artifact";
                  return (
                    <li
                      key={hit.hit_id}
                      className="tq-search-hit"
                      data-search-hit-id={hit.hit_id}
                      data-search-hit-kind={hit.kind}
                      data-search-hit-seq={hit.room_seq}
                    >
                      <div className="tq-inspector-section-head">
                        <strong>{hit.title}</strong>
                        <span className="tq-pin-scope-badge">
                          {hit.kind === "message" ? "Message" : "Artifact"} · #{hit.room_seq}
                        </span>
                      </div>
                      <p className="tq-status-note">{hit.snippet}</p>
                      <span className="tq-meta-line">
                        {hit.author_display_name ?? "Room record"} ·{" "}
                        {formatUtcTimestamp(hit.created_at)}
                      </span>
                      <div className="tq-chip-row">
                        {onJumpToTarget ? (
                          <button
                            type="button"
                            className="tq-button"
                            onClick={() =>
                              onJumpToTarget(targetKind, hit.entity_id, hit.room_seq)
                            }
                          >
                            Jump to item
                          </button>
                        ) : null}
                        {canCreatePin ? (
                          <button
                            type="button"
                            className="tq-button"
                            onClick={() =>
                              onPinItem("personal", targetKind, hit.entity_id, hit.title)
                            }
                          >
                            Pin personally
                          </button>
                        ) : null}
                        {canCreatePin && isOwner ? (
                          <button
                            type="button"
                            className="tq-button"
                            onClick={() =>
                              onPinItem("room", targetKind, hit.entity_id, hit.title)
                            }
                          >
                            Pin for room
                          </button>
                        ) : null}
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}

            {effectiveSearchResult.next_cursor && onSearch ? (
              <div style={{ marginTop: "8px" }}>
                <button
                  type="button"
                  className="tq-button"
                  onClick={() => onLoadMore(effectiveSearchResult.next_cursor!)}
                >
                  Load more results
                </button>
              </div>
            ) : null}
          </div>
        ) : null}
      </form>

      {activePinTarget && canCreatePin ? (
        <div className="tq-inspector-section" aria-label="Pin selected item">
          <div className="tq-inspector-section-head">
            <h3 className="tq-inspector-section-title">Pin selected item</h3>
            <span className="tq-meta-line">{activePinTarget.target_id}</span>
          </div>
          <div className="tq-field">
            <label htmlFor={pinLabelId}>Optional pin label</label>
            <input
              id={pinLabelId}
              type="text"
              className="tq-input"
              value={customPinLabel}
              placeholder={activePinTarget.label ?? "Brief pin label"}
              onChange={(event) => onCustomPinLabelChange(event.target.value)}
            />
          </div>
          <div className="tq-chip-row">
            <button
              type="button"
              className="tq-button"
              onClick={() =>
                onPinItem(
                  "personal",
                  activePinTarget.target_kind,
                  activePinTarget.target_id,
                  activePinTarget.label,
                )
              }
            >
              Add personal pin
            </button>
            {isOwner ? (
              <button
                type="button"
                className="tq-button tq-button--primary"
                onClick={() =>
                  onPinItem(
                    "room",
                    activePinTarget.target_kind,
                    activePinTarget.target_id,
                    activePinTarget.label,
                  )
                }
              >
                Add shared room pin
              </button>
            ) : (
              <span className="tq-meta-line">Only room owners can curate shared room pins.</span>
            )}
          </div>
        </div>
      ) : null}

      {pinsError ? (
        <div className="tq-error-alert" role="alert">
          {pinsError}
        </div>
      ) : null}

      <section
        className="tq-pins-group tq-pins-group--room"
        aria-labelledby="shared-room-pins-heading"
        data-pin-scope="room"
        aria-busy={pinsLoading || undefined}
      >
        <div className="tq-inspector-section-head">
          <h3 id="shared-room-pins-heading" className="tq-inspector-section-title">
            Shared room pins (Owner-curated)
          </h3>
          <span className="tq-pin-scope-badge tq-pin-scope-badge--room">
            Room · {visibleRoomPins.length}
          </span>
        </div>
        <p className="tq-status-note">
          {isOwner
            ? "Visible to authorized participants within their history boundary. You can curate shared pins as room owner."
            : "Curated by room owner and visible within your permitted history boundary."}
        </p>
        {visibleRoomPins.length === 0 ? (
          <p className="tq-status-note">No shared room pins visible.</p>
        ) : (
          <ul className="tq-inspector-list">
            {visibleRoomPins.map((pin) => (
              <li
                key={pin.pin_id}
                className="tq-pin-card"
                data-pin-id={pin.pin_id}
                data-pin-item-scope="room"
              >
                <div className="tq-inspector-section-head">
                  <strong>{pin.label || `${pin.target_kind} ${pin.target_id}`}</strong>
                  <span className="tq-pin-scope-badge tq-pin-scope-badge--room">
                    Shared room pin
                  </span>
                </div>
                <span className="tq-meta-line">
                  {pin.target_kind} · seq #{pin.target_seq} · {formatUtcTimestamp(pin.created_at)}
                </span>
                <div className="tq-chip-row">
                  {onJumpToTarget ? (
                    <button
                      type="button"
                      className="tq-button"
                      onClick={() =>
                        onJumpToTarget(pin.target_kind, pin.target_id, pin.target_seq)
                      }
                    >
                      Open
                    </button>
                  ) : null}
                  {isOwner && onRemovePin ? (
                    <button
                      type="button"
                      className="tq-button tq-button--danger"
                      onClick={() => void onRemovePin(pin.pin_id, "room")}
                    >
                      Unpin from room
                    </button>
                  ) : null}
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section
        className="tq-pins-group tq-pins-group--personal"
        aria-labelledby="personal-pins-heading"
        data-pin-scope="personal"
        aria-busy={pinsLoading || undefined}
      >
        <div className="tq-inspector-section-head">
          <h3 id="personal-pins-heading" className="tq-inspector-section-title">
            Personal pins (Private to you)
          </h3>
          <span className="tq-pin-scope-badge tq-pin-scope-badge--personal">
            Personal · {visiblePersonalPins.length}
          </span>
        </div>
        <p className="tq-status-note">
          Scoped exclusively to your account; other participants never see your personal pins.
        </p>
        {visiblePersonalPins.length === 0 ? (
          <p className="tq-status-note">No personal pins saved in this room.</p>
        ) : (
          <ul className="tq-inspector-list">
            {visiblePersonalPins.map((pin) => (
              <li
                key={pin.pin_id}
                className="tq-pin-card"
                data-pin-id={pin.pin_id}
                data-pin-item-scope="personal"
              >
                <div className="tq-inspector-section-head">
                  <strong>{pin.label || `${pin.target_kind} ${pin.target_id}`}</strong>
                  <span className="tq-pin-scope-badge tq-pin-scope-badge--personal">
                    Personal pin
                  </span>
                </div>
                <span className="tq-meta-line">
                  {pin.target_kind} · seq #{pin.target_seq} · {formatUtcTimestamp(pin.created_at)}
                </span>
                <div className="tq-chip-row">
                  {onJumpToTarget ? (
                    <button
                      type="button"
                      className="tq-button"
                      onClick={() =>
                        onJumpToTarget(pin.target_kind, pin.target_id, pin.target_seq)
                      }
                    >
                      Open
                    </button>
                  ) : null}
                  {onRemovePin ? (
                    <button
                      type="button"
                      className="tq-button tq-button--danger"
                      onClick={() => void onRemovePin(pin.pin_id, "personal")}
                    >
                      Remove personal pin
                    </button>
                  ) : null}
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>
    </section>
  );
}

export function RoomSearchPinsPanel(props: RoomSearchPinsPanelProps) {
  const queryInputId = useId();
  const botFilterId = useId();
  const fromUtcId = useId();
  const toUtcId = useId();
  const pinLabelId = useId();

  const [queryText, setQueryText] = useState("");
  const [botFilter, setBotFilter] = useState("");
  const [fromUtc, setFromUtc] = useState("");
  const [toUtc, setToUtc] = useState("");
  const [submittedLocalFilter, setSubmittedLocalFilter] = useState<SearchPanelQuery | null>(null);
  const [validationError, setValidationError] = useState<string | null>(null);
  const [customPinLabel, setCustomPinLabel] = useState("");

  const handleSubmitSearch = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    const fromMs = parseDateBoundMs(fromUtc, false);
    const toMs = parseDateBoundMs(toUtc, true);
    if (fromUtc.trim() && fromMs === null) {
      setValidationError("Enter a valid UTC start date or ISO-8601 timestamp.");
      return;
    }
    if (toUtc.trim() && toMs === null) {
      setValidationError("Enter a valid UTC end date or ISO-8601 timestamp.");
      return;
    }
    if (fromMs !== null && toMs !== null && fromMs > toMs) {
      setValidationError("UTC start date must be earlier than or equal to UTC end date.");
      return;
    }

    setValidationError(null);
    const nextQuery: SearchPanelQuery = {
      q: queryText.trim(),
      ...(botFilter.trim() ? { bot_name: botFilter.trim() } : {}),
      ...(normalizeUtcBound(fromUtc, false) ? { from_utc: normalizeUtcBound(fromUtc, false) } : {}),
      ...(normalizeUtcBound(toUtc, true) ? { to_utc: normalizeUtcBound(toUtc, true) } : {}),
    };

    if (props.onSearch) {
      void props.onSearch(nextQuery);
    } else {
      setSubmittedLocalFilter(nextQuery);
    }
  };

  const handleResetSearch = () => {
    setQueryText("");
    setBotFilter("");
    setFromUtc("");
    setToUtc("");
    setValidationError(null);
    setSubmittedLocalFilter(null);
    props.onClearSearch?.();
  };

  const handleLoadMore = (cursor: string) => {
    if (!props.onSearch) {
      return;
    }
    void props.onSearch({
      q: queryText.trim(),
      ...(botFilter.trim() ? { bot_name: botFilter.trim() } : {}),
      ...(normalizeUtcBound(fromUtc, false) ? { from_utc: normalizeUtcBound(fromUtc, false) } : {}),
      ...(normalizeUtcBound(toUtc, true) ? { to_utc: normalizeUtcBound(toUtc, true) } : {}),
      cursor,
    });
  };

  const handlePinItem = (
    scope: PinPanelScope,
    targetKind: "contribution" | "artifact",
    targetId: string,
    defaultLabel?: string,
  ) => {
    if (!props.onCreatePin) {
      return;
    }
    if (scope === "room" && props.currentUserRole !== "owner") {
      return;
    }
    const labelToUse = customPinLabel.trim() || defaultLabel || null;
    void props.onCreatePin(buildPinCreateInput(scope, targetKind, targetId, labelToUse));
    if (customPinLabel.trim()) {
      setCustomPinLabel("");
    }
  };

  return (
    <RoomSearchPinsPanelView
      {...props}
      queryInputId={queryInputId}
      botFilterId={botFilterId}
      fromUtcId={fromUtcId}
      toUtcId={toUtcId}
      pinLabelId={pinLabelId}
      queryText={queryText}
      botFilter={botFilter}
      fromUtc={fromUtc}
      toUtc={toUtc}
      customPinLabel={customPinLabel}
      submittedLocalFilter={submittedLocalFilter}
      validationError={validationError}
      onQueryTextChange={setQueryText}
      onBotFilterChange={setBotFilter}
      onFromUtcChange={setFromUtc}
      onToUtcChange={setToUtc}
      onCustomPinLabelChange={setCustomPinLabel}
      onSubmitSearch={handleSubmitSearch}
      onResetSearch={handleResetSearch}
      onLoadMore={handleLoadMore}
      onPinItem={handlePinItem}
    />
  );
}
