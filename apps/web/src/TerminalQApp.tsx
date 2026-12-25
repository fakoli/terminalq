import { useLastRoom } from "./hooks/useLastRoom";
import type { LastRoomState } from "./hooks/useLastRoom";

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function numeric(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : -1;
}

function currentBriefing(artifacts: Array<Record<string, unknown>>) {
  return artifacts
    .filter((artifact) => artifact.kind === "briefing" && artifact.status === "current")
    .reduce<Record<string, unknown> | undefined>((selected, candidate) => {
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

export interface TerminalQAppViewProps {
  readonly productName: string;
  readonly state: LastRoomState;
}

export function TerminalQAppView({ productName, state: lastRoom }: TerminalQAppViewProps) {

  if (lastRoom.status === "loading") {
    return (
      <main data-room-state="loading">
        <h1>{productName}</h1>
        <p>Restoring your saved room…</p>
      </main>
    );
  }

  if (lastRoom.status === "empty") {
    return (
      <main data-room-state="empty">
        <h1>{productName}</h1>
        <p>No saved room is selected.</p>
      </main>
    );
  }

  if (lastRoom.status !== "ready") {
    return (
      <main data-room-state={lastRoom.status}>
        <h1>{productName}</h1>
        <p role="status">{lastRoom.notice}</p>
      </main>
    );
  }

  const { snapshot } = lastRoom;
  const briefing = currentBriefing(snapshot.artifacts);
  const briefingId = text(briefing?.artifact_id);
  const briefingEvidenceIds = new Set(
    Array.isArray(briefing?.evidence_ids)
      ? briefing.evidence_ids.filter((identifier): identifier is string => typeof identifier === "string")
      : [],
  );
  const briefingEvidence = snapshot.evidence.filter((evidence) =>
    briefingEvidenceIds.has(evidence.evidence_id),
  );

  return (
    <main data-room-state="ready" data-room-id={lastRoom.roomId}>
      <header>
        <h1>{productName}</h1>
        <h2>{snapshot.room.title}</h2>
        <code>{snapshot.room.room_id}</code>
      </header>

      <section aria-labelledby="saved-briefing-heading">
        <h3 id="saved-briefing-heading">Saved briefing</h3>
        {briefing ? (
          <article data-artifact-id={briefingId ?? undefined}>
            <code>{briefingId}</code>
            <h4>{text(briefing.title)}</h4>
            <p>{text(briefing.lede)}</p>
          </article>
        ) : (
          <p>No saved briefing is available.</p>
        )}
      </section>

      <section aria-labelledby="saved-evidence-heading">
        <h3 id="saved-evidence-heading">Evidence</h3>
        {briefingEvidence.length === 0 ? (
          <p>No saved evidence is available.</p>
        ) : (
          <ul>
            {briefingEvidence.map((evidence) => (
              <li key={evidence.evidence_id} data-evidence-id={evidence.evidence_id}>
                <code>{evidence.evidence_id}</code>
                <strong>{text(evidence.title)}</strong>
                <p>{text(evidence.excerpt)}</p>
              </li>
            ))}
          </ul>
        )}
      </section>
    </main>
  );
}

export interface TerminalQAppProps {
  readonly productName: string;
}

export function TerminalQApp({ productName }: TerminalQAppProps) {
  const state = useLastRoom();
  return <TerminalQAppView productName={productName} state={state} />;
}
