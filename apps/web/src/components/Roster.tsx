import { useCallback, useLayoutEffect, useRef } from "react";
import type { FocusEvent, FocusEventHandler, KeyboardEvent, KeyboardEventHandler } from "react";

import { LoadingState } from "./LoadingState";

export interface RosterParticipant {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
  readonly role: "owner" | "member" | "bot";
  readonly specialty?: string | null;
  readonly status: "active" | "invited" | "removed";
  readonly joined_at: string;
}

export interface RosterCounts {
  readonly participants: number;
  readonly contributions: number;
}

function participantMark(displayName: string, handle?: string): string {
  const source = (handle?.replace(/^@/, "") || displayName).trim();
  if (!source) {
    return "NW";
  }
  const words = source.split(/\s+/).filter(Boolean);
  if (words.length >= 2) {
    return `${words[0]?.[0] ?? ""}${words[1]?.[0] ?? ""}`.toUpperCase();
  }
  return source.slice(0, 2).toUpperCase();
}

function participantDotClass(status: RosterParticipant["status"]): string {
  if (status === "active") {
    return "nw-dot nw-dot-ready";
  }
  if (status === "invited") {
    return "nw-dot nw-dot-reading";
  }
  return "nw-dot nw-dot-watching";
}

function participantStatusWord(status: RosterParticipant["status"]): string {
  if (status === "active") {
    return "ready";
  }
  if (status === "invited") {
    return "reading";
  }
  return status;
}

export interface RosterViewProps {
  readonly participants: readonly RosterParticipant[];
  readonly counts: RosterCounts | null;
  readonly selectedPrincipalId: string | null;
  readonly onSelectPrincipal: (principalId: string | null) => void;
  readonly onListElement?: (element: HTMLElement | null) => void;
  readonly onRosterKeyDown?: KeyboardEventHandler<HTMLElement>;
  readonly onRosterFocus?: FocusEventHandler<HTMLElement>;
  readonly onRosterBlur?: FocusEventHandler<HTMLElement>;
  readonly loading?: boolean;
  readonly roomId?: string | null;
  readonly watermarkSeq?: number | null;
}

