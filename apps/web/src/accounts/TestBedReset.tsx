import type { FormEvent, FormEventHandler } from "react";
import { useTestBed } from "../hooks/useTestBed";
import { CodeField, PasswordField } from "./Fields";

const headings = {
  preview: "Reset test bed",
  verify: "Confirm your identity",
  confirm: "Confirm reset",
  scheduled: "Reset requested",
  uncertain: "Check the test bed",
};

export function TestBedReset({ close, setPending }: { close: () => void; setPending: (value: boolean) => void }) {
  const controls = useTestBed(setPending);
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    void controls.advance(new FormData(event.currentTarget));
  }
  return <TestBedView controls={controls} close={close} submit={submit} resend={() => void controls.advance(new FormData(), true)} />;
}

type Scope = "desk" | "owner_only";

function TestBedView({ controls, close, submit, resend }: {
  submit: FormEventHandler;
  resend: () => void;
  close: () => void;
  controls: {
    step: "preview" | "verify" | "confirm" | "scheduled" | "uncertain";
    headingRef: (element: HTMLElement | null) => void;
    noticeRef: (element: HTMLElement | null) => void;
    preview?: { rooms: number; messages: number; drafts: number; invitations: number; members: number; busy: boolean };
    scope: Scope;
    identity?: { verification: "password" | "email" | "confirmed"; email: string | null };
    busy: boolean;
    error: string;
    setScope: (scope: Scope) => void;
    refresh: () => void;
    resent: number;
    formRef: (element: HTMLElement | null) => void;
  };
}) {
  const { step, preview, scope, identity, busy, error, setScope, refresh, resent } = controls;
  const done = step === "scheduled" || step === "uncertain";
  const ready = preview && !preview.busy;
  const sendCode = step === "preview" && identity?.verification === "email";
  return <section className="account-security test-bed" aria-label="Test bed controls">
    <h3 tabIndex={-1} ref={controls.headingRef}>{headings[step]}</h3>
    {error && <p role="alert" ref={controls.noticeRef} tabIndex={-1} className="account-error">{error}</p>}
    {step === "scheduled" && <p role="status">The test bed will check for changes and save a private backup before restarting.
      Everyone will be signed out. Sign in again to check the desk.</p>}
    {step === "uncertain" && <p role="alert">We couldn’t confirm the reset. It may already be underway.
      Check the desk after the restart before requesting another reset.</p>}
    {step === "preview" && !preview && busy && <p role="status">Checking the desk…</p>}
    {step === "preview" && preview && <>
      <p>You start with a blank Private Desk and six starter bots. Members who keep their logins need new room invitations.</p>
      <dl className="test-bed-counts">
        <dt>Rooms</dt><dd>{preview.rooms}</dd>
        <dt>Messages</dt><dd>{preview.messages}</dd>
        <dt>Saved drafts</dt><dd>{preview.drafts}</dd>
        <dt>Room invitations</dt><dd>{preview.invitations}</dd>
        <dt>Member accounts</dt><dd>{preview.members}</dd>
      </dl>
      <p>Room history, drafts, invitations, bot settings, memories and research will be cleared. Access requests stay in People.</p>
      {preview.busy && <p role="status">Work is still running. Wait for it to finish, then refresh the preview.</p>}
    </>}
    <form key={step} ref={controls.formRef} method="post" className="account-form" onSubmit={submit}>
      {step === "preview" && ready && <>
        <label className="account-field">After reset
          <select name="scope" value={scope} disabled={busy} onChange={event => setScope(event.target.value === "owner_only" ? "owner_only" : "desk")}>
            <option value="desk">Keep member logins</option>
            <option value="owner_only">Keep only my account</option>
          </select>
        </label>
        <p>You keep your sign-in, email, passkeys and live connections. Everyone will be signed out.</p>
      </>}
      {step === "verify" && <>
        <p>Enter the five-minute code for {identity?.email}.</p>
        {resent > 0 && !error && <p key={resent} role="status">Check your inbox for the new code. The previous code has expired.</p>}
        <CodeField label="Verification code" />
      </>}
      {step === "confirm" && <>
        <p>{scope === "owner_only" ?
          "Clear the desk and remove all member accounts. Only your account will remain." :
          "Clear the desk for everyone. All member logins will stay in place."}</p>
        <p>Everyone will be signed out. Only the operator can restore the private backup. It excludes temporary rooms.</p>
        {identity?.verification === "password" && <PasswordField current label="Current password" />}
        <label className="account-field">Type RESET to confirm
          <input name="confirmation" required autoComplete="off" autoCapitalize="characters" pattern="RESET" spellCheck={false} />
        </label>
      </>}
      <div className="account-actions">
        {!done && ready && <button className="account-primary" aria-disabled={busy || undefined}>
          {busy ? "Please wait…" : step === "confirm" ? "Reset test bed" :
            step === "verify" ? "Confirm code" : sendCode ? "Send verification code" : "Continue"}
        </button>}
        {step === "verify" && <button type="button" className="account-action" aria-disabled={busy || undefined}
          onClick={resend}>Resend code</button>}
        {step === "preview" && !ready && !busy && <button type="button" className="account-action" onClick={refresh}>Refresh preview</button>}
        <button type="button" className="account-action" disabled={busy && !!preview} onClick={close}>
          {done ? "Back to account" : "Cancel"}
        </button>
      </div>
    </form>
  </section>;
}
