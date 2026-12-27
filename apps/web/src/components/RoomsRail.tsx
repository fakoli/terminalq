import { useCallback, useId, useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, FocusEvent, FocusEventHandler, KeyboardEvent, KeyboardEventHandler } from "react";

import { BotAvatar, type BotCharacterId } from "./BotAvatar";
import {
  BotPlusIcon,
  ChevronIcon,
  CpuSpecIcon,
  GlobeIcon,
  HeartbeatIcon,
  PlusIcon,
  SettingsGearIcon,
  UserPlusIcon,
} from "./Icons";

export type RailUnreadCounts = {
  readonly unread_replies: number;
  readonly unread_mentions: number;
  readonly unread_approvals: number;
};

export type RailBotAvailabilityStatus =
  | "available"
  | "queued"
  | "working"
  | "awaiting_approval"
  | "paused"
  | "unavailable";

export type RailHumanPresenceStatus = "online" | "away";

export interface RailRoomSummary {
  readonly room_id: string;
  readonly title: string;
  readonly role: "owner" | "member" | "bot";
  readonly room_role?: "owner" | "member" | "viewer";
  readonly room_kind?: "persistent" | "temporary";
  readonly room_status?: "active" | "archived" | "expired";
  readonly unread_counts?: RailUnreadCounts;
}

export interface RailRoomMember {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
  readonly room_role: "owner" | "member" | "viewer";
  readonly status: "active" | "invited" | "removed";
  readonly specialty?: string | null;
  readonly availability_status?: RailBotAvailabilityStatus;
  readonly availability_label?: string | null;
}

export interface RailHumanPresenceEntry {
  readonly principal_id: string;
  readonly display_name: string;
  readonly status: RailHumanPresenceStatus;
  readonly typing: boolean;
  readonly last_seen_at: string;
}

export interface RailBotAvailabilityEntry {
  readonly principal_id: string;
  readonly display_name: string;
  readonly availability_status: RailBotAvailabilityStatus;
  readonly status_text: string;
  readonly queued_turns: number;
}

export interface RailPresenceSnapshot {
  readonly room_id: string;
  readonly durable: false;
  readonly human_presence: readonly RailHumanPresenceEntry[];
  readonly bot_availability: readonly RailBotAvailabilityEntry[];
  readonly captured_at: string;
}

export interface BotDissentNote {
  readonly principalId: string;
  readonly contributionId: string;
  readonly label?: string;
}

export interface RoomsRailProps {
  readonly rooms: readonly RailRoomSummary[];
  readonly activeRoomId: string | null;
  readonly onSelectRoom: (roomId: string) => void;
  readonly unreadByRoomId?: Readonly<Record<string, RailUnreadCounts>>;
  readonly hasUnsentDraftByRoomId?: Readonly<Record<string, boolean>>;
  readonly members?: readonly RailRoomMember[];
  readonly presence?: RailPresenceSnapshot | null;
  readonly selectedPrincipalId?: string | null;
  readonly onSelectPrincipal?: (principalId: string | null) => void;
  readonly onInspectBotSpec?: (principalId: string) => void;
  readonly onConfigureBot?: (principalId: string) => void;
  readonly botLoadoutBadgesByPrincipalId?: Readonly<
    Record<string, { readonly internet: boolean; readonly heartbeat: boolean }>
  >;
  readonly inspectedBotPrincipalId?: string | null;
  readonly dualModeTabs?: boolean;
  readonly activeRailTab?: "desk" | "rooms";
  readonly onSelectRailTab?: (tab: "desk" | "rooms") => void;
  readonly botDissentNotes?: readonly BotDissentNote[];
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly onOpenCreateRoom?: () => void;
  readonly onOpenAddBot?: () => void;
  readonly onOpenPromoteRoom?: (roomId: string) => void;
  readonly onOpenInvite?: () => void;
  readonly announcement?: string | null;
  readonly loading?: boolean;
}

