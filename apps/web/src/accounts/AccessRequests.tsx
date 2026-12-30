import { useLayoutEffect, useRef } from "react";
import type { AccessRequestList, PendingRequest } from "../api/accountAccess";

export type Review = { request: PendingRequest; enabled: boolean; declining: boolean };

export function AccessRequests({ titleId, queue, review, busy }: {
  titleId: string;
  queue: AccessRequestList;
  review: (selection: Review) => void;
  busy: boolean;
}) {
  if (!queue.requests.length) return queue.enabled ? <p className="request-empty">No pending access requests.</p> : null;
  return <details className="request-queue" id={titleId + "-requests"}>
    <summary>Access requests ({queue.requests.length})</summary>
    {queue.requests.map((request) => <div key={request.request_id} className="account-row">
      <div><strong><bdi>{request.display_name || "Name missing"}</bdi></strong><small>{request.email}</small></div>
      <button className="account-action" type="button" disabled={busy} aria-label={"Review request from " + (request.display_name || request.email)}
        id={titleId + "-" + request.request_id} onClick={() => review({ request, enabled: queue.enabled, declining: false })}>Review</button>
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

export function RequestReview({ selection, busy, approve, decline, beginDecline, cancel, titleId }: {
  selection: Review;
  titleId: string;
  busy: boolean;
  approve: (username: string, displayName: string) => void;
  beginDecline: () => void;
  decline: () => void;
  cancel: () => void;
}) {
  const { request, enabled, declining } = selection;
  const confirming = useRef(false);
  useLayoutEffect(() => {
    const target = declining ? "-confirm" : confirming.current ? "-decline" : "-request";
    document.getElementById(titleId + target)?.focus();
    confirming.current = declining;
  }, [declining, titleId]);
  return <form className="account-form request-review" method="post" onSubmit={(event) => {
    event.preventDefault();
    if (declining || !enabled || busy) return;
    const fields = new FormData(event.currentTarget);
    approve(String(fields.get("username")), String(fields.get("display_name")));
  }}>
    <div tabIndex={-1} id={titleId + "-request"}>
      <strong><bdi>{request.display_name || "Name missing"}</bdi></strong>
      <div>{request.email}</div>
      <small>Requested {new Date(request.created_at).toLocaleDateString(undefined, { dateStyle: "medium" })}</small>
      {request.reason ? <blockquote dir="auto">{request.reason}</blockquote> : <p>Reason missing.</p>}
    </div>
    {enabled && <fieldset className="request-fields" hidden={declining} disabled={declining || busy}>
      <MemberFields request={request} hint={titleId + "-username"} />
      <p>We’ll email a setup code to the address above. Invite this person to rooms separately.</p>
    </fieldset>}
    {declining ? <p id={titleId + "-confirm"} tabIndex={-1}>This deletes the request without sending an email.</p> :
      !enabled && <p>Invitations are paused. You can still decline this request.</p>}
    <div className="account-actions">
      {!declining && enabled && <button className="account-primary" disabled={busy}>Approve and invite</button>}
      {declining ? <button key="confirm" type="button" className="account-primary"
        disabled={busy} onClick={decline}>Decline request</button> :
        <button key="decline" id={titleId + "-decline"} className="account-action" type="button"
          disabled={busy} onClick={beginDecline}>Decline</button>}
      <button className="account-action" type="button" disabled={busy} onClick={cancel}>Cancel</button>
    </div>
  </form>;
}
