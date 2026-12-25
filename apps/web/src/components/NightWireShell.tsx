import { useCallback, useRef, useState } from "react";
import type { KeyboardEvent, KeyboardEventHandler } from "react";

import type { LastRoomState, RoomSnapshot } from "../hooks/useLastRoom";
import type { ShellAssetState } from "../hooks/useShellAssets";

const UTC_MONTHS = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
] as const;

const SKELETON_ROSTER_SLOTS = [1, 2, 3] as const;
const SKELETON_DISPATCH_SLOTS = [1, 2] as const;
const SKELETON_SIDE_SLOTS = [1, 2, 3] as const;

type JsonRecord = Record<string, unknown>;

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function numeric(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : -1;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function integer(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) ? value : null;
}

function record(value: unknown): JsonRecord | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as JsonRecord)
    : null;
}

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcClock(iso: string | null, includeSeconds = false): string {
  if (!iso) {
    return "— UTC";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "— UTC";
  }
  const date = new Date(parsed);
  const hh = pad2(date.getUTCHours());
  const mm = pad2(date.getUTCMinutes());
  if (!includeSeconds) {
    return `${hh}:${mm} UTC`;
  }
  const ss = pad2(date.getUTCSeconds());
  return `${hh}:${mm}:${ss} UTC`;
}

function formatUtcDayMonth(iso: string | null): string {
  if (!iso) {
    return "—";
  }
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "—";
  }
  const date = new Date(parsed);
  const month = UTC_MONTHS[date.getUTCMonth()] ?? "";
  return `${pad2(date.getUTCDate())} ${month}`;
}

