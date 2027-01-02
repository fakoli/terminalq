import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createAccountApi } from "../api/accounts";
import {
  WorkbenchApiError,
  createVisualWorkbenchApi,
  type YieldCurveResponse,
} from "../api/visualWorkbench";
import { useAccountApi } from "./useNativeSession";

const launcherAccountApi = createAccountApi();
const DATE_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

export interface YieldCurveControls {
  readonly asOf: string;
  readonly setAsOf: (value: string) => void;
  readonly tenorIndex: number;
  readonly setTenorIndex: (index: number) => void;
  readonly data: YieldCurveResponse | null;
  readonly busy: boolean;
  readonly error: string | null;
  readonly load: () => void;
}

export function useYieldCurve(initialAsOf = ""): YieldCurveControls {
  const accountApi = useAccountApi() ?? launcherAccountApi;
  const api = useMemo(
    () => createVisualWorkbenchApi(accountApi.request),
    [accountApi.request],
  );

  const [asOf, setAsOf] = useState(initialAsOf);
  const [tenorIndex, setTenorIndex] = useState(0);
  const [data, setData] = useState<YieldCurveResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const activeAsOfRef = useRef(initialAsOf);
  const prevInitialRef = useRef(initialAsOf);

  const runFetch = useCallback(
    async (requestedDate: string) => {
      activeAsOfRef.current = requestedDate;
      const trimmed = requestedDate.trim();
      if (trimmed !== "" && !DATE_PATTERN.test(trimmed)) {
        abortRef.current?.abort();
        abortRef.current = null;
        setBusy(false);
        setError("Enter a valid date formatted as YYYY-MM-DD, or leave blank for latest.");
        return;
      }
      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      setBusy(true);
      setError(null);
      try {
        const result = await api.yieldCurve(trimmed || undefined, controller.signal);
        if (!mountedRef.current || controller.signal.aborted || abortRef.current !== controller) {
          return;
        }
        setData(result);
        setTenorIndex(0);
      } catch (cause) {
        if (!mountedRef.current || controller.signal.aborted || abortRef.current !== controller) {
          return;
        }
        if (cause instanceof WorkbenchApiError) {
          if (cause.status === 401 || cause.status === 403) {
            setData(null);
            setError("Sign in to view Treasury yield curves.");
          } else {
            setError(cause.detail);
          }
        } else {
          setError("Yield curve data is unavailable right now. Try again later.");
        }
      } finally {
        if (abortRef.current === controller) {
          abortRef.current = null;
          if (mountedRef.current) setBusy(false);
        }
      }
    },
    [api],
  );

  useEffect(() => {
    mountedRef.current = true;
    if (prevInitialRef.current !== initialAsOf) {
      prevInitialRef.current = initialAsOf;
      activeAsOfRef.current = initialAsOf;
      setAsOf(initialAsOf);
    }
    void runFetch(activeAsOfRef.current);
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
      abortRef.current = null;
    };
  }, [initialAsOf, runFetch]);

  const load = useCallback(() => {
    void runFetch(asOf);
  }, [asOf, runFetch]);

  return {
    asOf,
    setAsOf,
    tenorIndex,
    setTenorIndex,
    data,
    busy,
    error,
    load,
  };
}
