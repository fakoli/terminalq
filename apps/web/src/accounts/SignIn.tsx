import { useRef, useState, type FormEvent, type FormEventHandler } from "react";
import { PasskeyIcon, TerminalMark } from "../components/Icons";
import { useSignInOptions } from "../hooks/useNativeSession";
import { CodeField, PasswordField } from "./Fields";

export function Brand({ productName }: { productName: string }) {
  return <div className="account-brand"><TerminalMark size={27} />{productName}</div>;
}

interface SignInProps {
  accountError: (error: unknown) => string;
  productName: string;
  notice: string;
  signIn: (username: string, password: string, replacement?: string) => Promise<boolean>;
  signInWithPasskey: () => Promise<void>;
  cancelPasskey: () => void;
}

type Page = "login" | "replace" | "setup" | "request" | "recover";
const titles: Record<Page, string> = {
  login: "Sign in", replace: "Choose your password", setup: "Set up account",
  request: "Forgot password?", recover: "Reset your password",
};

const help: Record<Page, string> = {
  login: "Use your workspace account.",
  replace: "Replace your temporary password to enter the workspace.",
  setup: "Enter the username and code from your setup email. Choose a password for your first sign-in.",
  request: "Enter your workspace username to request a code by email.",
  recover: "If your account has a verified email, look for a code in your inbox. Resetting signs you out everywhere. Your passkeys stay active.",
};

type Busy = "passkey" | "submit" | "resend";

export function SignIn({ productName, notice, signIn, signInWithPasskey, cancelPasskey, accountError }: SignInProps) {
  const mail = useSignInOptions();
  const [page, setPage] = useState<Page>("login");
  const [busy, setBusy] = useState<Busy>();
  const [error, setError] = useState("");
  const [message, setMessage] = useState(notice);
  const form = useRef<HTMLFormElement>(null);

  function go(next: Page, status = "") {
    setPage(next);
    setError("");
    setMessage(status);
    requestAnimationFrame(() => form.current?.querySelector<HTMLInputElement>(
      next === "replace" ? 'input[name="new_password"]' : "input:not([readonly])",
    )?.focus());
  }

  async function signInOnDevice() {
    if (busy) return;
    setBusy("passkey");
    setError("");
    try { await signInWithPasskey(); }
    catch (err) { setError(mail.passkeyError(err)); }
    finally { setBusy(undefined); }
  }

  function enterExistingCode() {
    const username = form.current?.querySelector<HTMLInputElement>('[name="username"]');
    if (username?.reportValidity()) go("recover");
  }

  async function resend() {
    if (busy || !form.current) return;
    const username = form.current.querySelector<HTMLInputElement>('[name="username"]')!;
    if (!username.reportValidity()) return;
    setError("");
    setMessage("");
    setBusy("resend");
    try {
      await mail.request(username.value);
      setMessage("Check your email for the latest code. Allow a minute between requests.");
      const input = form.current?.querySelector<HTMLInputElement>('[name="verification_code"]');
      if (input) { input.value = ""; input.focus(); }
    } catch (err) { setError(accountError(err)); }
    finally { setBusy(undefined); }
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const data = new FormData(event.currentTarget);
    const username = String(data.get("username"));
    setBusy("submit");
    setError("");
    try {
      if (page === "request") {
        await mail.request(username);
        go("recover");
      } else if (page === "setup" || page === "recover") {
        await mail.complete({
          username, verification_code: String(data.get("verification_code")),
          new_password: String(data.get("new_password")),
        });
        go("login", page === "setup" ? "Account ready. Sign in with your password." : "Password reset. Sign in again.");
      } else if (!await signIn(username, String(data.get("password")),
        page === "replace" ? String(data.get("new_password")) : undefined)) {
        go("replace");
      }
    } catch (err) { setError(accountError(err)); }
    finally { setBusy(undefined); }
  }

  return <SignInView productName={productName} page={page} busy={busy} message={message} error={error}
    canUsePasskeys={mail.canUsePasskeys} emailEnabled={mail.email} local={mail.local} passkeyNotice={mail.passkeyNotice}
    signInOnDevice={signInOnDevice} cancelPasskey={cancelPasskey} submit={submit} resend={resend}
    enterExistingCode={enterExistingCode}
    formRef={(element) => { form.current = element instanceof HTMLFormElement ? element : null; }} go={go}
    reset={() => { form.current?.reset(); go("login"); }} />;
}

