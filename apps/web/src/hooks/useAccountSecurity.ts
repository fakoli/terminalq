import { useEffect, useRef, useState } from "react";
import type { AccountSecurity, Delivery, PasskeySummary } from "../api/accountAccess";
import { supportsPasskeys } from "../api/passkeys";
import { localSignInLink, accountError, passkeyError, useRequiredAccountApi } from "./useNativeSession";
import { mailNotice } from "./useAccountAdmin";

export type SecurityAction = "Add passkey" | "Remove passkey" | "Add email" | "Change email" | "Remove email";

export function useAccountSecurity() {
  const api = useRequiredAccountApi();
  const [settings, setSettings] = useState<AccountSecurity>();
  const [action, setAction] = useState<SecurityAction>();
  const [selected, setSelected] = useState<PasskeySummary>();
  const [address, setAddress] = useState("");
  const [challenge, setChallenge] = useState<"identity" | "address">();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [version, reload] = useState(0);
  const pending = useRef<AbortController | null>(null);
  const form = useRef<HTMLElement | null>(null);
  const summary = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (action) form.current?.querySelector<HTMLElement>("input, button")?.focus();
    else if (notice) summary.current?.focus();
  }, [action, challenge, notice, settings]);

  useEffect(() => {
    const controller = new AbortController();
    void api.security(controller.signal).then((fresh) => {
      if (!controller.signal.aborted) setSettings(fresh);
    }).catch((err) => { if (!controller.signal.aborted) setError(accountError(err)); });
    return () => { controller.abort(); pending.current?.abort(); };
  }, [api, version]);

  function reset(message = "") {
    setNotice(message);
    setError("");
    setAddress("");
    setSelected(undefined);
    setAction(undefined);
    setChallenge(undefined);
    setSettings(undefined);
    reload((value) => value + 1);
  }

  async function run(operation: (signal: AbortSignal) => Promise<void>) {
    if (busy) return;
    setError("");
    setNotice("");
    setBusy(true);
    const controller = new AbortController();
    pending.current = controller;
    try { await operation(controller.signal); }
    catch (err) {
      if (!controller.signal.aborted) {
        setError(action === "Add passkey" && !challenge ? passkeyError(err) : accountError(err));
      }
    } finally {
      pending.current = null;
      setBusy(false);
    }
  }

  function sent(delivery: Delivery) {
    if (delivery === "accepted") setNotice("Check your email for a five-minute code.");
    else setError(mailNotice(delivery, "Verification email"));
  }

  function choose(next: SecurityAction, key?: PasskeySummary) {
    setSelected(key);
    setAction(next);
    setNotice("");
    setError("");
    if (settings?.verification === "email") {
      setChallenge("identity");
      void run(async () => sent(await api.startVerification()));
    }
  }

  function resend() {
    if (challenge === "address" && settings?.verification === "password") {
      // Ask again instead of retaining a password for the next request.
      setChallenge(undefined);
      setError("");
      setNotice("Confirm your password to request another code.");
      return;
    }
    void run(async () => sent(await (challenge === "identity" ?
      api.startVerification() : api.startEmail({ email: address }))));
  }

  function submit(fields: FormData) {
    const password = fields.has("password") ? String(fields.get("password")) : undefined;
    return run(async (signal) => {
      if (challenge === "identity") {
        await api.confirmVerification(String(fields.get("verification_code")));
        setSettings(await api.security(signal));
        setChallenge(undefined);
        setNotice("Identity confirmed for 10 minutes.");
      } else if (challenge === "address") {
        await api.confirmEmail(String(fields.get("verification_code")));
        reset("Email verified. You can use it for recovery and invitations.");
      } else if (action === "Add passkey") {
        await api.registerPasskey({ password, label: String(fields.get("label")).trim() }, signal);
        reset("Passkey added. You can use it the next time you sign in.");
      } else if (action === "Remove passkey" && selected) {
        await api.removePasskey({ password, passkey_id: selected.passkey_id });
        reset("Passkey removed. Other devices have been signed out.");
      } else if (action === "Remove email") {
        await api.removeEmail({ password });
        reset("Email removed. You’ll still receive invitations in the workspace.");
      } else if (action === "Change email" || action === "Add email") {
        const email = String(fields.get("email"));
        const result = await api.startEmail({ email, password });
        if (result === "accepted") { setAddress(email); setChallenge("address"); }
        sent(result);
      }
    });
  }

  return {
    settings, action, selected, address, challenge, notice, error, busy, choose, submit, resend, reset,
    canUsePasskeys: supportsPasskeys(), local: localSignInLink(),
    formRef: (element: HTMLElement | null) => { form.current = element; },
    summaryRef: (element: HTMLElement | null) => { summary.current = element; },
  };
}
