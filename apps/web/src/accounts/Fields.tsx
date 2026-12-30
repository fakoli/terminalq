import { useId, useState } from "react";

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

export function CodeField({ label }: { label: string }) {
  const id = useId();
  return <CodeInput label={label} id={id} />;
}

function CodeInput({ label, id }: { label: string; id: string }) {
  return <div className="account-field">
    <label htmlFor={id}>{label}</label>
    <input id={id} type="text" name="verification_code" autoComplete="one-time-code" autoCapitalize="none"
      required pattern="[A-Fa-f0-9]{10}" maxLength={10} spellCheck={false} aria-describedby={id + "-hint"} />
    <small id={id + "-hint"}>Use the 10 characters from your latest email.</small>
  </div>;
}

export function EmailField({ initial = "" }: { initial?: string }) {
  return <label className="account-field">Email address
    <input type="email" name="email" required autoComplete="off" defaultValue={initial} spellCheck={false} maxLength={254} />
  </label>;
}
