import { useEffect, useId, useRef, useState } from "react";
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
  readonly initialSuccessfulQuery?: SearchPanelQuery | null;
  readonly onBeginSearchEpoch?: () => number;
  readonly onSuccessfulQueryChange?: (query: SearchPanelQuery | null, epoch?: number) => void;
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
  readonly canJumpToTarget?: (
    targetKind: "contribution" | "artifact",
    targetId: string,
  ) => boolean;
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
  readonly successfulQuery: SearchPanelQuery | null;
  readonly validationError: string | null;
  readonly localSearchPending: boolean;
  readonly localSearchError: string | null;
  readonly localPinPending: boolean;
  readonly localPinError: string | null;
  readonly onQueryTextChange: (value: string) => void;
  readonly onBotFilterChange: (value: string) => void;
  readonly onFromUtcChange: (value: string) => void;
  readonly onToUtcChange: (value: string) => void;
  readonly onCustomPinLabelChange: (value: string) => void;
  readonly onSubmitSearch: FormEventHandler<HTMLElement>;
  readonly onResetSearch: () => void;
  readonly onLoadMore: (cursor: string) => void;
  readonly onPinSearchHit: (
    scope: PinPanelScope,
    targetKind: "contribution" | "artifact",
    targetId: string,
    hitTitle: string,
  ) => void;
  readonly onPinActiveTarget: (
    scope: PinPanelScope,
    targetKind: "contribution" | "artifact",
    targetId: string,
    defaultLabel?: string,
  ) => void;
  readonly onRequestRemovePin: (pinId: string, scope: PinPanelScope) => void;
}

const MAX_SEARCH_QUERY_LEN = 200;
const MAX_BOT_NAME_LEN = 120;
const MAX_PIN_LABEL_LEN = 120;
const UTC_DATE_ONLY_RE = /^(\d{4})-(\d{2})-(\d{2})$/;
const UTC_ISO_Z_RE = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?Z$/;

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

function isValidCalendarDate(year: number, month: number, day: number): boolean {
  if (month < 1 || month > 12 || day < 1 || day > 31) {
    return false;
  }
  const check = new Date(Date.UTC(year, month - 1, day));
  return (
    check.getUTCFullYear() === year &&
    check.getUTCMonth() === month - 1 &&
    check.getUTCDate() === day
  );
}

interface ParsedUtcBound {
  readonly ms: number;
  readonly wireIso: string;
}

function parseStrictUtcBound(raw: string, isEndOfDay: boolean): ParsedUtcBound | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }
  const dateOnly = UTC_DATE_ONLY_RE.exec(trimmed);
  if (dateOnly) {
    const year = Number(dateOnly[1]);
    const month = Number(dateOnly[2]);
    const day = Number(dateOnly[3]);
    if (!isValidCalendarDate(year, month, day)) {
      return null;
    }
    const wireIso = isEndOfDay
      ? `${trimmed}T23:59:59.999Z`
      : `${trimmed}T00:00:00.000Z`;
    const ms = Date.parse(wireIso);
    return Number.isFinite(ms) ? { ms, wireIso } : null;
  }

  const isoMatch = UTC_ISO_Z_RE.exec(trimmed);
  if (!isoMatch) {
    return null;
  }
  const year = Number(isoMatch[1]);
  const month = Number(isoMatch[2]);
  const day = Number(isoMatch[3]);
  const hour = Number(isoMatch[4]);
  const minute = Number(isoMatch[5]);
  const second = Number(isoMatch[6]);
  if (
    !isValidCalendarDate(year, month, day) ||
    hour > 23 ||
    minute > 59 ||
    second > 59
  ) {
    return null;
  }
  const ms = Date.parse(trimmed);
  return Number.isFinite(ms) ? { ms, wireIso: trimmed } : null;
}

