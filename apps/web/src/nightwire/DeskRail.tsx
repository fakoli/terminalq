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

export function DeskRail({
  participants,
  filedCount,
  agentCount,
  selectedAgentId,
  onSelectAgent,
  sessionId,
  openedAt,
  isConvening = false,
  loading = false,
}: DeskRailProps) {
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

  return (
    <aside
      className="nightwire-desk"
      aria-label="The desk"
      aria-busy={loading || undefined}
      data-filter-agent={activeAgentId ?? "ALL"}
    >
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

            return (
              <button
                key={agent.principal_id}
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
          })}
        </div>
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
