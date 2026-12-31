import {
  useId, useLayoutEffect, useRef, useState, type FormEvent, type FormEventHandler, type ReactNode,
} from "react";
import { AccessRequests, MemberFields, RequestReview, type Review } from "./AccessRequests";
import { CloseIcon } from "../components/Icons";
import { ModalFrame } from "../components/ModalFrame";
import type { AccessRequestList } from "../api/accountAccess";
import { RoomInviteDialog, type InviteCreatePayload } from "../components/RoomInviteDialog";
import { useAccountAdmin } from "../hooks/useAccountAdmin";
import { EmailField, PasswordField } from "./Fields";
import { useTestBedEntry, type TestBedEntry } from "../hooks/useTestBed";
import { AccountSecurityPanel } from "./AccountSecurityPanel";

type View = "People" | "Room access" | "My account";
type Action = "Review request" | "Add member" | "Reset password" | "Disable" | "Enable" | "Remove" | "Revoke" | "Invite" | "Change password";

interface Person {
  invitation?: { invitation_id: string; room_role: string };
  principal_id: string;
  display_name: string;
  username: string;
  enabled: boolean;
  role: "owner" | "member";
  must_change: boolean;
  revision: number;
}

interface Room { room_id: string; title: string }

interface AccountDialogProps {
  principal: { display_name: string; role: string };
  inbox: ReactNode;
  initialRoom?: string;
  access?: boolean;
  close: () => void;
  signOut: () => Promise<void>;
  changePassword: (current: string, next: string) => Promise<void>;
}

function useAccountPanel(owner: boolean, { initialRoom, access }: AccountDialogProps) {
  const [busy, setBusy] = useState(false);
  const entry = useTestBedEntry(setBusy);
  const [view, setView] = useState<View>(owner ? access ? "Room access" : "People" : "My account");
  const [action, setAction] = useState<Action>();
  const admin = useAccountAdmin(owner && !action && view !== "My account", initialRoom, view === "Room access");
  const titleId = useId();
  const [selection, selectRequest] = useState<Review>();
  useReviewReturn(titleId, selection, !action && view === "People", !!(admin.accounts && admin.queue));
  const focusedControl = useRef<{ control: HTMLElement; view: View } | null>(null);
  useLayoutEffect(() => {
    const previous = focusedControl.current;
    if (!previous || previous.control.isConnected) return;
    focusedControl.current = null;
    // Only repair focus lost when a live refresh removes a control.
    if (action || previous.view !== view || document.activeElement !== document.body) return;
    if (view === "People") {
      const summary = document.getElementById(titleId + "-requests")?.querySelector("summary");
      (summary ?? document.getElementById(titleId + "-people"))?.focus();
      return;
    }
    const accessId = previous.control.dataset.accessId;
    const access = accessId && document.getElementById(accessId);
    (access || document.getElementById(titleId + "-room"))?.focus();
  }, [action, view, admin.current, admin.queue, admin.accounts, admin.mail, titleId]);

  function trackFocus(control: HTMLElement) {
    focusedControl.current = !action && (view === "People" || view === "Room access") ? { control, view } : null;
  }
  return { view, setView, action, setAction, admin, titleId, trackFocus, selection, selectRequest, busy, setBusy, entry };
}

function useReviewReturn(titleId: string, selection: Review | undefined, people: boolean, ready: boolean) {
  const pending = useRef<{ id: string; waiting: boolean } | null>(null);
  useLayoutEffect(() => {
    if (selection) {
      pending.current = { id: selection.request.request_id, waiting: false };
      return;
    }
    const target = pending.current;
    if (!target) return;
    pending.current = null;
    if (!people) return;
    // Keep focus in the dialog as the private list reloads. Once the owner
    // moves on, a late response or a later poll must not take it back.
    const tab = document.getElementById(titleId + "-people");
    if (!target.waiting) tab?.focus();
    if (!tab || document.activeElement !== tab) return;
    if (!ready) {
      pending.current = { ...target, waiting: true };
      // A failed read can take more than one poll. Leaving the fallback,
      // even if the owner tabs back later, cancels this one return.
      const movedOn = () => { pending.current = null; };
      tab.addEventListener("blur", movedOn, { once: true });
      return () => tab.removeEventListener("blur", movedOn);
    }
    const queue = document.getElementById(titleId + "-requests");
    if (!(queue instanceof HTMLDetailsElement)) return;
    queue.open = true;
    (document.getElementById(titleId + "-" + target.id) ?? queue.querySelector("summary"))?.focus();
  }, [titleId, selection, people, ready]);
}

