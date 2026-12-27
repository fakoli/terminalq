import type { MastheadPrivacyTriggerProps } from "../AppPrivacyController";

export type NightWireMode = "synthetic" | "live";

export interface MastheadProps {
  /** Session identifier rendered as `SESS {sessionId}`. */
  readonly sessionId: string;
  /** RFC 3339 / ISO-8601 timestamp formatted statically as `opened HH:MM UTC`. */
  readonly openedAt: string;
  /** Operating mode controlling the outlined masthead badge (`SYNTHETIC DEMO` or `LIVE`). */
  readonly mode: NightWireMode;
  /** Optional editorial wordmark; defaults to `TerminalQ`. */
  readonly productName?: string;
  /** Optional mono wire subtitle; defaults to `PRIVATE WIRE`. */
  readonly subtitle?: string;
  /** Optional visible masthead `PRIVACY [N]` trigger wired to the room-scoped privacy drawer. */
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
}

const ISO_TIMESTAMP_PATTERN =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d{1,9})?)?(Z|[+-]\d{2}:\d{2})$/;

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function parseStrictUtcTimestamp(iso: string): Date | null {
  const match = ISO_TIMESTAMP_PATTERN.exec(iso.trim());
  if (!match) {
    return null;
  }

  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = match[6] === undefined ? 0 : Number(match[6]);
  const offset = match[7]!;

  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59) {
    return null;
  }

  // Validate calendar date against rollover (e.g. Feb 30).
  const calendarCheck = new Date(Date.UTC(year, month - 1, day));
  if (
    calendarCheck.getUTCFullYear() !== year ||
    calendarCheck.getUTCMonth() !== month - 1 ||
    calendarCheck.getUTCDate() !== day
  ) {
    return null;
  }

  if (offset !== "Z") {
    const offsetHour = Number(offset.slice(1, 3));
    const offsetMinute = Number(offset.slice(4, 6));
    if (offsetHour > 23 || offsetMinute > 59) {
      return null;
    }
  }

  const epochMs = Date.parse(iso.trim());
  if (!Number.isFinite(epochMs)) {
    return null;
  }

  return new Date(epochMs);
}

/** Format an RFC 3339 timestamp statically in UTC as `opened HH:MM UTC`. */
export function formatOpenedUtc(openedAt: string): string {
  const parsed = parseStrictUtcTimestamp(openedAt);
  if (!parsed) {
    return "opened — UTC";
  }
  const hh = pad2(parsed.getUTCHours());
  const mm = pad2(parsed.getUTCMinutes());
  return `opened ${hh}:${mm} UTC`;
}

export function Masthead({
  sessionId,
  openedAt,
  mode,
  productName = "TerminalQ",
  subtitle = "PRIVATE WIRE",
  privacyTrigger,
}: MastheadProps) {
  const normalizedSession = sessionId.trim();
  const sessionLabel = normalizedSession ? `SESS ${normalizedSession}` : "SESS —";
  const badgeLabel = mode === "synthetic" ? "SYNTHETIC DEMO" : "LIVE";
  const parsedOpenedAt = parseStrictUtcTimestamp(openedAt);
  const openedLabel = parsedOpenedAt
    ? `opened ${pad2(parsedOpenedAt.getUTCHours())}:${pad2(parsedOpenedAt.getUTCMinutes())} UTC`
    : "opened — UTC";
  const safePendingCount =
    privacyTrigger && Number.isSafeInteger(privacyTrigger.pendingCount) && privacyTrigger.pendingCount > 0
      ? privacyTrigger.pendingCount
      : 0;

  return (
    <header className="nightwire-masthead" data-mode={mode}>
      <div className="nightwire-masthead-brand">
        <h1 className="nightwire-wordmark">{productName}</h1>
        <span className="nightwire-masthead-sub">{subtitle}</span>
      </div>

      <div className="nightwire-masthead-meta">
        <span className="nightwire-badge">{badgeLabel}</span>
        {privacyTrigger ? (
          <button
            ref={privacyTrigger.buttonRef}
            type="button"
            className="nightwire-masthead-privacy"
            data-testid="masthead-privacy-button"
            aria-haspopup="dialog"
            aria-expanded={privacyTrigger.open}
            aria-controls={privacyTrigger.open ? privacyTrigger.controlsId : undefined}
            onClick={privacyTrigger.onToggle}
          >
            <span>PRIVACY</span>{" "}
            <span
              className={`nightwire-masthead-privacy-count${safePendingCount === 0 ? " is-zero" : ""}`}
              data-testid="masthead-privacy-count"
              aria-label={
                safePendingCount === 1
                  ? "1 pending item"
                  : `${safePendingCount} pending items`
              }
            >
              {safePendingCount}
            </span>
          </button>
        ) : null}
        <span className="nightwire-session">{sessionLabel}</span>
        <span className="nightwire-clock">
          <span className="nightwire-clock-mark" aria-hidden="true" />
          <time dateTime={parsedOpenedAt ? openedAt.trim() : undefined}>{openedLabel}</time>
        </span>
      </div>
    </header>
  );
}
