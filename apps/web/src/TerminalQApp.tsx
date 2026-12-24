import { useLastRoom } from "./hooks/useLastRoom";

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

export function TerminalQApp() {
  const lastRoom = useLastRoom();

  if (lastRoom.status === "loading") {
    return (
      <main data-room-state="loading">
        <h1>TerminalQ</h1>
        <p>Restoring your saved room…</p>
      </main>
    );
  }

  if (lastRoom.status === "empty") {
    return (
      <main data-room-state="empty">
        <h1>TerminalQ</h1>
        <p>No saved room is selected.</p>
      </main>
    );
  }

  if (lastRoom.status !== "ready") {
    return (
      <main data-room-state={lastRoom.status}>
        <h1>TerminalQ</h1>
        <p role="status">{lastRoom.notice}</p>
      </main>
    );
  }

  const { snapshot } = lastRoom;
  const briefing = snapshot.artifacts.find((artifact) => artifact.kind === "briefing");

  return (
    <main data-room-state="ready" data-room-id={lastRoom.roomId}>
      <header>
        <h1>TerminalQ</h1>
        <h2>{snapshot.room.title}</h2>
        <code>{snapshot.room.room_id}</code>
      </header>

      <section aria-labelledby="saved-briefing-heading">
        <h3 id="saved-briefing-heading">Saved briefing</h3>
        {briefing ? (
          <article data-artifact-id={briefing.artifact_id}>
            <code>{briefing.artifact_id}</code>
            <h4>{text(briefing.title)}</h4>
            <p>{text(briefing.lede)}</p>
          </article>
        ) : (
          <p>No saved briefing is available.</p>
        )}
      </section>

      <section aria-labelledby="saved-evidence-heading">
        <h3 id="saved-evidence-heading">Evidence</h3>
        {snapshot.evidence.length === 0 ? (
          <p>No saved evidence is available.</p>
        ) : (
          <ul>
            {snapshot.evidence.map((evidence) => (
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
