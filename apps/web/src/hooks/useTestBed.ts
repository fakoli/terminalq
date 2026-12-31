import { useEffect, useRef, useState } from "react";
import type { AccountSecurity, TestBedPreview, TestBedReset } from "../api/accountAccess";
import { ApiResponseError } from "../api/client";
import { accountError, useRequiredAccountApi } from "./useNativeSession";
import { mailNotice } from "./useAccountAdmin";

type Step = "preview" | "verify" | "confirm" | "scheduled" | "uncertain";

export function useTestBed() {
  const api = useRequiredAccountApi();
  const [step, setStep] = useState<Step>("preview");
  const [preview, setPreview] = useState<TestBedPreview>();
  const [identity, setIdentity] = useState<AccountSecurity>();
  const [scope, setScope] = useState<TestBedReset["scope"]>("desk");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [request, refresh] = useState(0);
  const operation = useRef<AbortController | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    operation.current = controller;
    setBusy(true);
    setPreview(undefined);
    setIdentity(undefined);
    setError("");
    setScope("desk");
    setStep("preview");
    void Promise.all([api.testBedPreview(signal), api.security(signal)]).then(([desk, settings]) => {
      if (signal.aborted) return;
      if (!settings.test_bed) throw new Error();
      setPreview(desk);
      setIdentity(settings);
    }).catch(() => {
      if (!signal.aborted) setError("Couldn’t read the test bed. Check your connection and refresh the preview.");
    }).finally(() => {
      if (!signal.aborted) {
        operation.current = null;
        setBusy(false);
      }
    });
    return () => { controller.abort(); operation.current?.abort(); };
  }, [api, request]);

  async function advance(fields: FormData, resend = false) {
    if (operation.current || !identity || !preview || preview.busy || step === "scheduled" || step === "uncertain") return;
    const controller = new AbortController();
    const { signal } = controller;
    operation.current = controller;
    setBusy(true);
    setError("");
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
        await api.confirmVerification(String(fields.get("verification_code") ?? ""));
        if (!signal.aborted) setStep("confirm");
      } else if (identity.verification === "email") {
        const delivery = await api.startVerification();
        if (signal.aborted) return;
        setStep("verify");
        if (delivery !== "accepted") setError(mailNotice(delivery, "Verification email"));
      } else {
        setStep("confirm");
      }
    } catch (reason) {
      if (signal.aborted) return;
      if (step === "confirm" && (!(reason instanceof ApiResponseError) || reason.status >= 500)) {
        setStep("uncertain");
      } else if (step === "confirm") {
        setPreview(undefined);
        setStep("preview");
        setError(reason instanceof ApiResponseError && reason.status === 409 ?
          "The desk changed or this preview expired. Refresh the preview before you continue." : accountError(reason));
      } else {
        setError(accountError(reason));
      }
    } finally {
      if (!signal.aborted) {
        operation.current = null;
        setBusy(false);
      }
    }
  }

  return {
    step, preview, scope, identity, busy, error, setScope, advance,
    refresh: () => refresh((value) => value + 1),
  };
}