export interface RoomsRailViewProps extends RoomsRailProps {
  readonly railBaseId?: string;
  readonly uncontrolledRailTab?: "desk" | "rooms";
  readonly onUncontrolledRailTabChange?: (tab: "desk" | "rooms") => void;
  readonly onRoomsListElement?: (element: HTMLElement | null) => void;
  readonly onRosterListElement?: (element: HTMLElement | null) => void;
  readonly onRoomsKeyDown?: KeyboardEventHandler<HTMLElement>;
  readonly onRoomsFocus?: FocusEventHandler<HTMLElement>;
  readonly onRoomsBlur?: FocusEventHandler<HTMLElement>;
  readonly onRosterKeyDown?: KeyboardEventHandler<HTMLElement>;
  readonly onRailTabButtonRef?: (tab: "desk" | "rooms", element: HTMLButtonElement | null) => void;
  readonly onFocusRailTab?: (tab: "desk" | "rooms") => void;
}

const ZERO_UNREAD: RailUnreadCounts = {
  unread_replies: 0,
  unread_mentions: 0,
  unread_approvals: 0,
};

const RAIL_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-md)",
  backgroundColor: "var(--nw-rail-bg)",
  color: "var(--nw-bone)",
  borderRight: "1px solid var(--nw-hairline)",
  padding: "var(--nw-space-md)",
  minWidth: 0,
};

const SECTION_HEADER_STYLE: CSSProperties = {
  display: "flex",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  paddingBottom: "var(--nw-space-xs)",
  borderBottom: "1px solid var(--nw-hairline)",
};

const ACTION_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  color: "var(--nw-amber)",
  border: "1px solid var(--nw-hairline-amber)",
  padding: "2px 8px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.08em",
  textTransform: "uppercase",
  cursor: "pointer",
};

const LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  padding: 0,
  display: "flex",
  flexDirection: "column",
  gap: "4px",
};

const BADGE_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "6px",
  marginTop: "4px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
};

function pluralWord(count: number, singular: string, plural: string): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

function formatHumanPresenceWords(entry: RailHumanPresenceEntry | undefined): {
  readonly status: RailHumanPresenceStatus | "away";
  readonly text: string;
} {
  if (!entry) {
    return { status: "away", text: "Away (transient)" };
  }
  if (entry.status === "online") {
    return {
      status: "online",
      text: entry.typing ? "Online · typing" : "Online",
    };
  }
  return { status: "away", text: "Away" };
}

function defaultBotAvailabilityWords(
  status: RailBotAvailabilityStatus,
  queuedTurns: number,
): string {
  switch (status) {
    case "available":
      return "Available";
    case "queued":
      return queuedTurns > 0 ? `Queued (${queuedTurns})` : "Queued";
    case "working":
      return "Working";
    case "awaiting_approval":
      return "Awaiting approval";
    case "paused":
      return "Paused";
    case "unavailable":
      return "Unavailable";
  }
}

function resolveBotAvailability(
  member: RailRoomMember,
  presenceEntry: RailBotAvailabilityEntry | undefined,
): {
  readonly status: RailBotAvailabilityStatus;
  readonly text: string;
} {
  // Dissent belongs strictly to a contribution, never to bot availability.
  const status: RailBotAvailabilityStatus =
    presenceEntry?.availability_status ?? member.availability_status ?? "available";
  const serverText = presenceEntry
    ? presenceEntry.status_text.trim()
    : (member.availability_label?.trim() ?? "");
  const queuedTurns = presenceEntry?.queued_turns ?? 0;
  return {
    status,
    text: serverText.length > 0 ? serverText : defaultBotAvailabilityWords(status, queuedTurns),
  };
}

function botDotClass(status: RailBotAvailabilityStatus): string {
  if (status === "available") {
    return "nw-dot nw-dot-ready";
  }
  if (status === "working" || status === "queued" || status === "awaiting_approval") {
    return "nw-dot nw-dot-reading";
  }
  return "nw-dot nw-dot-watching";
}

