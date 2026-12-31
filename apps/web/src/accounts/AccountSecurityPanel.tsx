import { useState, useRef, useEffect, type FormEvent, type FormEventHandler } from "react";
import { useAccountSecurity, type SecurityAction } from "../hooks/useAccountSecurity";
import { TestBedReset } from "./TestBedReset";
import { CodeField, EmailField, PasswordField } from "./Fields";

interface SecurityProps {
  principal: { display_name: string; role: string };
  changePassword: () => void;
}

interface KeyDetails {
  passkey_id: string;
  label: string;
  rp_id: string;
  created_at: string;
}

export function AccountSecurityPanel(props: SecurityProps) {
  const controls = useAccountSecurity();
  const [preview, setPreview] = useState(false);
  const returnFocus = useRef(false);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (returnFocus.current && !preview) {
      returnFocus.current = false;
      trigger.current?.focus();
    }
  }, [preview]);
  const enabled = props.principal.role === "owner" && controls.settings?.test_bed === true;
  if (enabled && preview) return <TestBedReset close={() => {
    returnFocus.current = true;
    setPreview(false);
  }} />;
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    void controls.submit(new FormData(event.currentTarget));
  }
  return <>
    <SecurityView {...props} controls={controls} submit={submit} />
    {enabled && !controls.action && <div className="account-row test-bed-entry">
      <div><strong>Reset test bed</strong>
        <small>Clear the desk and choose whose accounts to keep.</small></div>
      <button ref={trigger} className="account-action" onClick={() => setPreview(true)}>Preview reset</button>
    </div>}
  </>;
}

function SecurityView({ principal, changePassword, controls, submit }: SecurityProps & {
  submit: FormEventHandler;
  controls: {
    canUsePasskeys: boolean;
    local: string | null;
    passkeyNotice: string | null;
    formRef: (element: HTMLElement | null) => void;
    summaryRef: (element: HTMLElement | null) => void;
    settings?: {
      passkeys: KeyDetails[];
      verification: "password" | "email" | "confirmed";
      email: string | null;
      email_enabled: boolean;
    };
    selected?: KeyDetails;
    action?: SecurityAction;
    address: string;
    challenge?: "identity" | "address";
    notice: string;
    error: string;
    busy: boolean;
    choose: (action: SecurityAction, key?: KeyDetails) => void;
    resend: () => void;
    reset: () => void;
  };
}) {
  const { settings, action, selected, address, challenge, notice, error, busy, choose, resend, reset,
    canUsePasskeys, local, passkeyNotice } = controls;
  const addingEmail = action === "Add email" || action === "Change email";
  const heading = challenge === "identity" ? "Confirm your identity" : challenge === "address" ? "Verify email" : action;
  return <section className="account-security" aria-label="Sign-in methods">
    <div className="account-row">
      <div><strong>{principal.display_name}</strong><small>{principal.role === "owner" ? "Workspace owner" : "Member"}</small></div>
      <button className="account-action" disabled={busy} onClick={changePassword}>Change password</button>
    </div>
    {notice && <p className="account-success" role="status">{notice}</p>}
    {error && <p className="account-error" role="alert">{error}</p>}
    {!settings ? error ? <button className="account-action" onClick={() => reset()}>Try again</button> :
      <p role="status">Loading sign-in methods…</p> : action ? (
      <form className="account-form" key={heading} method="post" ref={controls.formRef} onSubmit={submit}>
        <h3>{heading}</h3>
        {challenge ? <>
          <p>Enter the code for {challenge === "identity" ? settings.email : address}.</p>
          <CodeField label="Verification code" />
        </> : <>
          {action === "Add passkey" && <>
            <label className="account-field">Passkey name
              <input name="label" required autoComplete="off" maxLength={48} aria-describedby="passkey-hint" />
              <small id="passkey-hint">Choose a name you’ll recognize, like Work laptop.</small>
            </label>
            <p>Your device will ask you to confirm with a fingerprint, face, PIN or security key.</p>
          </>}
          {action === "Remove passkey" && <p>Remove “{selected?.label}” from this account? This signs you out on other devices.</p>}
          {addingEmail && <>
            <EmailField initial={address} />
            <p>We’ll send a code to confirm this address before using it for recovery and room invitations.</p>
          </>}
          {action === "Remove email" && <p>Stop sending recovery codes and invitation emails to {settings.email}?</p>}
          {settings.verification === "password" && <PasswordField label="Current password" current />}
        </>}
        <div className="account-actions">
          <button className="account-primary" disabled={busy}>
            {busy ? "Please wait…" : challenge ? "Confirm code" : addingEmail ? "Send code" : action}
          </button>
          {challenge && <button className="account-action" type="button" disabled={busy} onClick={resend}>Resend code</button>}
          <button type="button" className="account-action" disabled={busy} onClick={() => reset()}>Cancel</button>
        </div>
      </form>
    ) : <>
      <div className="account-row">
        <div><h3 tabIndex={-1} ref={controls.summaryRef}>Passkeys</h3>
          <small>{canUsePasskeys ? "Sign in with your device instead of typing a password." :
            local ?
              "Open the workspace at localhost to add a passkey." : passkeyNotice ?? "Use a browser that supports passkeys to add one."}</small>
        </div>
        {canUsePasskeys && settings.passkeys.length < 8 &&
          <button className="account-action" onClick={() => choose("Add passkey")}>Add passkey</button>}
      </div>
      {settings.passkeys.map((key) => (
        <div className="account-row" key={key.passkey_id}>
          <div><strong>{key.label}</strong>
            <small>{key.rp_id} · Added {new Date(key.created_at).toLocaleDateString()}</small>
          </div>
          <button className="account-action" aria-label={"Remove passkey " + key.label}
            onClick={() => choose("Remove passkey", key)}>Remove</button>
        </div>
      ))}
      {(settings.email_enabled || settings.email) && <div className="account-row">
        <div><h3>Recovery email</h3>
          <small>{settings.email || "Receive account recovery codes and room invitations."}</small>
          {!settings.email_enabled && <small>Email is turned off for this workspace.</small>}
        </div>
        <div className="account-actions">
          {settings.email_enabled && <button className="account-action" onClick={() => choose(settings.email ? "Change email" : "Add email")}>
            {settings.email ? "Change email" : "Add email"}
          </button>}
          {settings.email && <button className="account-action" onClick={() => choose("Remove email")}>Remove email</button>}
        </div>
      </div>}
    </>}
  </section>;
}
