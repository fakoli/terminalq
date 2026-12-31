import { useEffect, useRef, useState } from "react";
import type { AccountSecurity, TestBedPreview, TestBedReset } from "../api/accountAccess";
import { ApiResponseError } from "../api/client";
import { accountError, useRequiredAccountApi } from "./useNativeSession";
import { mailNotice } from "./useAccountAdmin";

type Step = "preview" | "verify" | "confirm" | "scheduled" | "uncertain";

export interface TestBedEntry {
  preview: boolean;
  trigger: (element: HTMLButtonElement | null) => void;
  open: () => void;
  close: () => void;
  setPending: (value: boolean) => void;
}

export function useTestBedEntry(setPending: (value: boolean) => void): TestBedEntry {
  const [preview, setPreview] = useState(false);
  const returnFocus = useRef(false);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (returnFocus.current && !preview) {
      returnFocus.current = false;
      trigger.current?.focus();
    }
  }, [preview]);
  return {
    preview, setPending,
    trigger: (element: HTMLButtonElement | null) => { trigger.current = element; },
    open: () => setPreview(true),
    close: () => { returnFocus.current = true; setPreview(false); },
  };
}

function resetError(reason: unknown, password = false) {
  if (reason instanceof ApiResponseError && reason.status === 401) {
    return password ? "Check your current password. If your session ended, sign in again." :
      "Your identity could not be confirmed. Sign in again and preview the desk.";
  }
  return accountError(reason);
}

export function useTestBed(setPending: (value: boolean) => void) {
  const api = useRequiredAccountApi();
  const [step, setStep] = useState<Step>("preview");
  const [preview, setPreview] = useState<TestBedPreview>();
  const [identity, setIdentity] = useState<AccountSecurity>();
  const [scope, setScope] = useState<TestBedReset["scope"]>("desk");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [request, refresh] = useState(0);
  const operation = useRef<AbortController | null>(null);

  const [resent, setResent] = useState<"idle" | "accepted" | "failed">("idle");
  const form = useRef<HTMLElement>(null);
  const heading = useRef<HTMLElement>(null);
  const notice = useRef<HTMLElement>(null);
  useEffect(() => {
    heading.current?.focus();
  }, [step, request]);
  useEffect(() => {
    if (error) notice.current?.focus();
  }, [error]);
  useEffect(() => {
    if (resent !== "idle") {
      const field = form.current?.querySelector<HTMLInputElement>("[name=verification_code]");
      if (field) {
        field.value = "";
        if (resent === "accepted" && form.current?.contains(document.activeElement)) field.focus();
      }
    }
  }, [resent]);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    operation.current = controller;
    setBusy(true);
    setPreview(undefined);
    setIdentity(undefined);
    setError("");
    setScope("desk");
    setResent("idle");
    setStep("preview");
    void Promise.all([api.testBedPreview(signal), api.security(signal)]).then(([desk, settings]) => {
      if (signal.aborted) return;
      if (!settings.test_bed) throw new Error();
      setPreview(desk);
      setIdentity(settings);
    }).catch((reason) => {
      if (!signal.aborted) setError(reason instanceof ApiResponseError ? resetError(reason) :
        "Couldn’t read the test bed. Check your connection and refresh the preview.");
    }).finally(() => {
      if (!signal.aborted) {
        operation.current = null;
        setBusy(false);
      }
    });
    return () => {
      // A replaced connection can leave the parent dialog mounted.
      // Release its lock here because the old response will be ignored.
      const active = operation.current;
      operation.current = null;
      active?.abort();
      if (active && active !== controller) setPending(false);
    };
  }, [api, request, setPending]);

  async function advance(fields: FormData, resend = false) {
    if (operation.current || !identity || !preview || preview.busy || step === "scheduled" || step === "uncertain") return;
    const controller = new AbortController();
    const { signal } = controller;
    operation.current = controller;
    setBusy(true);
    setPending(true);
    setResent("idle");
    setError("");
    const timeout = window.setTimeout(() => controller.abort(), 30_000);
    try {
      if (step === "confirm") {
        if (fields.get("confirmation") !== "RESET") {
          setError("Type RESET to continue.");
          return;
        }
        const password = identity.verification === "password" ? String(fields.get("password") ?? "") : undefined;
        await api.resetTestBed({ scope, revision: preview.revision, confirmation: "RESET", password }, signal);
        if (!signal.aborted) setStep("scheduled");
      } else if (step === "verify" && !resend) {
        await api.confirmVerification(String(fields.get("verification_code") ?? ""), signal);
        if (!signal.aborted) setStep("confirm");
      } else if (identity.verification === "email") {
        const delivery = await api.startVerification(signal);
        if (signal.aborted) return;
        setStep("verify");
        if (resend && delivery !== "limited") setResent(delivery);
        if (delivery === "limited") setError(mailNotice(delivery, "Verification email"));
        if (delivery === "failed") {
          setError("We couldn’t confirm delivery. Check your inbox for the newest code before requesting another.");
        }
      } else {
        setStep("confirm");
      }
    } catch (reason) {
      if (operation.current !== controller) return;
      if (step === "confirm" && (!(reason instanceof ApiResponseError) || reason.status >= 500)) {
        setStep("uncertain");
      } else if (step === "confirm") {
        setPreview(undefined);
        setStep("preview");
        setError(reason instanceof ApiResponseError && reason.status === 409 ?
          "The desk changed or this preview expired. Refresh the preview before you continue." : resetError(reason, identity.verification === "password"));
      } else {
        setError(resetError(reason));
      }
    } finally {
      window.clearTimeout(timeout);
      if (operation.current === controller) {
        setPending(false);
        operation.current = null;
        setBusy(false);
      }
    }
  }

  return {
    step, preview, scope, identity, busy, error, setScope, advance,
    resent: resent === "accepted",
    formRef: (element: HTMLElement | null) => { form.current = element; },
    headingRef: (element: HTMLElement | null) => { heading.current = element; },
    noticeRef: (element: HTMLElement | null) => { notice.current = element; },
    refresh: () => refresh((value) => value + 1),
  };
}