function navigateButtonList(
  container: HTMLElement | null,
  selector: string,
  event: KeyboardEvent<HTMLElement>,
): void {
  if (!container) {
    return;
  }
  const buttons = Array.from(container.querySelectorAll<HTMLButtonElement>(selector));
  if (buttons.length === 0) {
    return;
  }
  const target =
    event.target instanceof HTMLElement
      ? event.target.closest<HTMLButtonElement>(selector)
      : null;
  const currentIndex = target ? buttons.indexOf(target) : -1;
  if (currentIndex === -1) {
    return;
  }

  let nextIndex: number | null = null;
  if (event.key === "ArrowDown" || event.key === "ArrowRight") {
    nextIndex = (currentIndex + 1) % buttons.length;
  } else if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
    nextIndex = (currentIndex - 1 + buttons.length) % buttons.length;
  } else if (event.key === "Home") {
    nextIndex = 0;
  } else if (event.key === "End") {
    nextIndex = buttons.length - 1;
  }
  if (nextIndex !== null) {
    event.preventDefault();
    buttons[nextIndex]?.focus();
  }
}

export function RoomsRailView({
  rooms,
  activeRoomId,
  onSelectRoom,
  unreadByRoomId = {},
  hasUnsentDraftByRoomId = {},
  members = [],
  presence = null,
  selectedPrincipalId = null,
  onSelectPrincipal,
  onInspectBotSpec,
  onConfigureBot,
  botLoadoutBadgesByPrincipalId,
  inspectedBotPrincipalId = null,
  dualModeTabs = false,
  activeRailTab,
  onSelectRailTab,
  railBaseId = "rooms-rail",
  uncontrolledRailTab = "desk",
  onUncontrolledRailTabChange,
  botDissentNotes = [],
  botAvatarByPrincipalId,
  onOpenCreateRoom,
  onOpenAddBot,
  onOpenPromoteRoom,
  onOpenInvite,
  announcement = null,
  loading = false,
  onRoomsListElement,
  onRosterListElement,
  onRoomsKeyDown,
  onRoomsFocus,
  onRoomsBlur,
  onRosterKeyDown,
  onRailTabButtonRef,
  onFocusRailTab,
}: RoomsRailViewProps) {
  const humanPresenceById = new Map<string, RailHumanPresenceEntry>();
  for (const entry of presence?.human_presence ?? []) {
    humanPresenceById.set(entry.principal_id, entry);
  }

  const botAvailabilityById = new Map<string, RailBotAvailabilityEntry>();
  for (const entry of presence?.bot_availability ?? []) {
    botAvailabilityById.set(entry.principal_id, entry);
  }

  const dissentByBotId = new Map<string, BotDissentNote[]>();
  for (const note of botDissentNotes) {
    const existing = dissentByBotId.get(note.principalId) ?? [];
    existing.push(note);
    dissentByBotId.set(note.principalId, existing);
  }

  const activeMembers = members.filter((member) => member.status !== "removed");
  const humanMembers = activeMembers.filter((member) => member.kind === "human");
  const botMembers = activeMembers.filter((member) => member.kind === "bot");

  const activeRoom = rooms.find((room) => room.room_id === activeRoomId) ?? null;
  const canPromoteActiveTemporary =
    Boolean(onOpenPromoteRoom) &&
    activeRoom !== null &&
    activeRoom.room_kind === "temporary" &&
    activeRoom.room_status !== "archived" &&
    activeRoom.room_status !== "expired" &&
    (activeRoom.room_role ?? activeRoom.role) === "owner";

  const resolvedRailTab = activeRailTab ?? uncontrolledRailTab;

  const handleChooseRailTab = (nextTab: "desk" | "rooms") => {
    if (onSelectRailTab) {
      onSelectRailTab(nextTab);
    } else {
      onUncontrolledRailTabChange?.(nextTab);
    }
  };

  const handleRailTabKeyDown: KeyboardEventHandler<HTMLButtonElement> = (event) => {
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
      if (onFocusRailTab) {
        onFocusRailTab(nextTab);
      } else {
        const targetId = `${railBaseId}-tab-${nextTab}`;
        event.currentTarget.parentElement
          ?.querySelector<HTMLButtonElement>(`button[id="${targetId}"]`)
          ?.focus();
      }
    }
  };

  const rosterSection = (
      <section aria-labelledby="nw-roster-rail-heading">
        <div style={{ ...SECTION_HEADER_STYLE, flexWrap: "wrap", gap: "6px" }}>
          <div style={{ minWidth: 0 }}>
            <h2 id="nw-roster-rail-heading" className="nw-micro nw-rail-heading">
              DESK &amp; ROSTER
            </h2>
            <span className="nw-micro" data-testid="roster-count">
              {pluralWord(activeMembers.length, "participant", "participants")}
            </span>
          </div>
          <div style={{ display: "inline-flex", alignItems: "center", gap: "4px" }}>
            {onOpenAddBot ? (
              <button
                type="button"
                className="tq-bots-cta-btn"
                onClick={onOpenAddBot}
                data-testid="open-add-bot-button"
                aria-label="Bots — add or manage"
                title="Add or create a bot"
              >
                <BotPlusIcon size={14} />
                <span>Bots</span>
              </button>
            ) : null}
            {onOpenInvite ? (
              <button
                type="button"
                className="tq-icon-btn"
                onClick={onOpenInvite}
                data-testid="open-invite-dialog-button"
                aria-label="Invite participant"
                title="Invite participant"
                data-tooltip="Invite"
              >
                <UserPlusIcon size={14} />
              </button>
            ) : null}
          </div>
        </div>

        {activeMembers.length === 0 ? (
          <p className="nw-desk-empty">No room participants loaded.</p>
        ) : (
          <ul ref={onRosterListElement} style={LIST_STYLE} onKeyDown={onRosterKeyDown}>
            {humanMembers.length > 0 ? (
              <li
                aria-hidden="true"
                className="nw-micro"
                style={{ color: "var(--nw-dim)", paddingTop: "6px" }}
              >
                PEOPLE · TRANSIENT PRESENCE
              </li>
            ) : null}
            {humanMembers.map((member) => {
              const presenceInfo = formatHumanPresenceWords(
                humanPresenceById.get(member.principal_id),
              );
              const isSelected = selectedPrincipalId === member.principal_id;

              return (
                <li key={member.principal_id} data-principal-id={member.principal_id}>
                  <button
                    type="button"
                    className="nw-agent-row"
                    data-roster-member={member.principal_id}
                    data-principal-kind="human"
                    data-human-presence={presenceInfo.status}
                    aria-pressed={isSelected}
                    onClick={() =>
                      onSelectPrincipal?.(isSelected ? null : member.principal_id)
                    }
                    style={{
                      width: "100%",
                      textAlign: "left",
                      padding: "6px 8px",
                      backgroundColor: isSelected ? "var(--nw-agent-selected-bg)" : "transparent",
                      border: isSelected
                        ? "1px solid var(--nw-hairline-amber)"
                        : "1px solid transparent",
                      color: "var(--nw-bone)",
                      cursor: "pointer",
                    }}
                  >
                    <span className="nw-agent-mark" aria-hidden="true">
                      {member.display_name
                        .trim()
                        .split(/\s+/)
                        .slice(0, 2)
                        .map((part) => part.slice(0, 1).toUpperCase())
                        .join("") || "?"}
                    </span>
                    <span className="nw-agent-body">
                      <span className="nw-agent-callsign">
                        {member.display_name}{" "}
                        <span className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                          ({member.room_role})
                        </span>
                      </span>
                      <span className="nw-agent-status" style={{ color: "var(--nw-bone-2)" }}>
                        <span
                          className={
                            presenceInfo.status === "online"
                              ? "nw-dot nw-dot-ready"
                              : "nw-dot nw-dot-watching"
                          }
                          aria-hidden="true"
                        />
                        <span data-testid={`human-presence-${member.principal_id}`}>
                          Presence: {presenceInfo.text}
                        </span>
                      </span>
                    </span>
                  </button>
                </li>
              );
            })}

            {botMembers.length > 0 ? (
              <li
                aria-hidden="true"
                className="nw-micro"
                style={{ color: "var(--nw-dim)", paddingTop: "8px" }}
              >
                BOTS · AVAILABILITY &amp; WORK
              </li>
            ) : null}
            {botMembers.map((member) => {
              const availability = resolveBotAvailability(
                member,
                botAvailabilityById.get(member.principal_id),
              );
              const dissentNotes = dissentByBotId.get(member.principal_id) ?? [];
              const isSelected = selectedPrincipalId === member.principal_id;
              const isSpecSelected = inspectedBotPrincipalId === member.principal_id;

              const loadoutBadges = botLoadoutBadgesByPrincipalId?.[member.principal_id];
              const hasRightActions = Boolean(onInspectBotSpec || onConfigureBot);

              return (
                <li
                  key={member.principal_id}
                  data-principal-id={member.principal_id}
                  style={
                    hasRightActions
                      ? {
                          display: "grid",
                          gridTemplateColumns: "minmax(0, 1fr) auto",
                          alignItems: "stretch",
                          gap: "2px",
                        }
                      : undefined
                  }
                >
                  <button
                    type="button"
                    className="nw-agent-row"
                    data-roster-member={member.principal_id}
                    data-principal-kind="bot"
                    data-bot-availability={availability.status}
                    aria-pressed={isSelected}
                    onClick={() =>
                      onSelectPrincipal?.(isSelected ? null : member.principal_id)
                    }
                    style={{
                      width: "100%",
                      textAlign: "left",
                      padding: "6px 8px",
                      backgroundColor: isSelected ? "var(--nw-agent-selected-bg)" : "transparent",
                      border: isSelected
                        ? "1px solid var(--nw-hairline-amber)"
                        : "1px solid transparent",
                      color: "var(--nw-bone)",
                      cursor: "pointer",
                    }}
                  >
                    <BotAvatar
                      principalId={member.principal_id}
                      displayName={member.display_name}
                      characterId={botAvatarByPrincipalId?.[member.principal_id]}
                      size={28}
                    />
                    <span className="nw-agent-body">
                      <span className="nw-agent-callsign">
                        {member.display_name}
                        {loadoutBadges?.internet ? (
                          <span
                            className="tq-rail-mini-flag"
                            title="Internet access enabled"
                            aria-label="Internet access enabled"
                          >
                            <GlobeIcon size={11} />
                          </span>
                        ) : null}
                        {loadoutBadges?.heartbeat ? (
                          <span
                            className="tq-rail-mini-flag is-heartbeat"
                            title="Proactive heartbeat active"
                            aria-label="Proactive heartbeat active"
                          >
                            <HeartbeatIcon size={11} />
                          </span>
                        ) : null}
                        {member.handle ? (
                          <span className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                            {" "}
                            {member.handle}
                          </span>
                        ) : null}
                      </span>
                      {member.specialty ? (
                        <span className="nw-agent-role" style={{ color: "var(--nw-dim)" }}>
                          {member.specialty}
                        </span>
                      ) : null}
                      <span className="nw-agent-status" style={{ color: "var(--nw-bone-2)" }}>
                        <span className={botDotClass(availability.status)} aria-hidden="true" />
                        <span data-testid={`bot-availability-${member.principal_id}`}>
                          Availability: {availability.text}
                        </span>
                      </span>
                      {dissentNotes.length > 0 ? (
                        <span
                          data-testid={`bot-dissent-note-${member.principal_id}`}
                          className="nw-micro"
                          style={{
                            color: "var(--nw-dissent-red)",
                            marginTop: "2px",
                            display: "block",
                          }}
                        >
                          DISSENT on {pluralWord(dissentNotes.length, "contribution", "contributions")} (does not affect availability)
                        </span>
                      ) : null}
                    </span>
                  </button>
                  {hasRightActions ? (
                    <div className="tq-rail-bot-actions">
                      {onConfigureBot ? (
                        <button
                          type="button"
                          className="nightwire-agent-spec-btn tq-icon-btn"
                          data-testid={`configure-bot-${member.principal_id}`}
                          aria-label={`Configure ${member.display_name} settings`}
                          title={`Configure ${member.display_name} (prompt, tools, internet, heartbeat)`}
                          data-tooltip="Bot settings"
                          onClick={() => onConfigureBot(member.principal_id)}
                        >
                          <SettingsGearIcon size={13} />
                        </button>
                      ) : null}
                      {onInspectBotSpec ? (
                        <button
                          type="button"
                          className="nightwire-agent-spec-btn tq-icon-btn"
                          data-spec-principal-id={member.principal_id}
                          aria-label={`Inspect ${member.display_name} bot spec`}
                          title={`Inspect ${member.display_name} bot spec`}
                          data-tooltip="Bot spec"
                          aria-pressed={isSpecSelected}
                          onClick={() => onInspectBotSpec(member.principal_id)}
                        >
                          <CpuSpecIcon size={13} />
                        </button>
                      ) : null}
                    </div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}
      </section>
  );

  const roomsSection = (
      <section aria-labelledby="nw-rooms-rail-heading">
        <div style={SECTION_HEADER_STYLE}>
          <div>
            <h2 id="nw-rooms-rail-heading" className="nw-micro nw-rail-heading">
              ROOMS
            </h2>
            <span className="nw-micro" data-testid="rooms-count">
              {pluralWord(rooms.length, "room", "rooms")}
            </span>
          </div>
          {!dualModeTabs && onOpenCreateRoom ? (
            <button
              type="button"
              className="tq-icon-btn"
              onClick={onOpenCreateRoom}
              data-testid="open-create-room-button"
              aria-label="New room"
              title="New room"
              data-tooltip="New room"
            >
              <PlusIcon size={14} />
            </button>
          ) : null}
        </div>

        {rooms.length === 0 ? (
          <p className="nw-desk-empty">No rooms available.</p>
        ) : (
          <ul
            ref={onRoomsListElement}
            style={LIST_STYLE}
            onKeyDown={onRoomsKeyDown}
            onFocus={onRoomsFocus}
            onBlur={onRoomsBlur}
          >
            {rooms.map((room) => {
              const isActive = room.room_id === activeRoomId;
              const unread = unreadByRoomId[room.room_id] ?? room.unread_counts ?? ZERO_UNREAD;
              const hasDraft = Boolean(hasUnsentDraftByRoomId[room.room_id]);
              const isTemporary = room.room_kind === "temporary";
              const isArchived = room.room_status === "archived";
              const isExpired = room.room_status === "expired";

              return (
                <li key={room.room_id}>
                  <button
                    type="button"
                    className="nw-agent-row"
                    data-room-id={room.room_id}
                    aria-current={isActive ? "page" : undefined}
                    aria-pressed={isActive}
                    aria-expanded={!dualModeTabs ? isActive : undefined}
                    onClick={() => onSelectRoom(room.room_id)}
                    style={{
                      width: "100%",
                      textAlign: "left",
                      padding: "8px 10px",
                      backgroundColor: isActive ? "var(--nw-agent-selected-bg)" : "transparent",
                      border: isActive
                        ? "1px solid var(--nw-hairline-amber)"
                        : "1px solid transparent",
                      color: "var(--nw-bone)",
                      cursor: "pointer",
                    }}
                  >
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        gap: "6px",
                      }}
                    >
                      <span
                        className="nw-agent-callsign"
                        style={{
                          display: "inline-flex",
                          alignItems: "center",
                          gap: "6px",
                          color: isActive ? "var(--nw-amber)" : "var(--nw-bone)",
                        }}
                      >
                        {!dualModeTabs ? <ChevronIcon size={11} expanded={isActive} /> : null}
                        <span>{room.title}</span>
                      </span>
                      <span
                        className="nw-micro"
                        style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}
                      >
                        {isExpired
                          ? "Expired"
                          : isArchived
                            ? "Archived"
                            : isTemporary
                              ? "Temp"
                              : "Private"}
                      </span>
                    </div>

                    <div style={BADGE_ROW_STYLE}>
                      {hasDraft ? (
                        <span
                          data-testid={`room-draft-badge-${room.room_id}`}
                          style={{
                            color: "var(--nw-amber)",
                            border: "1px solid var(--nw-hairline-amber)",
                            padding: "0 4px",
                          }}
                        >
                          Draft saved
                        </span>
                      ) : null}

                      {unread.unread_replies > 0 ? (
                        <span
                          data-unread-kind="replies"
                          data-testid={`unread-replies-${room.room_id}`}
                          style={{
                            color: "var(--nw-bone)",
                            border: "1px solid var(--nw-hairline)",
                            padding: "0 4px",
                          }}
                        >
                          {pluralWord(unread.unread_replies, "unread reply", "unread replies")}
                        </span>
                      ) : null}

                      {unread.unread_mentions > 0 ? (
                        <span
                          data-unread-kind="mentions"
                          data-testid={`unread-mentions-${room.room_id}`}
                          style={{
                            color: "var(--nw-amber)",
                            border: "1px solid var(--nw-hairline-amber)",
                            padding: "0 4px",
                          }}
                        >
                          {pluralWord(unread.unread_mentions, "mention", "mentions")}
                        </span>
                      ) : null}

                      {unread.unread_approvals > 0 ? (
                        <span
                          data-unread-kind="approvals"
                          data-testid={`unread-approvals-${room.room_id}`}
                          style={{
                            color: "var(--nw-dissent-red)",
                            border: "1px solid var(--nw-dissent-red)",
                            padding: "0 4px",
                          }}
                        >
                          {pluralWord(unread.unread_approvals, "approval", "approvals")}
                        </span>
                      ) : null}
                    </div>
                  </button>

                  {!dualModeTabs && isActive ? (
                    <div
                      className="tq-room-tree-children"
                      data-testid="active-room-desk-tree"
                    >
                      {rosterSection}
                    </div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}

        {canPromoteActiveTemporary && activeRoom && onOpenPromoteRoom ? (
          <div style={{ marginTop: "var(--nw-space-sm)" }}>
            <button
              type="button"
              className="tq-rooms-rail-action"
              style={ACTION_BUTTON_STYLE}
              onClick={() => onOpenPromoteRoom(activeRoom.room_id)}
              data-testid="open-promote-room-button"
            >
              Promote temporary room
            </button>
          </div>
        ) : null}
      </section>
  );

  return (
    <aside
      className="nw-desk-rail nw-rooms-rail"
      aria-label="Rooms and roster"
      aria-busy={loading || undefined}
      style={RAIL_STYLE}
    >
      {dualModeTabs ? (
        <>
          <div className="nightwire-rail-tabs">
            <div className="nightwire-rail-tablist" role="tablist" aria-label="Left rail mode">
              <button
                id={`${railBaseId}-tab-desk`}
                ref={(node) => onRailTabButtonRef?.("desk", node)}
                type="button"
                role="tab"
                className="nightwire-rail-tab"
                aria-selected={resolvedRailTab === "desk"}
                aria-controls={`${railBaseId}-panel-desk`}
                tabIndex={resolvedRailTab === "desk" ? 0 : -1}
                onClick={() => handleChooseRailTab("desk")}
                onKeyDown={handleRailTabKeyDown}
              >
                DESK · {botMembers.length}
              </button>
              <button
                id={`${railBaseId}-tab-rooms`}
                ref={(node) => onRailTabButtonRef?.("rooms", node)}
                type="button"
                role="tab"
                className="nightwire-rail-tab"
                aria-selected={resolvedRailTab === "rooms"}
                aria-controls={`${railBaseId}-panel-rooms`}
                tabIndex={resolvedRailTab === "rooms" ? 0 : -1}
                onClick={() => handleChooseRailTab("rooms")}
                onKeyDown={handleRailTabKeyDown}
              >
                ROOMS · {rooms.length}
              </button>
            </div>
            {onOpenCreateRoom ? (
              <button
                type="button"
                className="nightwire-rail-new-btn"
                data-testid="open-create-room-button"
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
            {resolvedRailTab === "desk" ? rosterSection : null}
          </div>

          <div
            id={`${railBaseId}-panel-rooms`}
            role="tabpanel"
            aria-labelledby={`${railBaseId}-tab-rooms`}
            hidden={resolvedRailTab !== "rooms"}
          >
            {resolvedRailTab === "rooms" ? roomsSection : null}
          </div>
        </>
      ) : (
        <>
          {roomsSection}
          {activeRoom === null ? rosterSection : null}
        </>
      )}

      <div role="status" aria-live="polite" aria-atomic="true" className="nw-sr-only">
        {announcement ?? ""}
      </div>
    </aside>
  );
}

export function RoomsRail(props: RoomsRailProps) {
  const railBaseId = useId();
  const [uncontrolledRailTab, setUncontrolledRailTab] = useState<"desk" | "rooms">("desk");

  const roomsListRef = useRef<HTMLElement | null>(null);
  const rosterListRef = useRef<HTMLElement | null>(null);
  const focusedRoomRef = useRef<string | null>(null);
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

  const handleRoomsListElement = useCallback((element: HTMLElement | null) => {
    roomsListRef.current = element;
  }, []);

  const handleRosterListElement = useCallback((element: HTMLElement | null) => {
    rosterListRef.current = element;
  }, []);

  const handleRoomFocus = useCallback((event: FocusEvent<HTMLElement>) => {
    const button =
      event.target instanceof HTMLElement
        ? event.target.closest<HTMLButtonElement>("button[data-room-id]")
        : null;
    focusedRoomRef.current = button?.getAttribute("data-room-id") ?? null;
  }, []);

  const handleRoomBlur = useCallback((event: FocusEvent<HTMLElement>) => {
    const list = roomsListRef.current;
    const next = event.relatedTarget;
    if (next === null || (next instanceof Node && list && !list.contains(next))) {
      focusedRoomRef.current = null;
    }
  }, []);

  useLayoutEffect(() => {
    const tracked = focusedRoomRef.current;
    if (!tracked) {
      return;
    }
    const stillExists = props.rooms.some((room) => room.room_id === tracked);
    if (stillExists) {
      return;
    }
    const list = roomsListRef.current;
    if (!list) {
      focusedRoomRef.current = null;
      return;
    }
    const active = document.activeElement;
    const focusLost =
      !active || active === document.body || active === document.documentElement;
    if (focusLost) {
      const firstButton = list.querySelector<HTMLButtonElement>("button[data-room-id]");
      if (firstButton) {
        focusedRoomRef.current = firstButton.getAttribute("data-room-id");
        firstButton.focus();
      } else {
        focusedRoomRef.current = null;
      }
    }
  }, [props.rooms]);

  const handleRoomsKeyDown = useCallback((event: KeyboardEvent<HTMLElement>) => {
    navigateButtonList(roomsListRef.current, "button[data-room-id]", event);
  }, []);

  const handleRosterKeyDown = useCallback((event: KeyboardEvent<HTMLElement>) => {
    navigateButtonList(rosterListRef.current, "button[data-roster-member]", event);
  }, []);

  return (
    <RoomsRailView
      {...props}
      railBaseId={railBaseId}
      uncontrolledRailTab={uncontrolledRailTab}
      onUncontrolledRailTabChange={setUncontrolledRailTab}
      onRoomsListElement={handleRoomsListElement}
      onRosterListElement={handleRosterListElement}
      onRoomsKeyDown={handleRoomsKeyDown}
      onRoomsFocus={handleRoomFocus}
      onRoomsBlur={handleRoomBlur}
      onRosterKeyDown={handleRosterKeyDown}
      onRailTabButtonRef={handleRailTabButtonRef}
      onFocusRailTab={handleFocusRailTab}
    />
  );
}