function clampPinLabel(raw: string | null | undefined): string | null {
  if (!raw) {
    return null;
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }
  return trimmed.length <= MAX_PIN_LABEL_LEN ? trimmed : trimmed.slice(0, MAX_PIN_LABEL_LEN);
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
  canJumpToTarget,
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
  successfulQuery,
  validationError,
  localSearchPending,
  localSearchError,
  localPinPending,
  localPinError,
  onQueryTextChange,
  onBotFilterChange,
  onFromUtcChange,
  onToUtcChange,
  onCustomPinLabelChange,
  onSubmitSearch,
  onResetSearch,
  onLoadMore,
  onPinSearchHit,
  onPinActiveTarget,
  onRequestRemovePin,
}: RoomSearchPinsPanelViewProps) {
  const isOwner = currentUserRole === "owner" && currentPrincipalId !== null;
  const hasResolvedPrincipal = currentPrincipalId !== null;

  const visibleRoomPins = roomPins.filter(
    (pin) =>
      pin.room_id === roomId &&
      pin.scope === "room" &&
      pin.target_seq >= historyVisibleFromSeq,
  );

  // Strict privacy invariant (F01): never display personal pins when principal is unresolved.
  const visiblePersonalPins = hasResolvedPrincipal
    ? personalPins.filter(
        (pin) =>
          pin.room_id === roomId &&
          pin.scope === "personal" &&
          pin.target_seq >= historyVisibleFromSeq &&
          pin.created_by_principal_id === currentPrincipalId,
      )
    : [];

  // Strict room isolation (F02): discard stale search results from other rooms.
  const roomMatchedResult =
    searchResult && searchResult.room_id === roomId ? searchResult : null;

  const effectiveBoundary = roomMatchedResult
    ? Math.max(historyVisibleFromSeq, roomMatchedResult.history_visible_from_seq)
    : historyVisibleFromSeq;

  const boundedHits: readonly SearchPanelHit[] = roomMatchedResult
    ? roomMatchedResult.hits.filter((hit) => hit.room_seq >= effectiveBoundary)
    : [];

  const isSearching = searchLoading || localSearchPending;
  const displayedSearchError = searchError ?? localSearchError;
  const displayedPinError = pinsError ?? localPinError;
  const canCreatePersonalPin = Boolean(onCreatePin) && hasResolvedPrincipal;
  const canCreateRoomPin = Boolean(onCreatePin) && isOwner;

  // Pagination stays locked strictly to the last SUCCESSFUL query (F09).
  const canPaginate =
    Boolean(roomMatchedResult?.next_cursor) &&
    Boolean(onSearch) &&
    successfulQuery !== null &&
    roomMatchedResult?.query === successfulQuery.q &&
    !isSearching;

  const isTargetJumpable = (
    targetKind: "contribution" | "artifact",
    targetId: string,
  ): boolean => {
    if (!onJumpToTarget) {
      return false;
    }
    return canJumpToTarget ? canJumpToTarget(targetKind, targetId) : true;
  };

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
            maxLength={MAX_SEARCH_QUERY_LEN}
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
                maxLength={MAX_BOT_NAME_LEN}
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
              placeholder="YYYY-MM-DD or ISO UTC (Z)"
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
              placeholder="YYYY-MM-DD or ISO UTC (Z)"
              onChange={(event) => onToUtcChange(event.target.value)}
            />
          </div>
        </div>

        {validationError ? (
          <div className="tq-error-alert" role="alert">
            {validationError}
          </div>
        ) : null}

        {displayedSearchError ? (
          <div className="tq-error-alert" role="alert">
            {displayedSearchError}
          </div>
        ) : null}

        <div className="tq-chip-row">
          <button
            type="submit"
            className="tq-button tq-button--primary"
            disabled={isSearching || !onSearch}
            aria-busy={isSearching || undefined}
          >
            {isSearching ? "Searching…" : "Search room"}
          </button>
          <button type="button" className="tq-button" onClick={onResetSearch}>
            Clear filters
          </button>
        </div>

        {roomMatchedResult ? (
          <div
            role="region"
            aria-label="Search results"
            data-testid="search-results-region"
          >
            <p className="tq-meta-line" role="status">
              {boundedHits.length}{" "}
              {boundedHits.length === 1 ? "authorized match" : "authorized matches"}
              {effectiveBoundary > 0
                ? ` within your permitted history (seq #${effectiveBoundary}+)`
                : ""}
            </p>
            {boundedHits.length === 0 ? (
              <p className="tq-status-note">No authorized messages or artifacts matched.</p>
            ) : (
              <ul className="tq-inspector-list">
                {boundedHits.map((hit) => {
                  const targetKind = hit.kind === "message" ? "contribution" : "artifact";
                  const canJump = isTargetJumpable(targetKind, hit.entity_id);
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
                        {canJump ? (
                          <button
                            type="button"
                            className="tq-button"
                            onClick={() =>
                              onJumpToTarget?.(targetKind, hit.entity_id, hit.room_seq)
                            }
                          >
                            Jump to item
                          </button>
                        ) : null}
                        {canCreatePersonalPin ? (
                          <button
                            type="button"
                            className="tq-button"
                            disabled={localPinPending}
                            onClick={() =>
                              onPinSearchHit("personal", targetKind, hit.entity_id, hit.title)
                            }
                          >
                            Pin personally
                          </button>
                        ) : null}
                        {canCreateRoomPin ? (
                          <button
                            type="button"
                            className="tq-button"
                            disabled={localPinPending}
                            onClick={() =>
                              onPinSearchHit("room", targetKind, hit.entity_id, hit.title)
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

            {roomMatchedResult.next_cursor && onSearch ? (
              <div style={{ marginTop: "8px" }}>
                <button
                  type="button"
                  className="tq-button"
                  disabled={!canPaginate}
                  onClick={() => onLoadMore(roomMatchedResult.next_cursor!)}
                >
                  Load more results
                </button>
              </div>
            ) : null}
          </div>
        ) : null}
      </form>

      {activePinTarget && canCreatePersonalPin ? (
        <div className="tq-inspector-section" role="region" aria-label="Pin selected item">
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
              maxLength={MAX_PIN_LABEL_LEN}
              placeholder={activePinTarget.label ?? "Brief pin label"}
              onChange={(event) => onCustomPinLabelChange(event.target.value)}
            />
          </div>
          <div className="tq-chip-row">
            <button
              type="button"
              className="tq-button"
              disabled={localPinPending}
              onClick={() =>
                onPinActiveTarget(
                  "personal",
                  activePinTarget.target_kind,
                  activePinTarget.target_id,
                  activePinTarget.label,
                )
              }
            >
              Add personal pin
            </button>
            {canCreateRoomPin ? (
              <button
                type="button"
                className="tq-button tq-button--primary"
                disabled={localPinPending}
                onClick={() =>
                  onPinActiveTarget(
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

      {displayedPinError ? (
        <div className="tq-error-alert" role="alert">
          {displayedPinError}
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
            {visibleRoomPins.map((pin) => {
              const canJump = isTargetJumpable(pin.target_kind, pin.target_id);
              return (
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
                    {canJump ? (
                      <button
                        type="button"
                        className="tq-button"
                        onClick={() =>
                          onJumpToTarget?.(pin.target_kind, pin.target_id, pin.target_seq)
                        }
                      >
                        Open
                      </button>
                    ) : null}
                    {isOwner && onRemovePin ? (
                      <button
                        type="button"
                        className="tq-button tq-button--danger"
                        disabled={localPinPending}
                        onClick={() => onRequestRemovePin(pin.pin_id, "room")}
                      >
                        Unpin from room
                      </button>
                    ) : null}
                  </div>
                </li>
              );
            })}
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
          {hasResolvedPrincipal
            ? "Scoped exclusively to your account; other participants never see your personal pins."
            : "Personal pins are withheld until your session identity is resolved."}
        </p>
        {!hasResolvedPrincipal ? null : visiblePersonalPins.length === 0 ? (
          <p className="tq-status-note">No personal pins saved in this room.</p>
        ) : (
          <ul className="tq-inspector-list">
            {visiblePersonalPins.map((pin) => {
              const canJump = isTargetJumpable(pin.target_kind, pin.target_id);
              return (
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
                    {canJump ? (
                      <button
                        type="button"
                        className="tq-button"
                        onClick={() =>
                          onJumpToTarget?.(pin.target_kind, pin.target_id, pin.target_seq)
                        }
                      >
                        Open
                      </button>
                    ) : null}
                    {onRemovePin ? (
                      <button
                        type="button"
                        className="tq-button tq-button--danger"
                        disabled={localPinPending}
                        onClick={() => onRequestRemovePin(pin.pin_id, "personal")}
                      >
                        Remove personal pin
                      </button>
                    ) : null}
                  </div>
                </li>
              );
            })}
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

  const [queryText, setQueryText] = useState(props.initialSuccessfulQuery?.q ?? "");
  const [botFilter, setBotFilter] = useState(props.initialSuccessfulQuery?.bot_name ?? "");
  const [fromUtc, setFromUtc] = useState(props.initialSuccessfulQuery?.from_utc ?? "");
  const [toUtc, setToUtc] = useState(props.initialSuccessfulQuery?.to_utc ?? "");
  const [customPinLabel, setCustomPinLabel] = useState("");
  const [successfulQuery, setSuccessfulQuery] = useState<SearchPanelQuery | null>(
    props.initialSuccessfulQuery ?? null,
  );
  const [validationError, setValidationError] = useState<string | null>(null);
  const [localSearchPending, setLocalSearchPending] = useState(false);
  const [localSearchError, setLocalSearchError] = useState<string | null>(null);
  const [localPinPending, setLocalPinPending] = useState(false);
  const [localPinError, setLocalPinError] = useState<string | null>(null);

  // Independent operation epochs for search vs. pin mutations (F30).
  const isMountedRef = useRef(true);
  const searchEpochRef = useRef(0);
  const pinEpochRef = useRef(0);
  const prevScopeRef = useRef<{ readonly roomId: string; readonly principalId: string | null }>({
    roomId: props.roomId,
    principalId: props.currentPrincipalId,
  });
  const prevTargetIdRef = useRef(props.activePinTarget?.target_id ?? null);

  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (props.initialSuccessfulQuery !== undefined) {
      setSuccessfulQuery(props.initialSuccessfulQuery);
    }
  }, [props.initialSuccessfulQuery]);

  // Reset all drafts, queries, and in-flight epochs on room OR principal transitions (F02, F06, F32).
  useEffect(() => {
    if (
      prevScopeRef.current.roomId !== props.roomId ||
      prevScopeRef.current.principalId !== props.currentPrincipalId
    ) {
      prevScopeRef.current = {
        roomId: props.roomId,
        principalId: props.currentPrincipalId,
      };
      searchEpochRef.current += 1;
      pinEpochRef.current += 1;
      const resetEpoch = props.onBeginSearchEpoch?.();
      setQueryText("");
      setBotFilter("");
      setFromUtc("");
      setToUtc("");
      setCustomPinLabel("");
      setSuccessfulQuery(null);
      props.onSuccessfulQueryChange?.(null, resetEpoch);
      setValidationError(null);
      setLocalSearchPending(false);
      setLocalSearchError(null);
      setLocalPinPending(false);
      setLocalPinError(null);
    }
  }, [props.currentPrincipalId, props.roomId]);

  useEffect(() => {
    const nextTargetId = props.activePinTarget?.target_id ?? null;
    if (prevTargetIdRef.current !== nextTargetId) {
      prevTargetIdRef.current = nextTargetId;
      setCustomPinLabel("");
    }
  }, [props.activePinTarget?.target_id]);

  const executeSearch = (nextQuery: SearchPanelQuery, recordAsBaseQuery: boolean) => {
    if (!props.onSearch) {
      return;
    }
    const opEpoch = (searchEpochRef.current += 1);
    const workspaceEpoch = recordAsBaseQuery ? props.onBeginSearchEpoch?.() : undefined;
    setLocalSearchPending(true);
    setLocalSearchError(null);
    void (async () => {
      try {
        await props.onSearch?.(nextQuery);
        // Only bind pagination to the new query after it actually succeeds (F09, F31, F37).
        if (searchEpochRef.current === opEpoch && recordAsBaseQuery) {
          const baseQuery: SearchPanelQuery = {
            q: nextQuery.q,
            ...(nextQuery.bot_name ? { bot_name: nextQuery.bot_name } : {}),
            ...(nextQuery.from_utc ? { from_utc: nextQuery.from_utc } : {}),
            ...(nextQuery.to_utc ? { to_utc: nextQuery.to_utc } : {}),
          };
          if (isMountedRef.current) {
            setSuccessfulQuery(baseQuery);
          }
          props.onSuccessfulQueryChange?.(baseQuery, workspaceEpoch);
        }
      } catch (error: unknown) {
        if (isMountedRef.current && searchEpochRef.current === opEpoch) {
          setLocalSearchError(
            error instanceof Error && error.message.trim()
              ? error.message
              : "Room search could not be completed.",
          );
        }
      } finally {
        if (isMountedRef.current && searchEpochRef.current === opEpoch) {
          setLocalSearchPending(false);
        }
      }
    })();
  };

  const handleSubmitSearch = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    const trimmedQ = queryText.trim();
    if (trimmedQ.length < 1 || trimmedQ.length > MAX_SEARCH_QUERY_LEN) {
      setValidationError(
        `Enter a search query between 1 and ${MAX_SEARCH_QUERY_LEN} characters.`,
      );
      return;
    }
    const trimmedBot = botFilter.trim();
    if (trimmedBot.length > MAX_BOT_NAME_LEN) {
      setValidationError(`Bot filter must be at most ${MAX_BOT_NAME_LEN} characters.`);
      return;
    }
    const parsedFrom = fromUtc.trim() ? parseStrictUtcBound(fromUtc, false) : null;
    const parsedTo = toUtc.trim() ? parseStrictUtcBound(toUtc, true) : null;
    if (fromUtc.trim() && parsedFrom === null) {
      setValidationError(
        "Enter a valid UTC start date (YYYY-MM-DD) or RFC 3339 UTC timestamp ending in Z.",
      );
      return;
    }
    if (toUtc.trim() && parsedTo === null) {
      setValidationError(
        "Enter a valid UTC end date (YYYY-MM-DD) or RFC 3339 UTC timestamp ending in Z.",
      );
      return;
    }
    if (parsedFrom !== null && parsedTo !== null && parsedFrom.ms > parsedTo.ms) {
      setValidationError("UTC start date must be earlier than or equal to UTC end date.");
      return;
    }

    setValidationError(null);
    const validatedQuery: SearchPanelQuery = {
      q: trimmedQ,
      ...(trimmedBot ? { bot_name: trimmedBot } : {}),
      ...(parsedFrom ? { from_utc: parsedFrom.wireIso } : {}),
      ...(parsedTo ? { to_utc: parsedTo.wireIso } : {}),
    };
    executeSearch(validatedQuery, true);
  };

  const handleResetSearch = () => {
    // Only invalidate search epoch; never cancel an active pin mutation cleanup (F30, F37).
    searchEpochRef.current += 1;
    const clearEpoch = props.onBeginSearchEpoch?.();
    setQueryText("");
    setBotFilter("");
    setFromUtc("");
    setToUtc("");
    setSuccessfulQuery(null);
    props.onSuccessfulQueryChange?.(null, clearEpoch);
    setValidationError(null);
    setLocalSearchPending(false);
    setLocalSearchError(null);
    props.onClearSearch?.();
  };

  const handleLoadMore = (cursor: string) => {
    if (!successfulQuery || localSearchPending || props.searchLoading) {
      return;
    }
    executeSearch(
      {
        ...successfulQuery,
        cursor,
      },
      false,
    );
  };

  const executePinCreate = (
    scope: PinPanelScope,
    targetKind: "contribution" | "artifact",
    targetId: string,
    label: string | null,
    clearDraftOnSuccess: boolean,
  ) => {
    if (!props.onCreatePin || props.currentPrincipalId === null || localPinPending) {
      return;
    }
    if (scope === "room" && props.currentUserRole !== "owner") {
      return;
    }
    const opEpoch = pinEpochRef.current;
    setLocalPinPending(true);
    setLocalPinError(null);
    void (async () => {
      try {
        await props.onCreatePin?.(buildPinCreateInput(scope, targetKind, targetId, label));
        if (pinEpochRef.current === opEpoch && clearDraftOnSuccess) {
          setCustomPinLabel("");
        }
      } catch (error: unknown) {
        if (pinEpochRef.current === opEpoch) {
          setLocalPinError(
            error instanceof Error && error.message.trim()
              ? error.message
              : "Could not save pin.",
          );
        }
      } finally {
        if (pinEpochRef.current === opEpoch) {
          setLocalPinPending(false);
        }
      }
    })();
  };

  const handlePinSearchHit = (
    scope: PinPanelScope,
    targetKind: "contribution" | "artifact",
    targetId: string,
    hitTitle: string,
  ) => {
    executePinCreate(scope, targetKind, targetId, clampPinLabel(hitTitle), false);
  };

  const handlePinActiveTarget = (
    scope: PinPanelScope,
    targetKind: "contribution" | "artifact",
    targetId: string,
    defaultLabel?: string,
  ) => {
    const trimmedCustom = customPinLabel.trim();
    if (trimmedCustom.length > MAX_PIN_LABEL_LEN) {
      setLocalPinError(`Pin label must be at most ${MAX_PIN_LABEL_LEN} characters.`);
      return;
    }
    const resolvedLabel = trimmedCustom || clampPinLabel(defaultLabel);
    executePinCreate(scope, targetKind, targetId, resolvedLabel, trimmedCustom.length > 0);
  };

  const handleRequestRemovePin = (pinId: string, scope: PinPanelScope) => {
    if (!props.onRemovePin || props.currentPrincipalId === null || localPinPending) {
      return;
    }
    if (scope === "room" && props.currentUserRole !== "owner") {
      return;
    }
    const opEpoch = pinEpochRef.current;
    setLocalPinPending(true);
    setLocalPinError(null);
    void (async () => {
      try {
        await props.onRemovePin?.(pinId, scope);
      } catch (error: unknown) {
        if (pinEpochRef.current === opEpoch) {
          setLocalPinError(
            error instanceof Error && error.message.trim()
              ? error.message
              : "Could not remove pin.",
          );
        }
      } finally {
        if (pinEpochRef.current === opEpoch) {
          setLocalPinPending(false);
        }
      }
    })();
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
      successfulQuery={successfulQuery}
      validationError={validationError}
      localSearchPending={localSearchPending}
      localSearchError={localSearchError}
      localPinPending={localPinPending}
      localPinError={localPinError}
      onQueryTextChange={setQueryText}
      onBotFilterChange={setBotFilter}
      onFromUtcChange={setFromUtc}
      onToUtcChange={setToUtc}
      onCustomPinLabelChange={setCustomPinLabel}
      onSubmitSearch={handleSubmitSearch}
      onResetSearch={handleResetSearch}
      onLoadMore={handleLoadMore}
      onPinSearchHit={handlePinSearchHit}
      onPinActiveTarget={handlePinActiveTarget}
      onRequestRemovePin={handleRequestRemovePin}
    />
  );
}