export function RosterView({
  participants,
  counts,
  selectedPrincipalId,
  onSelectPrincipal,
  onListElement,
  onRosterKeyDown,
  onRosterFocus,
  onRosterBlur,
  loading = false,
  roomId = null,
  watermarkSeq = null,
}: RosterViewProps) {
  const activeFilterPrincipalId =
    selectedPrincipalId &&
    participants.some((participant) => participant.principal_id === selectedPrincipalId)
      ? selectedPrincipalId
      : null;

  const participantCount = counts ? counts.participants : null;
  const contributionCount = counts ? counts.contributions : null;

  return (
    <aside
      className="nw-desk-rail"
      aria-label="The desk"
      aria-busy={loading || undefined}
      data-filter-principal={activeFilterPrincipalId ?? "all"}
    >
      <div className="nw-rail-head">
        <h2 className="nw-micro nw-rail-heading">THE DESK</h2>
        {loading ? (
          <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-30" aria-hidden="true" />
        ) : (
          <span className="nw-micro" data-server-count="participants">
            {participantCount !== null
              ? `${participantCount} ${participantCount === 1 ? "PARTICIPANT" : "PARTICIPANTS"}`
              : "0 PARTICIPANTS"}
          </span>
        )}
      </div>

      {loading ? (
        <LoadingState variant="roster" />
      ) : participants.length > 0 ? (
        <ul
          ref={onListElement}
          className="nw-roster-list"
          onKeyDown={onRosterKeyDown}
          onFocus={onRosterFocus}
          onBlur={onRosterBlur}
        >
          <li>
            <button
              type="button"
              className="nw-agent-row"
              data-roster-target="all"
              aria-pressed={activeFilterPrincipalId === null}
              onClick={() => onSelectPrincipal(null)}
            >
              <span className="nw-agent-mark" aria-hidden="true">
                ALL
              </span>
              <span className="nw-agent-body">
                <span className="nw-agent-callsign">ALL DISPATCHES</span>
                <span className="nw-agent-role">the full thread</span>
                <span className="nw-agent-status">
                  <span className="nw-dot nw-dot-ready" aria-hidden="true" />
                  <span data-server-count="contributions">
                    {contributionCount !== null ? `${contributionCount} filed` : "full wire"}
                  </span>
                </span>
              </span>
            </button>
          </li>

          {participants.map((participant) => {
            const isSelected = activeFilterPrincipalId === participant.principal_id;
            const specialty = participant.specialty ?? participant.role;
            const statusWord = participantStatusWord(participant.status);

            return (
              <li key={participant.principal_id} data-principal-id={participant.principal_id}>
                <button
                  type="button"
                  className="nw-agent-row"
                  data-roster-target={participant.principal_id}
                  aria-pressed={isSelected}
                  data-principal-kind={participant.kind}
                  data-participant-status={participant.status}
                  onClick={() =>
                    onSelectPrincipal(isSelected ? null : participant.principal_id)
                  }
                >
                  <span className="nw-agent-mark" aria-hidden="true">
                    {participantMark(participant.display_name, participant.handle)}
                  </span>
                  <span className="nw-agent-body">
                    <span className="nw-agent-callsign">{participant.display_name}</span>
                    <span className="nw-agent-role">{specialty}</span>
                    <span className="nw-agent-status">
                      <span
                        className={participantDotClass(participant.status)}
                        aria-hidden="true"
                      />
                      <span>
                        {statusWord}
                        {participant.handle ? ` · ${participant.handle}` : ""}
                      </span>
                    </span>
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="nw-desk-empty">No participants loaded.</p>
      )}

      <div className="nw-legend">
        <span className="nw-micro">READING THE DOTS</span>
        <div className="nw-legend-items">
          <span className="nw-legend-item">
            <span className="nw-dot nw-dot-ready" aria-hidden="true" />
            <span>ready</span>
          </span>
          <span className="nw-legend-item">
            <span className="nw-dot nw-dot-reading" aria-hidden="true" />
            <span>reading</span>
          </span>
          <span className="nw-legend-item">
            <span className="nw-dot nw-dot-dissent" aria-hidden="true" />
            <span>dissent</span>
          </span>
        </div>
      </div>

      <div className="nw-session-footer">
        <span className="nw-micro">SESSION</span>
        <span className="nw-session-value">
          {roomId !== null && watermarkSeq !== null
            ? `${roomId} · seq ${watermarkSeq}`
            : loading
              ? "Loading session…"
              : "Session inactive"}
        </span>
      </div>
    </aside>
  );
}

export interface RosterProps {
  readonly participants: readonly RosterParticipant[];
  readonly counts: RosterCounts | null;
  readonly selectedPrincipalId: string | null;
  readonly onSelectPrincipal: (principalId: string | null) => void;
  readonly loading?: boolean;
  readonly roomId?: string | null;
  readonly watermarkSeq?: number | null;
}

export function Roster({
  participants,
  counts,
  selectedPrincipalId,
  onSelectPrincipal,
  loading = false,
  roomId = null,
  watermarkSeq = null,
}: RosterProps) {
  const listRef = useRef<HTMLElement | null>(null);
  const focusedTargetRef = useRef<{ target: string; index: number } | null>(null);
  const prevPrincipalIdsRef = useRef<readonly string[]>(
    participants.map((participant) => participant.principal_id),
  );

  const handleListElement = useCallback((element: HTMLElement | null) => {
    listRef.current = element;
  }, []);

  const handleRosterFocus = useCallback(
    (event: FocusEvent<HTMLElement>) => {
      const button =
        event.target instanceof HTMLElement
          ? event.target.closest<HTMLButtonElement>("button.nw-agent-row")
          : null;
      const target = button?.getAttribute("data-roster-target");
      if (!target) {
        return;
      }
      const index =
        target === "all"
          ? -1
          : participants.findIndex((participant) => participant.principal_id === target);
      focusedTargetRef.current = { target, index };
    },
    [participants],
  );

  const handleRosterBlur = useCallback((event: FocusEvent<HTMLElement>) => {
    const list = listRef.current;
    const next = event.relatedTarget;
    const blurredToWhitespace =
      next === null &&
      event.target instanceof Node &&
      event.target.isConnected &&
      document.hasFocus();
    if (blurredToWhitespace || (next instanceof Node && list && !list.contains(next))) {
      focusedTargetRef.current = null;
    }
  }, []);

  useLayoutEffect(() => {
    const currentIds = participants.map((participant) => participant.principal_id);
    const prevIds = prevPrincipalIdsRef.current;
    prevPrincipalIdsRef.current = currentIds;

    if (loading) {
      return;
    }

    const tracked = focusedTargetRef.current;
    if (!tracked || tracked.target === "all") {
      return;
    }

    const wasPresent = prevIds.includes(tracked.target);
    const isStillPresent = currentIds.includes(tracked.target);
    if (!wasPresent || isStillPresent) {
      return;
    }

    const list = listRef.current;
    if (!list) {
      focusedTargetRef.current = null;
      return;
    }

    const active = document.activeElement;
    const focusDropped = !active || active === document.body || !list.contains(active);
    if (!focusDropped) {
      return;
    }

    const buttons = Array.from(list.querySelectorAll<HTMLButtonElement>("button.nw-agent-row"));
    if (buttons.length === 0) {
      focusedTargetRef.current = null;
      return;
    }

    // buttons[0] is ALL DISPATCHES; participant buttons start at index 1.
    const fallbackParticipantIndex = Math.min(tracked.index, Math.max(currentIds.length - 1, 0));
    const fallbackButton =
      currentIds.length > 0 ? (buttons[fallbackParticipantIndex + 1] ?? buttons[0]) : buttons[0];
    if (fallbackButton) {
      const nextTarget = fallbackButton.getAttribute("data-roster-target") ?? "all";
      focusedTargetRef.current = {
        target: nextTarget,
        index: nextTarget === "all" ? -1 : fallbackParticipantIndex,
      };
      fallbackButton.focus();
    }
  }, [loading, participants]);

  const handleRosterKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    const list = listRef.current;
    if (!list) {
      focusedTargetRef.current = null;
      return;
    }
    const buttons = Array.from(list.querySelectorAll<HTMLButtonElement>("button.nw-agent-row"));
    if (buttons.length === 0) {
      return;
    }
    const active =
      event.target instanceof HTMLElement
        ? event.target.closest<HTMLButtonElement>("button.nw-agent-row")
        : null;
    const currentIndex = active ? buttons.indexOf(active) : -1;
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
  };

  return (
    <RosterView
      participants={participants}
      counts={counts}
      selectedPrincipalId={selectedPrincipalId}
      onSelectPrincipal={onSelectPrincipal}
      onListElement={handleListElement}
      onRosterKeyDown={handleRosterKeyDown}
      onRosterFocus={handleRosterFocus}
      onRosterBlur={handleRosterBlur}
      loading={loading}
      roomId={roomId}
      watermarkSeq={watermarkSeq}
    />
  );
}
