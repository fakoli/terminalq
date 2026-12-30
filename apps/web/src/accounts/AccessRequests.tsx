import { useLayoutEffect, useRef, useState } from "react";
import type { AccessRequestList, PendingRequest } from "../api/accountAccess";

export type Review = { request: PendingRequest; enabled: boolean };

export function AccessRequests({ queue, review, busy }: {
  queue: AccessRequestList;
  review: (selection: Review) => void;
  busy: boolean;
}) {
  if (!queue.requests.length) return queue.enabled ? <p className="request-empty">No pending access requests.</p> : null;
  return <details className="request-queue">
    <summary>Access requests ({queue.requests.length})</summary>
    {queue.requests.map((request) => <div key={request.request_id} className="account-row">
      <div><strong><bdi>{request.display_name}</bdi></strong><small>{request.email}</small></div>
      <button className="account-action" type="button" disabled={busy} aria-label={"Review request from " + request.display_name}
        onClick={() => review({ request, enabled: queue.enabled })}>Review</button>
    </div>)}
  </details>;
}

export function MemberFields({ request, hint }: { request?: PendingRequest; hint: string }) {
  const suggestion = request?.display_name.toLowerCase().replace(/[^a-z0-9]+/g, "-")
    .replace(/^[^a-z]+/, "").slice(0, 32).replace(/-+$/, "");
  return <>
    <label className="account-field">Display name
      <input name="display_name" autoComplete="off" required maxLength={80} defaultValue={request?.display_name} />
    </label>
    <label className="account-field">Username
      <input name="username" required autoComplete="off" spellCheck={false} autoCapitalize="none"
        defaultValue={suggestion && suggestion.length >= 3 ? suggestion : ""}
        pattern="[a-zA-Z][a-zA-Z0-9_\-]{2,31}" aria-describedby={hint} />
      <small id={hint}>Start with a letter. Use 3 to 32 letters, numbers, dashes or underscores.</small>
    </label>
  </>;
}

interface RequestReviewProps {
  selection: Review;
  hint: string;
  busy: boolean;
  approve: (username: string, displayName: string) => void;
  decline: () => void;
  cancel: () => void;
}

function useRequestReview() {
  const [declining, setDeclining] = useState(false);
  const summary = useRef<HTMLElement>(null);
  useLayoutEffect(() => { summary.current?.focus(); }, [declining]);
  const summaryRef = (node: HTMLElement | null) => { summary.current = node; };
  return { summaryRef, declining, setDeclining };
}

export function RequestReview(props: RequestReviewProps) {
  const { summaryRef, declining, setDeclining } = useRequestReview();
  return <ReviewForm {...props} declining={declining} setDeclining={setDeclining} summary={summaryRef} />;
}

function ReviewForm({ selection, busy, approve, decline, cancel, hint, summary, declining, setDeclining }: RequestReviewProps & {
  summary: (node: HTMLElement | null) => void;
  declining: boolean;
  setDeclining: (value: boolean) => void;
}) {
  const { request, enabled } = selection;
  return <form className="account-form request-review" method="post" onSubmit={(event) => {
    event.preventDefault();
    if (declining || !enabled || busy) return;
    const fields = new FormData(event.currentTarget);
    approve(String(fields.get("username")), String(fields.get("display_name")));
  }}>
    <div tabIndex={-1} ref={summary}>
      <strong><bdi>{request.display_name}</bdi></strong>
      <div>{request.email}</div>
      <small>Requested {new Date(request.created_at).toLocaleDateString(undefined, { dateStyle: "medium" })}</small>
      <blockquote dir="auto">{request.reason}</blockquote>
    </div>
    {enabled && <fieldset className="request-fields" hidden={declining} disabled={declining || busy}>
      <MemberFields request={request} hint={hint} />
      <p>We’ll email a setup code to the address above. Invite this person to rooms separately.</p>
    </fieldset>}
    {declining ? <p>This deletes the request without sending an email.</p> :
      !enabled && <p>Invitations are paused. You can still decline this request.</p>}
    <div className="account-actions">
      {!declining && enabled && <button className="account-primary" disabled={busy}>Approve and invite</button>}
      {declining ? <button key="confirm" type="button" className="account-primary"
        disabled={busy} onClick={decline}>Decline request</button> :
        <button key="decline" className="account-action" type="button" disabled={busy}
          onClick={() => setDeclining(true)}>Decline</button>}
      <button className="account-action" type="button" disabled={busy}
        onClick={() => declining ? setDeclining(false) : cancel()}>Cancel</button>
    </div>
  </form>;
}