export function AccountDialog(props: AccountDialogProps) {
  const { principal, changePassword } = props;
  const owner = principal.role === "owner";
  const { view, setView, action, setAction, admin, titleId, trackFocus, selection, selectRequest, busy, setBusy, entry } = useAccountPanel(owner, props);
  const [person, setPerson] = useState<Person>();
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  function show(next?: Action, target?: Person) {
    setAction(next);
    if (next !== "Review request") selectRequest(undefined);
    setPerson(target);
    setError("");
    setNotice("");
  }

  async function run(task: () => Promise<unknown>, message = "") {
    if (busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const delivery = await task();
      if (delivery === "accepted" || delivery === "failed" || delivery === "limited") {
        show();
        const setup = action === "Review request" || action === "Add member";
        const setupResend = view === "People" && !action;
        const result = (setup || setupResend) && delivery === "failed"
          ? "We couldn’t confirm delivery. Ask the member to check their inbox before you use Resend setup email."
          : admin.mailNotice(delivery, setup ? "Setup email" : "Email");
        const status = [message, result].filter(Boolean).join(" ");
        if (delivery === "accepted") setNotice(status);
        else setError(status);
        // Resending setup changes no directory rows. A late delivery result
        // must not restart People reads after an intervening denial.
        if (!setupResend) admin.refresh();
      } else if (message) {
        show();
        setNotice(message);
        admin.refresh();
      }
    } catch (error) {
      setError(admin.accountError(error));
    } finally {
      setBusy(false);
    }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const password = String(fields.get("password") ?? "");
    switch (action) {
      case "Add member":
        if (fields.has("email")) {
          return run(() => admin.inviteAccount({ username: String(fields.get("username")),
            display_name: String(fields.get("display_name")), email: String(fields.get("email")) }), "Account created.");
        }
        return run(() => admin.create({ username: String(fields.get("username")),
          display_name: String(fields.get("display_name")), password }),
          "Account created. Invite this person to a room under Room access.");
      case "Change password":
        return run(() => changePassword(password, String(fields.get("new_password"))));
      case "Reset password":
        return run(() => admin.update(person!, { password }), "Password reset. Previous sessions have ended.");
      case "Enable":
      case "Disable":
        return run(() => admin.update(person!, { enabled: action === "Enable" }),
          action === "Enable" ? "Account enabled." : "Account disabled. Previous sessions have ended.");
      case "Remove":
        return run(() => admin.remove(person!.principal_id), "Room access removed.");
      case "Revoke": {
        const invite = person?.invitation;
        if (invite) return run(() => admin.revoke(invite.invitation_id), "Invitation revoked.");
      }
    }
  }

  return <AccountDialogView {...props} entry={entry} owner={owner} titleId={titleId}
    selection={selection} review={(entry) => { selectRequest(entry); show("Review request"); }}
    admin={admin} view={view} setView={setView} person={person} action={action} show={show} submit={submit}
    trackFocus={trackFocus} error={error} busy={busy} notice={notice} run={run} />;
}

function focusReviewError(alert: HTMLParagraphElement | null) {
  // Submitting temporarily disables the form and can leave focus on the page.
  if (document.activeElement === document.body) alert?.focus();
}