function SignInView({ productName, page, busy, message, error, canUsePasskeys, emailEnabled, local, passkeyNotice,
  signInOnDevice, cancelPasskey, submit, resend, enterExistingCode, formRef, go, reset }: {
    productName: string;
    page: Page;
    busy?: Busy;
    message: string;
    error: string;
    canUsePasskeys: boolean;
    emailEnabled: boolean;
    local: string | null;
    passkeyNotice: string | null;
    signInOnDevice: () => void;
    cancelPasskey: () => void;
    submit: FormEventHandler;
    resend: () => void;
    enterExistingCode: () => void;
    formRef: (element: HTMLElement | null) => void;
    go: (page: Page) => void;
    reset: () => void;
  }) {
  const login = page === "login";
  const replacing = page === "replace";
  const code = page === "setup" || page === "recover";
  const showPasskey = login && canUsePasskeys;
  return (
    <main className="account-entry">
      <div className="account-entry-inner">
        <Brand productName={productName} />
        <h1>{titles[page]}</h1>
        <p role="status">{message || help[page]}</p>
        {showPasskey && <div className="account-passkey-login">
          <button className="account-primary" type="button" disabled={!!busy} onClick={signInOnDevice}>
            <PasskeyIcon />{busy === "passkey" ? "Check your device…" : "Sign in with a passkey"}
          </button>
          {busy === "passkey" ?
            <button className="account-action" type="button" onClick={cancelPasskey}>Cancel passkey sign-in</button> :
            <span>or use your password</span>}
        </div>}
        <form className="account-form" method="post" ref={formRef} onSubmit={submit}>
          <label className="account-field">Username
            <input name="username" autoComplete="username" autoCapitalize="none" required spellCheck={false}
              maxLength={128} readOnly={replacing || page === "recover"} />
          </label>
          {(login || replacing) && <PasswordField label={replacing ? "Temporary password" : "Password"} current />}
          {code && <CodeField label="Verification code" />}
          {(replacing || code) && <PasswordField name="new_password" label="New password" />}
          {error && <div role="alert" className="account-error">{error}</div>}
          <button className={showPasskey ? "account-action account-alternative" : "account-primary"} disabled={!!busy}>
            {busy === "submit" ? login || replacing ? "Signing in…" : "Please wait…" :
              login ? "Sign in" : replacing ? "Save and sign in" : page === "request" ? "Send code" : "Save password"}
          </button>
          {!login && <div className="account-links">
            <button type="button" className="account-action" disabled={!!busy}
              onClick={reset}>{replacing ? "Use another account" : "Back to sign in"}</button>
            {page === "request" && <button type="button" className="account-action" disabled={!!busy}
              onClick={enterExistingCode}>I have a code</button>}
            {code && <button type="button" className="account-action" disabled={!!busy} onClick={resend}>
              {busy === "resend" ? "Requesting…" : "Resend code"}
            </button>}
          </div>}
        </form>
        {login && <div className="account-help">
          {emailEnabled ? <div className="account-links">
            <button className="account-action" disabled={!!busy} onClick={() => go("setup")}>Set up account</button>
            <button className="account-action" disabled={!!busy} onClick={() => go("request")}>Forgot password?</button>
          </div> : <p>Need access or a password reset? Contact your workspace owner.</p>}
          {passkeyNotice && <p>{passkeyNotice}</p>}
          {local && <a className="account-local-link" href={local}>Open localhost to use passkeys</a>}
        </div>}
      </div>
    </main>
  );
}
