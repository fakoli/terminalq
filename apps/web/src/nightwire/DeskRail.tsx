import { useCallback, useId, useRef, useState } from "react";
import type { KeyboardEvent } from "react";

export type DeskRailActivityStatus =
  | "ready"
  | "reading"
  | "dissent"
  | "watching"
  | "awaiting_approval"
  | "paused"
  | "unavailable";

export interface DeskRailParticipant {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly role: "owner" | "member" | "bot";
  readonly specialty?: string | null;
  readonly status: "active" | "invited" | "removed";
  readonly callsign?: string;
  readonly mark?: string;
  readonly activity?: string | null;
  readonly activity_status?: DeskRailActivityStatus;
}

export interface DeskRailRoomSummary {
  readonly room_id: string;
  readonly title: string;
  readonly profile?: "night_wire" | "general";
  readonly room_kind?: "persistent" | "temporary";
  readonly room_status?: "active" | "archived" | "expired";
  readonly unread_count?: number;
  readonly has_draft?: boolean;
}

export interface DeskRailProps {
  /** Authoritative room participants (specialist bots are rendered as agent rows). */
  readonly participants: readonly DeskRailParticipant[];
  /** Server-reported full thread dispatch count rendered on the `ALL DISPATCHES` row. */
  readonly filedCount: number;
  /** Optional server-reported specialist count; defaults to the visible bot roster length. */
  readonly agentCount?: number;
  /** Currently selected specialist `principal_id` for presentation-only filtering, or `null` for all. */
  readonly selectedAgentId: string | null;
  /** Presentation-only filter callback (`null` selects `ALL DISPATCHES`). */
  readonly onSelectAgent: (principalId: string | null) => void;
  /** Public session identifier rendered in the pinned `SESSION` footer. */
  readonly sessionId: string;
  /** RFC 3339 / ISO-8601 timestamp formatted statically as `opened HH:MM UTC`. */
  readonly openedAt: string;
  /** True while the desk is actively convening or re-briefing. */
  readonly isConvening?: boolean;
  /** True while initial desk data is loading. */
  readonly loading?: boolean;
  /** Optional multi-room list enabling the Night Wire v2 `DESK` / `ROOMS` dual-mode rail. */
  readonly rooms?: readonly DeskRailRoomSummary[];
  /** Currently active room ID highlighted in the `ROOMS` tab. */
  readonly activeRoomId?: string | null;
  /** Callback to switch active room from the `ROOMS` tab. */
  readonly onSelectRoom?: (roomId: string) => void;
  /** Optional callback to open the `+ NEW` room creation dialog (rendered strictly outside `tablist`). */
  readonly onOpenCreateRoom?: () => void;
  /** Optional split `SPEC` callback opening the `BOT SPEC` inspector separate from chat filtering. */
  readonly onInspectBotSpec?: (principalId: string) => void;
  /** Currently inspected bot principal ID for `aria-pressed` state on split `SPEC` buttons. */
  readonly inspectedBotPrincipalId?: string | null;
  /** Optional controlled rail tab (`desk` or `rooms`). */
  readonly activeRailTab?: "desk" | "rooms";
  /** Optional callback when the rail tab switches between `desk` and `rooms`. */
  readonly onSelectRailTab?: (tab: "desk" | "rooms") => void;
}

// Local UTC formatter matching Masthead.tsx semantics. Masthead.tsx is outside T608 scope,
// and transport-boundary.test.ts forbids component imports of non-component exports from
// presentation-component modules or from modules importing src/api/*.
const RFC3339_UTC_PATTERN =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d{1,9})?)?(Z|[+-]\d{2}:\d{2})$/;

