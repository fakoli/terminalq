import { useContext, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createAccountApi, type NativeSession } from "../api/accounts";
import { supportsPasskeys } from "../api/passkeys";
import { ApiResponseError, isApiProblemError } from "../api/client";

import { AccountContext } from "../accounts/context";

export function useAccountApi() {
  const id = useContext(AccountContext)?.session.session_id;
  return useMemo(() => id ? createAccountApi(id) : null, [id]);
}

export function useRequiredAccountApi() {
  const api = useAccountApi();
  if (!api) throw new Error("Account settings need a signed-in workspace.");
  return api;
}

const publicApi = createAccountApi();

export function localSignInLink() {
  if (location.protocol !== "http:" || !["127.0.0.1", "[::1]"].includes(location.hostname)) return null;
  const local = new URL(location.origin);
  local.hostname = "localhost";
  return local.href;
}

export function useSignInOptions() {
  const [email, setEmail] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    void publicApi.emailEnabled(controller.signal).then((enabled) => {
      if (!controller.signal.aborted) setEmail(enabled);
    }).catch(() => { /* Password sign-in remains available during a delivery outage. */ });
    return () => controller.abort();
  }, []);
  return {
    email, request: publicApi.requestRecovery, complete: publicApi.completeRecovery, passkeyError,
    canUsePasskeys: supportsPasskeys(), local: localSignInLink(),
  };
}

export function passkeyError(error: unknown) {
  if (error instanceof DOMException && ["AbortError", "NotAllowedError"].includes(error.name)) {
    return "Passkey request canceled or timed out. Try again when you’re ready.";
  }
  if (error instanceof DOMException && error.name === "InvalidStateError") {
    return "This device already has a passkey for this account.";
  }
  if (error instanceof ApiResponseError && error.status !== 401) return accountError(error);
  return "Couldn’t verify this passkey. Try another device or use your password.";
}

export function accountError(error: unknown): string {
  if (error instanceof ApiResponseError) {
    switch (error.status) {
      case 401: return "Check your username and password. After several attempts, wait a minute and try again.";
      case 403: return "You don’t have access to that action. Refresh to check your access.";
      case 409: return "The record changed. Review the latest details and try again.";
    }
    if (isApiProblemError(error) && error.errors[0]) return error.errors[0].message;
  }
  return "Unable to reach the workspace. Try again.";
}

export function useNativeSession() {
  const [session, setSession] = useState<NativeSession | null>();
  const [notice, setNotice] = useState("");
  const [failed, setFailed] = useState(false);
  const revision = useRef(0);
  const channel = useRef<BroadcastChannel | null>(null);
  const api = useMemo(() => createAccountApi(session?.session_id), [session?.session_id]);

  const refresh = useCallback(async () => {
    const current = ++revision.current;
    try {
      const next = await publicApi.current();
      if (current !== revision.current) return;
      setSession((existing) => existing?.session_id === next.session_id ? existing : next);
      setFailed(false);
    } catch (error) {
      if (current !== revision.current) return;
      if (error instanceof ApiResponseError && error.status === 401) {
        setSession(null);
        setFailed(false);
      } else {
        setFailed(true);
      }
    }
  }, []);

  useEffect(() => {
    const sync = typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel("workspace-session");
    channel.current = sync;
    const update = () => { void refresh(); };
    if (sync) sync.onmessage = () => {
      setSession(undefined);
      setNotice("");
      update();
    };
    window.addEventListener("pageshow", update);
    window.addEventListener("focus", update);
    update();
    return () => {
      revision.current++;
      sync?.close();
      channel.current = null;
      window.removeEventListener("pageshow", update);
      window.removeEventListener("focus", update);
    };
  }, [refresh]);

  useEffect(() => {
    if (!session) return;
    const timer = window.setInterval(refresh, 4000);
    return () => window.clearInterval(timer);
  }, [refresh, session]);

  function changed(next: NativeSession | null, message = "") {
    revision.current++;
    setNotice(message);
    setSession(next);
    setFailed(false);
    channel.current?.postMessage("changed");
  }

  async function signIn(username: string, password: string, newPassword?: string) {
    const result = await publicApi.login({ username, password, new_password: newPassword });
    if ("change_required" in result) return false;
    changed(result);
    return true;
  }

  async function signOut() {
    await api.logout();
    changed(null, "You’re signed out.");
  }

  const activePasskey = useRef<AbortController | null>(null);
  const cancelPasskey = useCallback(() => activePasskey.current?.abort(), []);
  useEffect(() => cancelPasskey, [session, cancelPasskey]);

  async function signInWithPasskey() {
    cancelPasskey();
    const controller = new AbortController();
    activePasskey.current = controller;
    try {
      const next = await publicApi.signInWithPasskey(controller.signal);
      if (!controller.signal.aborted) changed(next);
    } finally {
      if (activePasskey.current === controller) activePasskey.current = null;
    }
  }

  async function changePassword(current: string, next: string) {
    await api.changePassword({ password: current, new_password: next });
    changed(null, "Password changed. Sign in again on each device.");
  }

  return { session, notice, failed, refresh, signIn, signInWithPasskey, cancelPasskey, signOut, changePassword, accountError };
}
