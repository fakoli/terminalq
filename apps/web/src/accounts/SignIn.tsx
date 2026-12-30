import { useId, useRef, useState, type FormEvent, type FormEventHandler } from "react";
import { TerminalMark } from "../components/Icons";

export function Brand({ productName }: { productName: string }) {
  return <div className="account-brand"><TerminalMark size={27} />{productName}</div>;
}

interface PasswordFieldProps {
  label: string;
  name?: string;
  current?: boolean;
  inputRef?: (element: HTMLInputElement | null) => void;
}

export function PasswordField(props: PasswordFieldProps) {
  const [show, setShow] = useState(false);
  const id = useId();
  return <PasswordInput {...props} id={id} show={show} toggle={() => setShow(!show)} />;
}

function PasswordInput({ label, name = "password", current, inputRef, id, show, toggle }:
  PasswordFieldProps & { id: string; show: boolean; toggle: () => void }) {
  const hint = current ? undefined : "Use 15 to 128 characters. Spaces are welcome.";
  return (
    <div className="account-field">
      <label htmlFor={id}>{label}</label>
      <div className="password-entry">
        <input id={id} ref={inputRef} type={show ? "text" : "password"} name={name} required
          autoComplete={current ? "current-password" : "new-password"}
          autoCapitalize="none" spellCheck={false} aria-describedby={hint ? id + "-hint" : undefined} />
        <button type="button" aria-controls={id} aria-label={`${show ? "Hide" : "Show"} ${label.toLowerCase()}`}
          onClick={toggle}>{show ? "Hide" : "Show"}</button>
      </div>
      {hint && <small id={id + "-hint"}>{hint}</small>}
    </div>
  );
}

interface SignInProps {
  accountError: (error: unknown) => string;
  productName: string;
  notice: string;
  signIn: (username: string, password: string, replacement?: string) => Promise<boolean>;
}

export function SignIn({ productName, notice, signIn, accountError }: SignInProps) {
  const [changeRequired, setChangeRequired] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState("");
  const replacement = useRef<HTMLInputElement>(null);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (submitting) return;
    const data = new FormData(event.currentTarget);
    setSubmitting(true);
    setError("");
    try {
      const complete = await signIn(String(data.get("username")), String(data.get("password")),
        changeRequired ? String(data.get("new_password")) : undefined);
      if (!complete) {
        setChangeRequired(true);
        requestAnimationFrame(() => replacement.current?.focus());
      }
    } catch (error) {
      setError(accountError(error));
    } finally {
      setSubmitting(false);
    }
  }

  return <SignInView productName={productName} notice={notice} error={error} changeRequired={changeRequired}
    submitting={submitting} onSubmit={submit} onReplacement={(input) => { replacement.current = input; }}
    reset={() => { setError(""); setChangeRequired(false); }} />;
}

function SignInView({ productName, notice, error, changeRequired, submitting, onSubmit, onReplacement, reset }: {
  productName: string;
  notice: string;
  error: string;
  changeRequired: boolean;
  submitting: boolean;
  onSubmit: FormEventHandler;
  onReplacement: (element: HTMLInputElement | null) => void;
  reset: () => void;
}) {
  return (
    <main className="account-entry">
      <div className="account-entry-inner">
        <Brand productName={productName} />
        <h1>{changeRequired ? "Choose your password" : "Sign in"}</h1>
        <p role="status">{changeRequired ? "Replace your temporary password to enter the workspace." :
          notice || "Use your workspace account."}</p>
        <form method="post" onSubmit={onSubmit} className="account-form">
          <label className="account-field">Username
            <input name="username" autoComplete="username" autoCapitalize="none" required spellCheck={false}
              readOnly={changeRequired} />
          </label>
          <PasswordField label={changeRequired ? "Temporary password" : "Password"} current />
          {changeRequired && <PasswordField label="New password" name="new_password" inputRef={onReplacement} />}
          {error && <div role="alert" className="account-error">{error}</div>}
          <button className="account-primary" disabled={submitting}>
            {submitting ? "Signing in…" : changeRequired ? "Save and sign in" : "Sign in"}
          </button>
          {changeRequired && <button type="reset" disabled={submitting} className="account-action"
            onClick={reset}>Use another account</button>}
        </form>
        {!changeRequired && <p className="account-help">Need access or a password reset? Contact your workspace owner.</p>}
      </div>
    </main>
  );
}