function formatSessionOpenedUtc(openedAt: string): {
  readonly label: string;
  readonly dateTime?: string;
} {
  const trimmed = openedAt.trim();
  const match = RFC3339_UTC_PATTERN.exec(trimmed);
  if (!match) {
    return { label: "opened — UTC" };
  }
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = match[6] === undefined ? 0 : Number(match[6]);
  const offset = match[7]!;
  const offsetHour = offset === "Z" ? 0 : Number(offset.slice(1, 3));
  const offsetMinute = offset === "Z" ? 0 : Number(offset.slice(4, 6));
  const calendarCheck = new Date(Date.UTC(year, month - 1, day));
  const epochMs = Date.parse(trimmed);
  if (
    month < 1 ||
    month > 12 ||
    day < 1 ||
    day > 31 ||
    hour > 23 ||
    minute > 59 ||
    second > 59 ||
    offsetHour > 23 ||
    offsetMinute > 59 ||
    calendarCheck.getUTCFullYear() !== year ||
    calendarCheck.getUTCMonth() !== month - 1 ||
    calendarCheck.getUTCDate() !== day ||
    !Number.isFinite(epochMs)
  ) {
    return { label: "opened — UTC" };
  }
  const parsed = new Date(epochMs);
  const hh = String(parsed.getUTCHours()).padStart(2, "0");
  const mm = String(parsed.getUTCMinutes()).padStart(2, "0");
  return { label: `opened ${hh}:${mm} UTC`, dateTime: trimmed };
}

function resolveActivityStatus(
  participant: DeskRailParticipant,
  isConvening: boolean,
): DeskRailActivityStatus {
  if (isConvening) {
    return "reading";
  }
  if (participant.activity_status) {
    return participant.activity_status;
  }
  return participant.status === "active" ? "ready" : "watching";
}

function dotClassForStatus(status: DeskRailActivityStatus): string {
  switch (status) {
    case "ready":
      return "nightwire-dot-ready";
    case "reading":
    case "awaiting_approval":
      return "nightwire-dot-reading";
    case "dissent":
      return "nightwire-dot-dissent";
    case "watching":
    case "paused":
    case "unavailable":
      return "nightwire-dot-watching";
  }
}

function statusWording(status: DeskRailActivityStatus): string {
  switch (status) {
    case "ready":
      return "ready";
    case "reading":
      return "reading";
    case "dissent":
      return "dissent";
    case "watching":
      return "watching";
    case "awaiting_approval":
      return "awaiting approval";
    case "paused":
      return "paused";
    case "unavailable":
      return "unavailable";
  }
}

function resolveCallsign(participant: DeskRailParticipant): string {
  const source = participant.callsign?.trim() || participant.display_name.trim() || "AGENT";
  return source.toUpperCase();
}

function resolveLetterMark(participant: DeskRailParticipant, callsign: string): string {
  const explicit = participant.mark?.trim();
  if (explicit) {
    return explicit;
  }
  return callsign.slice(0, 1);
}

function resolveRoleLabel(participant: DeskRailParticipant): string {
  const specialty = participant.specialty?.trim();
  if (specialty) {
    return specialty;
  }
  return participant.role;
}

function resolveActivityText(
  participant: DeskRailParticipant,
  status: DeskRailActivityStatus,
  isConvening: boolean,
): string {
  if (isConvening) {
    return "reading…";
  }
  const explicit = participant.activity?.trim();
  if (explicit) {
    return explicit;
  }
  return statusWording(status);
}

interface DeskRailViewProps extends DeskRailProps {
  readonly railBaseId: string;
  readonly uncontrolledRailTab: "desk" | "rooms" | null;
  readonly onUncontrolledRailTabChange: (tab: "desk" | "rooms") => void;
  readonly onRailTabButtonRef: (tab: "desk" | "rooms", element: HTMLButtonElement | null) => void;
  readonly onFocusRailTab: (tab: "desk" | "rooms") => void;
}