function participantMark(displayName: string, handle: string | null): string {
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

function selectCurrentArtifact(
  artifacts: readonly JsonRecord[],
  kind: string,
): JsonRecord | undefined {
  return artifacts
    .filter((artifact) => artifact.kind === kind && artifact.status === "current")
    .reduce<JsonRecord | undefined>((selected, candidate) => {
      if (!selected) {
        return candidate;
      }
      const candidateRank = [numeric(candidate.version), numeric(candidate.revision)];
      const selectedRank = [numeric(selected.version), numeric(selected.revision)];
      if (
        candidateRank[0] > selectedRank[0] ||
        (candidateRank[0] === selectedRank[0] && candidateRank[1] > selectedRank[1])
      ) {
        return candidate;
      }
      if (candidateRank[0] !== selectedRank[0] || candidateRank[1] !== selectedRank[1]) {
        return selected;
      }
      const candidateId = text(candidate.artifact_id) ?? "";
      const selectedId = text(selected.artifact_id) ?? "";
      return candidateId > selectedId ? candidate : selected;
    }, undefined);
}

function pluralize(count: number, singular: string, plural: string): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

function stateEyebrow(status: LastRoomState["status"]): string {
  switch (status) {
    case "empty":
      return "THE DESK IS IDLE";
    case "unavailable":
      return "ROOM UNAVAILABLE";
    case "unauthorized":
      return "SIGN-IN REQUIRED";
    case "error":
      return "DESK INTERRUPTED";
    default:
      return "NIGHT WIRE";
  }
}

function stateHeading(status: LastRoomState["status"]): string {
  switch (status) {
    case "empty":
      return "No saved room is selected.";
    case "unavailable":
      return "Saved room unavailable";
    case "unauthorized":
      return "Session authorization required";
    case "error":
      return "Could not restore saved room";
    default:
      return "Night Wire";
  }
}

function participantDotClass(status: string | null): string {
  if (status === "active") {
    return "nw-dot nw-dot-ready";
  }
  if (status === "invited") {
    return "nw-dot nw-dot-reading";
  }
  return "nw-dot nw-dot-watching";
}

function participantStatusWord(status: string | null): string {
  if (status === "active") {
    return "ready";
  }
  if (status === "invited") {
    return "reading";
  }
  return status ?? "watching";
}

function capStatusClass(capStatus: string | null): string {
  if (capStatus === "within_cap") {
    return "nw-cap-status nw-cap-status-ok";
  }
  if (capStatus === "above_cap") {
    return "nw-cap-status nw-cap-status-dissent";
  }
  return "nw-cap-status";
}

export interface NightWireShellViewProps {
  readonly productName: string;
  readonly state: LastRoomState;
  readonly assetState?: ShellAssetState;
  readonly selectedPrincipalId: string | null;
  readonly dismissedAssetKey: string | null;
  readonly onAskInputElement: (element: HTMLInputElement | null) => void;
  readonly onSelectPrincipal: (principalId: string | null) => void;
  readonly onDismissAssetNotice: (assetKey: string) => void;
  readonly onShellKeyDown: KeyboardEventHandler<HTMLElement>;
  readonly onRetry?: () => void;
}

export function NightWireShellView({
  productName,
  state,
  assetState,
  selectedPrincipalId,
  dismissedAssetKey,
  onAskInputElement,
  onSelectPrincipal,
  onDismissAssetNotice,
  onShellKeyDown,
  onRetry,
}: NightWireShellViewProps) {
  const snapshot: RoomSnapshot | null = state.status === "ready" ? state.snapshot : null;
  const isLoading = state.status === "loading";

  const briefing = snapshot ? selectCurrentArtifact(snapshot.artifacts, "briefing") : undefined;
  const mandate = snapshot ? selectCurrentArtifact(snapshot.artifacts, "mandate") : undefined;
  const mandateCap = record(mandate?.cap);
  const mandateTargets = Array.isArray(mandate?.targets) ? mandate.targets : [];
  const book = snapshot ? selectCurrentArtifact(snapshot.artifacts, "book") : undefined;
  const bookWarnings = Array.isArray(book?.warnings)
    ? book.warnings.filter((warning): warning is string => typeof warning === "string")
    : [];
  const ledger = snapshot ? selectCurrentArtifact(snapshot.artifacts, "ledger") : undefined;
  const verdict = snapshot ? selectCurrentArtifact(snapshot.artifacts, "verdict") : undefined;

  const briefingId = text(briefing?.artifact_id);
  const briefingEvidenceIds = new Set(
    Array.isArray(briefing?.evidence_ids)
      ? briefing.evidence_ids.filter(
          (identifier): identifier is string => typeof identifier === "string",
        )
      : [],
  );
  const briefingEvidence = snapshot
    ? snapshot.evidence.filter((evidence) => briefingEvidenceIds.has(evidence.evidence_id))
    : [];

  const activeParticipant =
    snapshot && selectedPrincipalId
      ? snapshot.participants.find(
          (participant) => text(participant.principal_id) === selectedPrincipalId,
        ) ?? null
      : null;

  const activeFilterPrincipalId = activeParticipant ? selectedPrincipalId : null;
  const activeFilterName = activeParticipant ? text(activeParticipant.display_name) : null;

  const visibleContributions = snapshot
    ? activeFilterPrincipalId
      ? snapshot.contributions.filter((contribution) => {
          const author = record(contribution.author);
          return text(author?.principal_id) === activeFilterPrincipalId;
        })
      : snapshot.contributions
    : [];

  const assetFailures = assetState?.status === "degraded" ? assetState.failures : [];
  const assetSignature = assetFailures.map((failure) => `${failure.kind}:${failure.name}`).join("|");
  const showAssetNotice = assetFailures.length > 0 && dismissedAssetKey !== assetSignature;

  const modeBadgeLabel = snapshot
    ? snapshot.synthetic
      ? "SYNTHETIC DEMO"
      : "LIVE"
    : "NIGHT WIRE";

  const mastheadClockLabel = snapshot
    ? `opened ${formatUtcClock(snapshot.room.created_at)}`
    : isLoading
      ? "opening wire…"
      : "standby · UTC";

  const participantCount = snapshot ? integer(snapshot.counts.participants) : null;
  const contributionCount = snapshot ? integer(snapshot.counts.contributions) : null;
  const dissentCount = snapshot ? integer(snapshot.counts.dissent_items) : null;
  const roomEvidenceCount = snapshot ? integer(snapshot.counts.evidence_items) : null;

  const firstQuestion = snapshot?.contributions.find(
    (contribution) => text(contribution.kind) === "message",
  );

  const liveAnnouncement = activeFilterName
    ? `Showing contributions from ${activeFilterName}.`
    : "";

  return (
    <div className="nw-shell" data-theme="night-wire" onKeyDown={onShellKeyDown}>
      <a className="nw-skip-link" href="#night-wire-main">
        Skip to the wire
      </a>

      <header className="nw-masthead">
        <div className="nw-masthead-brand">
          <h1 className="nw-wordmark">{productName}</h1>
          <span className="nw-masthead-sub">PRIVATE WIRE</span>
        </div>

        <div className="nw-masthead-meta">
          <span className="nw-mode-badge">{modeBadgeLabel}</span>
          {snapshot ? (
            <span className="nw-mast-session">ROOM {snapshot.room.room_id}</span>
          ) : (
            <span className="nw-mast-session">{isLoading ? "RESTORING…" : "NO ACTIVE ROOM"}</span>
          )}
          <span className="nw-mast-clock">
            <span className="nw-clock-mark" aria-hidden="true" />
            <span>{mastheadClockLabel}</span>
          </span>
        </div>
      </header>

      {showAssetNotice ? (
        <section
          className="nw-asset-notice"
          role="status"
          aria-label="Shell asset notice"
          data-asset-status="degraded"
        >
          <div className="nw-asset-notice-body">
            <span className="nw-asset-tag">ASSET FALLBACK</span>
            <span>
              Fallback shell styling or typography is active because the following assets failed to
              load: {assetFailures.map((failure) => failure.name).join(", ")}. The reading surface
              remains usable.
            </span>
          </div>
          <button
            type="button"
            className="nw-asset-dismiss"
            onClick={() => onDismissAssetNotice(assetSignature)}
          >
            Dismiss
          </button>
        </section>
      ) : null}

      <div className="nw-grid">
        <aside className="nw-desk-rail" aria-label="The desk" aria-busy={isLoading || undefined}>
          <div className="nw-rail-head">
            <h2 className="nw-micro nw-rail-heading">THE DESK</h2>
            {isLoading ? (
              <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-30" aria-hidden="true" />
            ) : (
              <span className="nw-micro">
                {participantCount !== null
                  ? `${participantCount} ${participantCount === 1 ? "PARTICIPANT" : "PARTICIPANTS"}`
                  : "0 PARTICIPANTS"}
              </span>
            )}
          </div>

          {isLoading ? (
            <div className="nw-roster-list">
              <p className="nw-sr-only">Loading desk roster…</p>
              {SKELETON_ROSTER_SLOTS.map((slot) => (
                <div key={slot} className="nw-skeleton-row" aria-hidden="true">
                  <span className="nw-skeleton-square" />
                  <span className="nw-skeleton-stack">
                    <span className="nw-skeleton-bar nw-skeleton-w-65" />
                    <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-80" />
                  </span>
                </div>
              ))}
            </div>
          ) : snapshot && snapshot.participants.length > 0 ? (
            <ul className="nw-roster-list">
              <li>
                <button
                  type="button"
                  className="nw-agent-row"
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
                      <span>
                        {contributionCount !== null ? `${contributionCount} filed` : "full wire"}
                      </span>
                    </span>
                  </span>
                </button>
              </li>

              {snapshot.participants.map((participant) => {
                const principalId = text(participant.principal_id) ?? "";
                const displayName = text(participant.display_name) ?? principalId;
                const handle = text(participant.handle);
                const specialty = text(participant.specialty) ?? text(participant.role) ?? "desk";
                const status = text(participant.status);
                const isSelected = activeFilterPrincipalId === principalId;
                const statusWord = participantStatusWord(status);

                return (
                  <li key={principalId}>
                    <button
                      type="button"
                      className="nw-agent-row"
                      aria-pressed={isSelected}
                      onClick={() =>
                        onSelectPrincipal(isSelected ? null : principalId)
                      }
                    >
                      <span className="nw-agent-mark" aria-hidden="true">
                        {participantMark(displayName, handle)}
                      </span>
                      <span className="nw-agent-body">
                        <span className="nw-agent-callsign">{displayName}</span>
                        <span className="nw-agent-role">{specialty}</span>
                        <span className="nw-agent-status">
                          <span
                            className={participantDotClass(status)}
                            aria-hidden="true"
                          />
                          <span>
                            {statusWord}
                            {handle ? ` · ${handle}` : ""}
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
              {snapshot
                ? `${snapshot.room.room_id} · seq ${snapshot.watermark.event_seq}`
                : isLoading
                  ? "Loading session…"
                  : "Session inactive"}
            </span>
          </div>
        </aside>

        <main
          id="night-wire-main"
          className="nw-wire"
          aria-label="The wire"
          aria-busy={isLoading || undefined}
          data-room-state={state.status}
          data-room-id={snapshot ? state.roomId : undefined}
        >
          <div className="nw-wire-top">
            <div className="nw-wire-top-left">
              <span className="nw-micro">THE WIRE</span>
              <span className="nw-wire-thread-id">
                {snapshot
                  ? `PROFILE ${snapshot.room.profile} · REV ${snapshot.revision}`
                  : isLoading
                    ? "FIRST PAINT"
                    : "STANDBY"}
              </span>
            </div>
            <span className="nw-wire-filter-label">
              {activeFilterName
                ? `Participant filter · ${activeFilterName}`
                : "Filter · All participants"}
            </span>
          </div>

          <div className="nw-sr-only" aria-live="polite">
            {liveAnnouncement}
          </div>

          <div className="nw-wire-scroll">
            {isLoading ? (
              <>
                <section className="nw-room-header" aria-label="Restoring room">
                  <span className="nw-micro">THE QUESTION</span>
                  <p className="nw-question-meta">Restoring your saved room…</p>
                  <div className="nw-skeleton-stack" aria-hidden="true">
                    <span className="nw-skeleton-bar nw-skeleton-bar-lg nw-skeleton-w-80" />
                    <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-45" />
                  </div>
                </section>

                <section className="nw-lede-card" aria-label="Loading briefing">
                  <div className="nw-lede-slug">
                    <div className="nw-lede-slug-left">
                      <span className="nw-lede-heading">THE DESK IS READING…</span>
                      <span className="nw-slug-sep" aria-hidden="true">
                        ·
                      </span>
                      <span className="nw-slug-italic">awaiting snapshot</span>
                    </div>
                    <span className="nw-micro">UTC</span>
                  </div>
                  <div className="nw-skeleton-stack" aria-hidden="true">
                    <span className="nw-skeleton-bar nw-skeleton-bar-lg nw-skeleton-w-65" />
                    <span className="nw-skeleton-bar nw-skeleton-w-full" />
                    <span className="nw-skeleton-bar nw-skeleton-w-80" />
                  </div>
                  <div className="nw-verdict-strip" aria-hidden="true">
                    <div className="nw-verdict-cell">
                      <span className="nw-micro">VERDICT</span>
                      <span className="nw-skeleton-bar nw-skeleton-w-65" />
                    </div>
                    <div className="nw-verdict-cell">
                      <span className="nw-micro">POSTURE</span>
                      <span className="nw-skeleton-bar nw-skeleton-w-45" />
                    </div>
                    <div className="nw-verdict-cell">
                      <span className="nw-micro">CONFIDENCE</span>
                      <span className="nw-skeleton-bar nw-skeleton-w-65" />
                    </div>
                  </div>
                </section>

                <section className="nw-dispatch-section" aria-label="Loading dispatches">
                  <div className="nw-section-head">
                    <h2 className="nw-section-heading">DISPATCHES FILED</h2>
                    <span className="nw-micro">loading rail…</span>
                  </div>
                  <div className="nw-dispatch-stack" aria-hidden="true">
                    {SKELETON_DISPATCH_SLOTS.map((slot) => (
                      <div key={slot} className="nw-dispatch-card">
                        <span className="nw-detent nw-detent-pending">·</span>
                        <div className="nw-skeleton-stack">
                          <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-45" />
                          <span className="nw-skeleton-bar nw-skeleton-bar-lg nw-skeleton-w-65" />
                          <span className="nw-skeleton-bar nw-skeleton-w-full" />
                        </div>
                      </div>
                    ))}
                  </div>
                </section>
              </>
            ) : state.status === "empty" ? (
              <section className="nw-state-card nw-state-card-amber" aria-label="Idle desk">
                <span className="nw-micro">{stateEyebrow(state.status)}</span>
                <h2 className="nw-state-title">{stateHeading(state.status)}</h2>
                <p className="nw-state-copy">
                  Select an existing room or run local setup to seed a Night Wire room. Empty
                  workspaces do not display invented portfolio data.
                </p>
                {onRetry ? (
                  <div className="nw-state-actions">
                    <button type="button" className="nw-button-secondary" onClick={onRetry}>
                      Check again
                    </button>
                  </div>
                ) : null}
              </section>
            ) : state.status !== "ready" || !snapshot ? (
              <section
                className="nw-state-card nw-state-card-error"
                aria-label="Room status notice"
              >
                <span className="nw-micro">{stateEyebrow(state.status)}</span>
                <h2 className="nw-state-title">{stateHeading(state.status)}</h2>
                <p className="nw-state-copy" role="status">
                  {state.notice}
                </p>
                {onRetry ? (
                  <div className="nw-state-actions">
                    <button type="button" className="nw-button-secondary" onClick={onRetry}>
                      Retry restore
                    </button>
                  </div>
                ) : null}
              </section>
            ) : (
              <>
                <header className="nw-room-header">
                  <div className="nw-room-title-row">
                    <h2 className="nw-room-title">{snapshot.room.title}</h2>
                    <code className="nw-room-code">{snapshot.room.room_id}</code>
                  </div>
                  {firstQuestion ? (
                    <p className="nw-question-text">{text(firstQuestion.body)}</p>
                  ) : null}
                  <span className="nw-question-meta">
                    captured {formatUtcClock(snapshot.watermark.captured_at, true)} ·{" "}
                    {participantCount !== null
                      ? pluralize(participantCount, "participant", "participants")
                      : "room ready"}
                    {dissentCount !== null
                      ? ` · ${pluralize(dissentCount, "dissent", "dissents")}`
                      : ""}
                  </span>
                </header>

                <section
                  className="nw-lede-card"
                  aria-labelledby="saved-briefing-heading"
                >
                  <div className="nw-lede-slug">
                    <div className="nw-lede-slug-left">
                      <h3 id="saved-briefing-heading" className="nw-lede-heading">
                        Saved briefing
                      </h3>
                      <span className="nw-slug-sep" aria-hidden="true">
                        ·
                      </span>
                      <span className="nw-slug-italic">the lede</span>
                    </div>
                    {briefingId ? <code className="nw-room-code">{briefingId}</code> : null}
                  </div>

                  {briefing ? (
                    <article data-artifact-id={briefingId ?? undefined}>
                      <h4 className="nw-lede-headline">{text(briefing.title)}</h4>
                      <p className="nw-lede-body">{text(briefing.lede)}</p>
                    </article>
                  ) : (
                    <p className="nw-state-copy">No saved briefing is available.</p>
                  )}

                  {verdict ? (
                    <>
                      <div className="nw-verdict-strip">
                        <div className="nw-verdict-cell">
                          <span className="nw-micro">VERDICT</span>
                          <span className="nw-verdict-value">{text(verdict.verdict)}</span>
                        </div>
                        <div className="nw-verdict-cell">
                          <span className="nw-micro">POSTURE</span>
                          <span className="nw-verdict-value nw-verdict-value-amber">
                            {text(verdict.verdict_code)}
                          </span>
                        </div>
                        <div className="nw-verdict-cell">
                          <span className="nw-micro">CONFIDENCE</span>
                          <span className="nw-verdict-value">{text(verdict.confidence_label)}</span>
                        </div>
                      </div>

                      {Array.isArray(verdict.dissent) && verdict.dissent.length > 0
                        ? verdict.dissent.map((item) => {
                            const entry = record(item);
                            const dissentId = text(entry?.dissent_id) ?? "dissent";
                            const contributor = record(entry?.contributor);
                            const authorName = text(contributor?.display_name) ?? "Desk";
                            const serverLabel = text(entry?.label) ?? "dissent";
                            return (
                              <div
                                key={dissentId}
                                className="nw-dissent-line"
                                aria-label="Verdict dissent"
                              >
                                <span className="nw-dissent-tag">{serverLabel}</span>
                                <p className="nw-dissent-text">
                                  {authorName}: {text(entry?.position)} {text(entry?.rationale)}
                                </p>
                              </div>
                            );
                          })
                        : null}
                    </>
                  ) : null}
                </section>

                <section className="nw-dispatch-section" aria-labelledby="dispatches-heading">
                  <div className="nw-section-head">
                    <h3 id="dispatches-heading" className="nw-section-heading">
                      Dispatches filed
                    </h3>
                    <span className="nw-micro">
                      {contributionCount !== null ? `${contributionCount} filed` : "0 filed"} ·{" "}
                      {dissentCount !== null ? pluralize(dissentCount, "dissent", "dissents") : "0 dissents"}
                    </span>
                  </div>

                  {visibleContributions.length === 0 ? (
                    <p className="nw-desk-empty">
                      No dispatches match the current participant filter.
                    </p>
                  ) : (
                    <div className="nw-dispatch-stack">
                      {visibleContributions.map((contribution) => {
                        const contributionId = text(contribution.contribution_id) ?? "contribution";
                        const author = record(contribution.author);
                        const authorName = text(author?.display_name) ?? "Participant";
                        const authorHandle = text(author?.handle);
                        const stance = text(contribution.stance);
                        const isDissent = stance === "challenges";
                        const status = text(contribution.status);
                        const headingId = `dispatch-head-${contributionId}`;

                        return (
                          <article
                            key={contributionId}
                            className={`nw-dispatch-card${isDissent ? " nw-dispatch-card-dissent" : ""}`}
                            aria-labelledby={headingId}
                            data-contribution-id={contributionId}
                          >
                            <span
                              className={`nw-detent${
                                isDissent
                                  ? " nw-detent-dissent"
                                  : status === "filing"
                                    ? " nw-detent-pending"
                                    : ""
                              }`}
                              aria-hidden="true"
                            >
                              {participantMark(authorName, authorHandle)}
                            </span>

                            <div className="nw-dispatch-slug">
                              <div className="nw-lede-slug-left">
                                <span className="nw-dispatch-author">{authorName}</span>
                                <span className="nw-slug-sep" aria-hidden="true">
                                  ·
                                </span>
                                <span className="nw-slug-italic">
                                  {text(contribution.kind) ?? "dispatch"}
                                </span>
                                {isDissent ? <span className="nw-dissent-tag">DISSENT</span> : null}
                              </div>
                              <span className="nw-dispatch-meta">
                                filed {formatUtcClock(text(contribution.created_at), true)}
                              </span>
                            </div>

                            <h4 id={headingId} className="nw-dispatch-head">
                              {text(contribution.title)}
                            </h4>
                            <p className="nw-dispatch-body">{text(contribution.body)}</p>
                          </article>
                        );
                      })}
                    </div>
                  )}
                </section>

                <section
                  className="nw-evidence-section"
                  aria-labelledby="saved-evidence-heading"
                >
                  <div className="nw-section-head">
                    <h3 id="saved-evidence-heading" className="nw-section-heading">
                      Evidence
                    </h3>
                    <span className="nw-micro">
                      {briefingEvidence.length} cited
                      {roomEvidenceCount !== null ? ` · ${roomEvidenceCount} room total` : ""}
                    </span>
                  </div>

                  {briefingEvidence.length === 0 ? (
                    <p className="nw-desk-empty">No saved evidence is available.</p>
                  ) : (
                    <ul className="nw-evidence-list">
                      {briefingEvidence.map((evidence) => (
                        <li
                          key={evidence.evidence_id}
                          className="nw-evidence-item"
                          data-evidence-id={evidence.evidence_id}
                        >
                          <div className="nw-evidence-head">
                            <code className="nw-evidence-id">{evidence.evidence_id}</code>
                            <strong className="nw-evidence-title">{text(evidence.title)}</strong>
                          </div>
                          <p className="nw-evidence-excerpt">{text(evidence.excerpt)}</p>
                          <span className="nw-evidence-meta">
                            {text(evidence.source_name)} · {text(evidence.locator)} · observed{" "}
                            {formatUtcClock(text(evidence.observation_time), true)}
                          </span>
                        </li>
                      ))}
                    </ul>
                  )}
                </section>
              </>
            )}
          </div>

          <div className="nw-ask-dock">
            <form
              className="nw-ask-form"
              onSubmit={(event) => {
                event.preventDefault();
              }}
            >
              <label htmlFor="night-wire-ask-input" className="nw-sr-only">
                Ask the desk
              </label>
              <input
                id="night-wire-ask-input"
                ref={onAskInputElement}
                type="text"
                className="nw-ask-input"
                placeholder="Ask the desk — or @wire, @risk"
                disabled={!snapshot}
                aria-label="Ask the desk"
              />
              <button type="submit" className="nw-file-button" disabled={!snapshot}>
                File ↵
              </button>
            </form>
            <div className="nw-ask-hint">
              <span>↵ files · / focuses input · Esc clears filter</span>
              <span>
                {snapshot
                  ? snapshot.synthetic
                    ? "synthetic demo"
                    : "live desk"
                  : isLoading
                    ? "initializing shell"
                    : "standby"}
              </span>
            </div>
          </div>
        </main>

        <aside
          className="nw-side-rail"
          aria-label="Mandate, book and ledger"
          aria-busy={isLoading || undefined}
        >
          <section className="nw-side-panel" aria-labelledby="side-mandate-heading">
            <div className="nw-side-head">
              <h2 id="side-mandate-heading" className="nw-side-title">
                Mandate
              </h2>
              {isLoading ? (
                <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-30" aria-hidden="true" />
              ) : (
                <span className="nw-side-meta">
                  {text(mandate?.risk_band) ?? "—"}
                  {finiteNumber(mandateCap?.max_weight_pct) !== null
                    ? ` · ${finiteNumber(mandateCap?.max_weight_pct)}% max`
                    : ""}
                </span>
              )}
            </div>

            {isLoading ? (
              <div className="nw-skeleton-stack" aria-hidden="true">
                {SKELETON_SIDE_SLOTS.map((slot) => (
                  <span key={slot} className="nw-skeleton-bar nw-skeleton-w-full" />
                ))}
              </div>
            ) : mandate ? (
              <>
                <p className="nw-side-note">{text(mandate.mandate_text)}</p>
                {mandateCap ? (
                  <div className="nw-mandate-summary">
                    <div className="nw-mandate-cap-row">
                      <span>{text(mandateCap.cap_label)}</span>
                      <span className={capStatusClass(text(mandateCap.cap_status))}>
                        {text(mandateCap.cap_status)}
                      </span>
                    </div>
                    <p className="nw-mandate-detail">{text(mandateCap.cap_detail)}</p>
                  </div>
                ) : null}
                {mandateTargets.length > 0 ? (
                  <ul className="nw-target-list">
                    {mandateTargets.map((item) => {
                      const target = record(item);
                      const targetId = text(target?.target_id) ?? "target";
                      return (
                        <li key={targetId} className="nw-target-row">
                          <div className="nw-target-head">
                            <span>{text(target?.label)}</span>
                            <span>{text(target?.target_display)}</span>
                          </div>
                          <div className="nw-target-meta">
                            <span>{text(target?.status_label)}</span>
                            <span>{text(target?.detail)}</span>
                          </div>
                        </li>
                      );
                    })}
                  </ul>
                ) : null}
              </>
            ) : (
              <p className="nw-side-note">No mandate artifact loaded.</p>
            )}
          </section>

          <section className="nw-side-panel" aria-labelledby="side-book-heading">
            <div className="nw-side-head">
              <h2 id="side-book-heading" className="nw-side-title">
                The book
              </h2>
              {isLoading ? (
                <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-45" aria-hidden="true" />
              ) : book ? (
                <span className="nw-side-meta">
                  {formatUtcDayMonth(text(book.as_of))} ·{" "}
                  {text(record(book.totals)?.market_value_display) ?? "—"}
                </span>
              ) : (
                <span className="nw-side-meta">—</span>
              )}
            </div>

            {isLoading ? (
              <div className="nw-skeleton-stack" aria-hidden="true">
                {SKELETON_SIDE_SLOTS.map((slot) => (
                  <span key={slot} className="nw-skeleton-bar nw-skeleton-w-80" />
                ))}
              </div>
            ) : book && Array.isArray(book.positions) && book.positions.length > 0 ? (
              <>
                <table className="nw-book-table">
                  <caption className="nw-sr-only">The book</caption>
                  <thead>
                    <tr>
                      <th scope="col">Symbol</th>
                      <th scope="col" className="nw-book-num">
                        Weight
                      </th>
                      <th scope="col" className="nw-book-num">
                        Value
                      </th>
                      <th scope="col">Status</th>
                    </tr>
                  </thead>
                  <tbody>
                    {book.positions.map((item) => {
                      const position = record(item);
                      const positionId = text(position?.position_id) ?? "position";
                      return (
                        <tr key={positionId}>
                          <td>{text(position?.symbol) ?? "—"}</td>
                          <td className="nw-book-num">{text(position?.weight_display) ?? "—"}</td>
                          <td className="nw-book-num">
                            {text(position?.market_value_display) ?? "—"}
                          </td>
                          <td>{text(position?.status_label) ?? "—"}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>

                {bookWarnings.length > 0 ? (
                  <ul className="nw-book-warnings">
                    {bookWarnings.map((warning, index) => (
                      <li key={`${index}-${warning}`} className="nw-book-flag">
                        {warning}
                      </li>
                    ))}
                  </ul>
                ) : null}
              </>
            ) : (
              <p className="nw-side-note">No book loaded.</p>
            )}
          </section>

          <section className="nw-side-panel" aria-labelledby="side-ledger-heading">
            <div className="nw-side-head">
              <h2 id="side-ledger-heading" className="nw-side-title">
                Ledger
              </h2>
              {isLoading ? (
                <span className="nw-skeleton-bar nw-skeleton-bar-sm nw-skeleton-w-30" aria-hidden="true" />
              ) : (
                <span className="nw-side-meta">
                  {ledger && Array.isArray(ledger.entries)
                    ? pluralize(ledger.entries.length, "entry", "entries")
                    : "0 entries"}
                </span>
              )}
            </div>

            {isLoading ? (
              <div className="nw-skeleton-stack" aria-hidden="true">
                {SKELETON_SIDE_SLOTS.map((slot) => (
                  <span key={slot} className="nw-skeleton-bar nw-skeleton-w-65" />
                ))}
              </div>
            ) : ledger && Array.isArray(ledger.entries) && ledger.entries.length > 0 ? (
              <ul className="nw-ledger-list">
                {ledger.entries.map((item) => {
                  const entry = record(item);
                  const entryId = text(entry?.entry_id) ?? "entry";
                  return (
                    <li key={entryId} className="nw-ledger-row">
                      <span className="nw-ledger-tag">{text(entry?.status_label) ?? "OK"}</span>
                      <span>
                        {text(entry?.label)} ({text(entry?.amount_display)}) — {text(entry?.detail)}
                      </span>
                    </li>
                  );
                })}
              </ul>
            ) : (
              <p className="nw-side-note">No ledger entries recorded.</p>
            )}

            <p className="nw-ledger-note">
              {snapshot
                ? snapshot.synthetic
                  ? "synthetic demo · not advice"
                  : "live workspace · server-provided data"
                : "night wire shell"}
            </p>
          </section>
        </aside>
      </div>
    </div>
  );
}

export interface NightWireShellProps {
  readonly productName: string;
  readonly state: LastRoomState;
  readonly assetState?: ShellAssetState;
  readonly onRetry?: () => void;
}

export function NightWireShell({
  productName,
  state,
  assetState,
  onRetry,
}: NightWireShellProps) {
  const [selectedPrincipalId, setSelectedPrincipalId] = useState<string | null>(null);
  const [dismissedAssetKey, setDismissedAssetKey] = useState<string | null>(null);
  const askInputRef = useRef<HTMLInputElement>(null);

  const handleAskInputElement = useCallback((element: HTMLInputElement | null) => {
    askInputRef.current = element;
  }, []);

  const handleShellKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    const target = event.target as HTMLElement | null;
    const tag = target?.tagName ?? "";
    const isTyping =
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      Boolean(target?.isContentEditable);

    const hasActiveFilter =
      selectedPrincipalId !== null &&
      state.status === "ready" &&
      state.snapshot.participants.some(
        (participant) => text(participant.principal_id) === selectedPrincipalId,
      );

    if (event.key === "Escape" && hasActiveFilter) {
      event.preventDefault();
      setSelectedPrincipalId(null);
      return;
    }

    if (event.key === "/" && !isTyping && !event.ctrlKey && !event.metaKey && !event.altKey) {
      const input = askInputRef.current;
      if (input && !input.disabled) {
        event.preventDefault();
        input.focus();
      }
    }
  };

  return (
    <NightWireShellView
      productName={productName}
      state={state}
      assetState={assetState}
      selectedPrincipalId={selectedPrincipalId}
      dismissedAssetKey={dismissedAssetKey}
      onAskInputElement={handleAskInputElement}
      onSelectPrincipal={setSelectedPrincipalId}
      onDismissAssetNotice={setDismissedAssetKey}
      onShellKeyDown={handleShellKeyDown}
      onRetry={onRetry}
    />
  );
}