function AccountDialogView({ owner, entry, principal, inbox, close, signOut, titleId, admin, view, setView, person, action,
  show, submit, trackFocus, error, busy, notice, run, selection, review }: AccountDialogProps & {
    owner: boolean;
    titleId: string;
    admin: {
      accounts?: Person[];
      queue?: AccessRequestList;
      queueError: string;
      approveRequest: (id: string, username: string, displayName: string) => Promise<unknown>;
      declineRequest: (id: string) => Promise<unknown>;
      mail?: { email_enabled: boolean; setup: string[]; verified: string[] };
      resendSetup: (id: string) => Promise<unknown>;
      emailInvitation: (id: string) => Promise<unknown>;
      rooms?: Room[];
      room?: Room;
      current?: { roster: { roster_revision: number } };
      eligible: Person[];
      members: { principal_id: string; room_role: string }[];
      pending: { invitation_id: string; invitee_principal_id: string; room_role: string }[];
      error: string;
      invite: (request: InviteCreatePayload) => Promise<unknown>;
      setRole: (id: string, role: "viewer" | "member") => Promise<unknown>;
      selectRoom: (id: string) => void;
    };
    selection?: Review;
    review: (entry: Review) => void;
    entry: TestBedEntry;
    view: View;
    setView: (view: View) => void;
    person?: Person;
    action?: Action;
    show: (action?: Action, person?: Person) => void;
    submit: FormEventHandler;
    trackFocus: (control: HTMLElement) => void;
    error: string;
    busy: boolean;
    notice: string;
    run: (task: () => Promise<unknown>, message?: string) => Promise<void>;
  }) {
  if (action === "Invite" && admin.current && admin.room) {
    return <RoomInviteDialog open mode="create" roomTitle={admin.room.title} people={admin.eligible}
      rosterRevision={admin.current.roster.roster_revision}
      includedContextSummary={admin.mail?.email_enabled ?
        "People and messages within the history you choose. Members with a verified email also get a notification without room details." :
        "People in the room and messages within the history you choose."}
      submitting={busy} error={error} onClose={() => { if (!busy) show(); }}
      onCreateInvitation={(request) => run(() => admin.invite(request), "Invitation sent.")} />;
  }

  const people = new Map(admin.accounts?.map((item) => [item.principal_id, item]));
  const tabs: View[] = ["People", "Room access", "My account"];
  function cancel() {
    if (busy) return;
    if (entry.preview) return entry.close();
    if (selection?.declining) return review({ ...selection, declining: false });
    if (action) show();
    else close();
  }
  return (
    <ModalFrame titleId={titleId} onDismiss={cancel}>
      <div className="tq-modal account-dialog">
        <header>
          <h2 id={titleId}>{action ?? (owner ? "Workspace" : "My account")}</h2>
          <button className="tq-icon-btn" disabled={busy} onClick={cancel} aria-label={action || entry.preview ? "Back" : "Close dialog"}>
            <CloseIcon size={20} />
          </button>
        </header>
        {owner && !action && !entry.preview && <nav aria-label="Workspace settings">
          {tabs.map((tab) => {
            // People must still accept focus if the pending resend loses its row.
            const keepFocus = busy && tab === "People" && view === tab;
            return <button key={tab} id={tab === "People" ? titleId + "-people" : undefined}
              disabled={busy && !keepFocus} aria-disabled={keepFocus || undefined} aria-current={tab === view ? "page" : undefined}
              onClick={() => { if (!busy) { show(); setView(tab); } }}>{tab}</button>;
          })}
        </nav>}
        <div className="account-body" key={action ?? view}
          onFocusCapture={(event) => trackFocus(event.target)}>
          {notice && <p className="account-success" role="status">{notice}</p>}
          {(error || admin.error) && <p className="account-error" role="alert"
            tabIndex={selection ? -1 : undefined} ref={selection ? focusReviewError : undefined}>{[error, admin.error].filter(Boolean).join(" ")}</p>}
          {!action && !owner && inbox}
          {action === "Review request" && selection ? (
            <RequestReview titleId={titleId} selection={selection} busy={busy} cancel={cancel}
              beginDecline={() => review({ ...selection, declining: true })}
              approve={(username, displayName) => run(() =>
                admin.approveRequest(selection.request.request_id, username, displayName), "Account created.")}
              decline={() => run(() => admin.declineRequest(selection.request.request_id), "Request declined. No email sent.")} />
          ) : action ? (
            <form className="account-form" onSubmit={submit} method="post">
              {person && <strong>{person.display_name} · @{person.username}</strong>}
              {action === "Add member" && <MemberFields hint={titleId + "-username"} />}
              {action === "Add member" && <MemberSetup emailEnabled={!!admin.mail?.email_enabled} />}
              {action === "Reset password" && <>
                <PasswordField label="Temporary password" />
                <p>Share it privately. This signs them out everywhere and removes their passkeys and recovery email.</p>
              </>}
              {action === "Change password" && <>
                <PasswordField label="Current password" current />
                <PasswordField label="New password" name="new_password" />
                <p>You’ll need to sign in again on each device.</p>
              </>}
              {action === "Disable" && <p>This signs them out everywhere, removes their passkeys and blocks sign-in. Their room memberships stay in place.</p>}
              {action === "Enable" && <p>They’ll be able to sign in and use their existing rooms again.</p>}
              {action === "Remove" && <p>They’ll lose access to {admin.room?.title}. Their contributions will stay in the room.</p>}
              {action === "Revoke" && <p>Revoke the {person?.invitation?.room_role === "viewer" ? "read-only" : "member"} invitation to {admin.room?.title}?</p>}
              <div className="account-actions">
                <button className="account-primary" disabled={busy}>{action === "Add member" ? "Create account" : action}</button>
                <button type="button" className="account-action" onClick={cancel} disabled={busy}>Cancel</button>
              </div>
            </form>
          ) : owner && ((view === "People" && !admin.accounts) || (view === "Room access" && !admin.rooms)) ? (
            !admin.error && !notice && <p role="status">Loading {view.toLowerCase()}…</p>
          ) : view === "People" ? <>
            {admin.queueError && <p role="alert" className="account-error">{admin.queueError}</p>}
            {admin.queue && <AccessRequests titleId={titleId} queue={admin.queue} review={review} busy={busy} />}
            <div className="account-row">
              <p>New members start without room access.</p>
              <button className="account-primary" disabled={busy} onClick={() => show("Add member")}>Add member</button>
            </div>
            {admin.accounts?.map((item) => (
              <div key={item.principal_id} className="account-row">
                <div><strong>{item.display_name}</strong>
                  <small>@{item.username} · {item.role === "owner" ? "Owner" : !item.enabled ? "Disabled" :
                    admin.mail?.setup.includes(item.principal_id) ? "Awaiting setup" :
                      item.must_change ? "Temporary password" : "Member"}</small></div>
                {item.role === "member" && <div className="account-actions">
                  {item.enabled && admin.mail?.email_enabled && admin.mail.setup.includes(item.principal_id) &&
                    <button className="account-action" aria-disabled={busy || undefined}
                      onClick={() => run(() => admin.resendSetup(item.principal_id))}>Resend setup email</button>}
                  {item.enabled && <button className="account-action" disabled={busy}
                    onClick={() => show("Reset password", item)}>Reset password</button>}
                  <button className="account-action" disabled={busy}
                    onClick={() => show(item.enabled ? "Disable" : "Enable", item)}>{item.enabled ? "Disable" : "Enable"}</button>
                </div>}
              </div>
            ))}
          </> : view === "Room access" ? (
            !admin.rooms ? null : !admin.room ? <p>Create a general room from Rooms to invite someone. Night Wire stays private.</p> :
            <>
              <label className="account-field">Room
                <select id={titleId + "-room"} value={admin.room.room_id} disabled={busy}
                  onChange={(event) => { show(); admin.selectRoom(event.target.value); }}>
                  {admin.rooms.map((room) => <option value={room.room_id} key={room.room_id}>{room.title}</option>)}
                </select>
              </label>
              {!admin.current && !admin.error && !notice && <p role="status">Loading room access…</p>}
              {admin.current && <>
                <div className="account-row">
                  <p>Members can read and post. Read-only access lets people follow the conversation.</p>
                  {admin.eligible.length > 0 && <button className="account-primary" disabled={busy}
                    onClick={() => show("Invite")}>Invite</button>}
                </div>
                {!admin.members.length && !admin.pending.length && <p>No one else has access yet.
                  {!admin.eligible.length && " Add a member under People first."}</p>}
                {admin.members.map((member) => {
                  const item = people.get(member.principal_id);
                  return item && <div key={item.principal_id} className="account-row">
                    <div><strong>{item.display_name}</strong><small>@{item.username}{!item.enabled && " · Disabled"}</small></div>
                    <div className="account-actions">
                      <select id={`${titleId}-access-${item.principal_id}`} value={member.room_role}
                        aria-label={`Access for ${item.display_name}`} disabled={busy}
                        onChange={(event) => {
                          const role = event.target.value === "member" ? "member" : "viewer";
                          void run(() => admin.setRole(item.principal_id, role), "Room access updated.");
                        }}>
                        <option value="viewer">Read only</option>
                        <option value="member">Member</option>
                      </select>
                      <button className="account-action" disabled={busy} onClick={() => show("Remove", item)}>Remove</button>
                    </div>
                  </div>;
                })}
                {admin.pending.map((invite) => {
                  const item = people.get(invite.invitee_principal_id);
                  return item && <div key={invite.invitation_id} className="account-row">
                    <div><strong>{item.display_name}</strong>
                      <small>Invited · {invite.room_role === "viewer" ? "Read only" : "Member"}</small></div>
                    <div className="account-actions">
                      {item.enabled && admin.mail?.email_enabled && admin.mail.verified.includes(item.principal_id) &&
                        <button className="account-action" disabled={busy} data-access-id={`${titleId}-access-${item.principal_id}`}
                          onClick={() => run(() => admin.emailInvitation(invite.invitation_id))}>Resend invitation</button>}
                      <button className="account-action" disabled={busy} data-access-id={`${titleId}-access-${item.principal_id}`}
                        onClick={() => show("Revoke", { ...item, invitation: invite })}>Revoke</button>
                    </div>
                  </div>;
                })}
              </>}
            </>
          ) : <AccountSecurityPanel entry={entry} principal={principal} changePassword={() => show("Change password")} />}
        </div>
        {!action && <footer>
          <span>{principal.display_name}</span>
          <button className="account-action" disabled={busy} onClick={() => run(signOut)}>Sign out</button>
        </footer>}
      </div>
    </ModalFrame>
  );
}

function MemberSetup({ emailEnabled }: { emailEnabled: boolean }) {
  const [sendEmail, chooseEmail] = useState(emailEnabled);
  return <SetupFields emailEnabled={emailEnabled} sendEmail={sendEmail} chooseEmail={chooseEmail} />;
}

function SetupFields({ emailEnabled, sendEmail, chooseEmail }: {
  emailEnabled: boolean;
  sendEmail: boolean;
  chooseEmail: (useEmail: boolean) => void;
}) {
  return <>
    {emailEnabled && <label className="account-field">Account setup
      <select value={sendEmail ? "email" : "manual"} onChange={(event) => chooseEmail(event.target.value === "email")}>
        <option value="email">Email a setup code</option>
        <option value="manual">Share a temporary password</option>
      </select>
    </label>}
    {sendEmail ? <>
      <EmailField />
      <p>They’ll use a one-time code to choose their password. Invite them to rooms separately.</p>
    </> : <>
      <PasswordField label="Temporary password" />
      <p>Share it privately. They’ll choose a new password at first sign-in.</p>
    </>}
  </>;
}