function DeskRailView({
  railBaseId,
  uncontrolledRailTab,
  onUncontrolledRailTabChange,
  onRailTabButtonRef,
  onFocusRailTab,
  participants,
  filedCount,
  agentCount,
  selectedAgentId,
  onSelectAgent,
  sessionId,
  openedAt,
  isConvening = false,
  loading = false,
  rooms,
  activeRoomId = null,
  onSelectRoom,
  onOpenCreateRoom,
  onInspectBotSpec,
  inspectedBotPrincipalId = null,
  activeRailTab,
  onSelectRailTab,
}: DeskRailViewProps) {
  const agents = participants.filter(
    (participant) => participant.kind === "bot" && participant.status !== "removed",
  );

  const displayedAgentCount =
    agentCount !== undefined && Number.isSafeInteger(agentCount) && agentCount >= 0
      ? agentCount
      : agents.length;

  const activeAgentId =
    selectedAgentId !== null &&
    agents.some((agent) => agent.principal_id === selectedAgentId)
      ? selectedAgentId
      : null;

  const isAllSelected = activeAgentId === null;
  const safeFiledCount = Number.isSafeInteger(filedCount) && filedCount >= 0 ? filedCount : 0;

  const normalizedSessionId = sessionId.trim() || "—";
  const { label: openedLabel, dateTime: openedDateTime } = formatSessionOpenedUtc(openedAt);

  const showDualModeTabs = rooms !== undefined || onOpenCreateRoom !== undefined;
  const roomList = rooms ?? [];
  const defaultRailTab: "desk" | "rooms" =
    !loading && agents.length === 0 && roomList.length > 0 ? "rooms" : "desk";
  const resolvedRailTab = showDualModeTabs
    ? (activeRailTab ?? uncontrolledRailTab ?? defaultRailTab)
    : "desk";

  const handleChooseRailTab = (nextTab: "desk" | "rooms") => {
    if (onSelectRailTab) {
      onSelectRailTab(nextTab);
    } else {
      onUncontrolledRailTabChange(nextTab);
    }
  };

  const handleRailTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    let nextTab: "desk" | "rooms" | null = null;
    if (
      event.key === "ArrowRight" ||
      event.key === "ArrowLeft" ||
      event.key === "ArrowDown" ||
      event.key === "ArrowUp"
    ) {
      nextTab = resolvedRailTab === "desk" ? "rooms" : "desk";
    } else if (event.key === "Home") {
      nextTab = "desk";
    } else if (event.key === "End") {
      nextTab = "rooms";
    }
    if (nextTab !== null) {
      event.preventDefault();
      handleChooseRailTab(nextTab);
      onFocusRailTab(nextTab);
    }
  };

  const deskPanelContent = (
    <>
      <div className="nightwire-rail-head">
        <h2 className="nightwire-micro nightwire-rail-heading">THE DESK</h2>
        <span className="nightwire-micro" data-server-count="agents">
          {displayedAgentCount} {displayedAgentCount === 1 ? "AGENT" : "AGENTS"}
        </span>
      </div>

      {loading ? (
        <div className="nightwire-desk-skeleton" aria-hidden="true">
          <div className="nightwire-desk-skeleton-row" />
          <div className="nightwire-desk-skeleton-row" />
          <div className="nightwire-desk-skeleton-row" />
          <div className="nightwire-desk-skeleton-row" />
          <div className="nightwire-desk-skeleton-row" />
        </div>
      ) : agents.length === 0 ? (
        <p className="nightwire-desk-empty">No agents available.</p>
      ) : (
        <div className="nightwire-roster" role="group" aria-label="Desk agents">
          <button
            type="button"
            className={`nightwire-agent nightwire-agent-all${isAllSelected ? " is-selected" : ""}`}
            data-agent="ALL"
            aria-pressed={isAllSelected}
            onClick={() => onSelectAgent(null)}
          >
            <span className="nightwire-agent-mark" aria-hidden="true">
              all
            </span>
            <span className="nightwire-agent-who">
              <span className="nightwire-agent-name">ALL DISPATCHES</span>
              <span className="nightwire-agent-role">the full thread</span>
            </span>
            <span className="nightwire-agent-act">
              <span
                className={`nightwire-dot ${isConvening ? "nightwire-dot-reading" : "nightwire-dot-watching"}`}
                aria-hidden="true"
              />
              <span className="nightwire-sr-only">
                {isConvening ? "status: reading, " : "status: watching, "}
              </span>
              <span className="nightwire-agent-act-text" data-server-count="filed">
                {isConvening ? "convening…" : `${safeFiledCount} filed`}
              </span>
            </span>
          </button>

          {agents.map((agent) => {
            const callsign = resolveCallsign(agent);
            const mark = resolveLetterMark(agent, callsign);
            const roleLabel = resolveRoleLabel(agent);
            const activityStatus = resolveActivityStatus(agent, isConvening);
            const dotClass = dotClassForStatus(activityStatus);
            const statusText = statusWording(activityStatus);
            const activityText = resolveActivityText(agent, activityStatus, isConvening);
            const isSelected = activeAgentId === agent.principal_id;
            const isSpecSelected = inspectedBotPrincipalId === agent.principal_id;

            const filterButton = (
              <button
                key={onInspectBotSpec ? undefined : agent.principal_id}
                type="button"
                className={`nightwire-agent${isSelected ? " is-selected" : ""}`}
                data-agent={callsign}
                data-principal-id={agent.principal_id}
                data-activity-status={activityStatus}
                aria-pressed={isSelected}
                onClick={() => onSelectAgent(isSelected ? null : agent.principal_id)}
              >
                <span className="nightwire-agent-mark" aria-hidden="true">
                  {mark}
                </span>
                <span className="nightwire-agent-who">
                  <span className="nightwire-agent-name">{callsign}</span>
                  <span className="nightwire-agent-role">{roleLabel}</span>
                </span>
                <span className="nightwire-agent-act">
                  <span className={`nightwire-dot ${dotClass}`} aria-hidden="true" />
                  <span className="nightwire-sr-only">status: {statusText}, </span>
                  <span className="nightwire-agent-act-text">{activityText}</span>
                </span>
              </button>
            );

            if (!onInspectBotSpec) {
              return filterButton;
            }

            return (
              <div
                key={agent.principal_id}
                className={`nightwire-roster-row${isSelected ? " is-selected" : ""}`}
              >
                {filterButton}
                <button
                  type="button"
                  className="nightwire-agent-spec-btn"
                  data-spec-agent={callsign}
                  data-spec-principal-id={agent.principal_id}
                  aria-label={`Inspect ${callsign} bot spec`}
                  aria-pressed={isSpecSelected}
                  onClick={() => onInspectBotSpec(agent.principal_id)}
                >
                  SPEC
                </button>
              </div>
            );
          })}
        </div>
      )}
    </>
  );

  const roomsPanelContent = (
    <div className="nightwire-roster" role="group" aria-label="Workspace rooms">
      {roomList.length === 0 ? (
        <p className="nightwire-desk-empty">No rooms available.</p>
      ) : (
        roomList.map((room) => {
          const isCurrentRoom = room.room_id === activeRoomId;
          const kindBadge =
            room.room_status === "expired"
              ? "EXPIRED"
              : room.room_status === "archived"
                ? "ARCHIVED"
                : room.room_kind === "temporary"
                  ? "TEMP"
                  : room.profile === "night_wire"
                    ? "DESK"
                    : "ROOM";
          return (
            <button
              key={room.room_id}
              type="button"
              className={`nightwire-room-card${isCurrentRoom ? " is-selected" : ""}`}
              data-room-id={room.room_id}
              aria-current={isCurrentRoom ? "page" : undefined}
              onClick={() => onSelectRoom?.(room.room_id)}
            >
              <div
                style={{
                  display: "flex",
                  alignItems: "baseline",
                  justifyContent: "space-between",
                  gap: "6px",
                }}
              >
                <span className="nightwire-agent-name">{room.title}</span>
                <span className="nightwire-micro">{kindBadge}</span>
              </div>
              {room.has_draft || (room.unread_count !== undefined && room.unread_count > 0) ? (
                <div
                  style={{
                    display: "flex",
                    flexWrap: "wrap",
                    gap: "6px",
                    marginTop: "4px",
                  }}
                >
                  {room.has_draft ? <span className="nightwire-micro">DRAFT</span> : null}
                  {room.unread_count !== undefined && room.unread_count > 0 ? (
                    <span className="nightwire-micro">{room.unread_count} UNREAD</span>
                  ) : null}
                </div>
              ) : null}
            </button>
          );
        })
      )}
    </div>
  );

  return (
    <aside
      className="nightwire-desk"
      aria-label="The desk"
      aria-busy={loading || undefined}
      data-filter-agent={activeAgentId ?? "ALL"}
    >
      {showDualModeTabs ? (
        <>
          <div className="nightwire-rail-tabs">
            <div className="nightwire-rail-tablist" role="tablist" aria-label="Left rail mode">
              <button
                id={`${railBaseId}-tab-desk`}
                ref={(node) => onRailTabButtonRef("desk", node)}
                type="button"
                role="tab"
                className="nightwire-rail-tab"
                aria-selected={resolvedRailTab === "desk"}
                aria-controls={`${railBaseId}-panel-desk`}
                tabIndex={resolvedRailTab === "desk" ? 0 : -1}
                onClick={() => handleChooseRailTab("desk")}
                onKeyDown={handleRailTabKeyDown}
              >
                DESK · {displayedAgentCount}
              </button>
              <button
                id={`${railBaseId}-tab-rooms`}
                ref={(node) => onRailTabButtonRef("rooms", node)}
                type="button"
                role="tab"
                className="nightwire-rail-tab"
                aria-selected={resolvedRailTab === "rooms"}
                aria-controls={`${railBaseId}-panel-rooms`}
                tabIndex={resolvedRailTab === "rooms" ? 0 : -1}
                onClick={() => handleChooseRailTab("rooms")}
                onKeyDown={handleRailTabKeyDown}
              >
                ROOMS · {roomList.length}
              </button>
            </div>
            {onOpenCreateRoom ? (
              <button
                type="button"
                className="nightwire-rail-new-btn"
                data-testid="rail-new-room-button"
                aria-label="Create new room"
                onClick={onOpenCreateRoom}
              >
                + NEW
              </button>
            ) : null}
          </div>

          <div
            id={`${railBaseId}-panel-desk`}
            role="tabpanel"
            aria-labelledby={`${railBaseId}-tab-desk`}
            hidden={resolvedRailTab !== "desk"}
          >
            {resolvedRailTab === "desk" ? deskPanelContent : null}
          </div>

          <div
            id={`${railBaseId}-panel-rooms`}
            role="tabpanel"
            aria-labelledby={`${railBaseId}-tab-rooms`}
            hidden={resolvedRailTab !== "rooms"}
          >
            {resolvedRailTab === "rooms" ? roomsPanelContent : null}
          </div>
        </>
      ) : (
        deskPanelContent
      )}

      <div className="nightwire-desk-footer">
        <span className="nightwire-micro">READING THE DOTS</span>
        <div className="nightwire-legend" role="group" aria-label="Status dot legend">
          <span className="nightwire-legend-item">
            <span className="nightwire-dot nightwire-dot-ready" aria-hidden="true" />
            <span>ready</span>
          </span>
          <span className="nightwire-legend-item">
            <span className="nightwire-dot nightwire-dot-reading" aria-hidden="true" />
            <span>reading</span>
          </span>
          <span className="nightwire-legend-item">
            <span className="nightwire-dot nightwire-dot-dissent" aria-hidden="true" />
            <span>dissent</span>
          </span>
        </div>

        <span className="nightwire-micro nightwire-session-heading">SESSION</span>
        <span className="nightwire-session-meta">
          {normalizedSessionId} · <time dateTime={openedDateTime}>{openedLabel}</time>
        </span>
      </div>
    </aside>
  );
}

export function DeskRail(props: DeskRailProps) {
  const railBaseId = useId();
  const [uncontrolledRailTab, setUncontrolledRailTab] = useState<"desk" | "rooms" | null>(null);
  const railTabRefs = useRef<Partial<Record<"desk" | "rooms", HTMLButtonElement | null>>>({});

  const handleRailTabButtonRef = useCallback(
    (tab: "desk" | "rooms", element: HTMLButtonElement | null) => {
      railTabRefs.current[tab] = element;
    },
    [],
  );

  const handleFocusRailTab = useCallback((tab: "desk" | "rooms") => {
    railTabRefs.current[tab]?.focus();
  }, []);

  return (
    <DeskRailView
      {...props}
      railBaseId={railBaseId}
      uncontrolledRailTab={uncontrolledRailTab}
      onUncontrolledRailTabChange={setUncontrolledRailTab}
      onRailTabButtonRef={handleRailTabButtonRef}
      onFocusRailTab={handleFocusRailTab}
    />
  );
}
