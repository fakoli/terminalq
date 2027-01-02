import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createAccountApi } from "../api/accounts";
import {
  WorkbenchApiError,
  createVisualWorkbenchApi,
  type CompareRange,
  type MarketCompareResponse,
} from "../api/visualWorkbench";
import { useAccountApi } from "./useNativeSession";

const launcherAccountApi = createAccountApi();
const SYMBOL_PATTERN = /^[A-Z0-9][A-Z0-9.-]{0,15}$/;

export interface MarketCompareControls {
  readonly symbolsText: string;
  readonly setSymbolsText: (value: string) => void;
  readonly range: CompareRange;
  readonly chooseRange: (next: CompareRange) => void;
  readonly sessionIndex: number;
  readonly setSessionIndex: (index: number) => void;
  readonly data: MarketCompareResponse | null;
  readonly busy: boolean;
  readonly error: string | null;
  readonly load: () => void;
}

function parseSymbols(raw: string): string[] | null {
  const parts = raw
    .split(/[\s,]+/)
    .map((s) => s.trim().toUpperCase())
    .filter((s) => s.length > 0);
  const unique = Array.from(new Set(parts));
  if (unique.length < 2 || unique.length > 5) return null;
  if (!unique.every((s) => SYMBOL_PATTERN.test(s))) return null;
  return unique;
}

export function useMarketCompare(initialSymbols = "NVDA,AMD"): MarketCompareControls {
  const accountApi = useAccountApi() ?? launcherAccountApi;
  const api = useMemo(
    () => createVisualWorkbenchApi(accountApi.request),
    [accountApi.request],
  );

  const [symbolsText, setSymbolsText] = useState(initialSymbols);
  const [range, setRange] = useState<CompareRange>("3mo");
  const [sessionIndex, setSessionIndex] = useState(0);
  const [data, setData] = useState<MarketCompareResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const activeQueryRef = useRef<{ symbols: string; range: CompareRange }>({
    symbols: initialSymbols,
    range: "3mo",
  });
  const prevInitialRef = useRef(initialSymbols);

  const runCompare = useCallback(
    async (rawSymbols: string, nextRange: CompareRange) => {
      activeQueryRef.current = { symbols: rawSymbols, range: nextRange };
      setData(null);
      const parsed = parseSymbols(rawSymbols);
      if (!parsed) {
        abortRef.current?.abort();
        abortRef.current = null;
        setBusy(false);
        setError("Enter 2 to 5 distinct tickers separated by commas (for example NVDA, AMD).");
        return;
      }
      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      setBusy(true);
      setError(null);
      try {
        const result = await api.compare(parsed, nextRange, controller.signal);
        if (!mountedRef.current || controller.signal.aborted || abortRef.current !== controller) {
          return;
        }
        setData(result);
        setSessionIndex(Math.max(0, result.aligned_sessions.length - 1));
      } catch (cause) {
        if (!mountedRef.current || controller.signal.aborted || abortRef.current !== controller) {
          return;
        }
        if (cause instanceof WorkbenchApiError) {
          if (cause.status === 401 || cause.status === 403) {
            setData(null);
            setError("Sign in to compare symbols.");
          } else {
            setError(cause.detail);
          }
        } else {
          setError("Peer comparison is unavailable right now. Check the tickers and retry.");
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
    if (prevInitialRef.current !== initialSymbols) {
      prevInitialRef.current = initialSymbols;
      activeQueryRef.current = { symbols: initialSymbols, range: "3mo" };
      setSymbolsText(initialSymbols);
      setRange("3mo");
    }
    const { symbols, range: activeRange } = activeQueryRef.current;
    void runCompare(symbols, activeRange);
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
      abortRef.current = null;
    };
  }, [initialSymbols, runCompare]);

  const chooseRange = useCallback(
    (next: CompareRange) => {
      if (next === range && data?.range === next && !error) return;
      setRange(next);
      void runCompare(symbolsText, next);
    },
    [data?.range, error, range, runCompare, symbolsText],
  );

  const load = useCallback(() => {
    void runCompare(symbolsText, range);
  }, [range, runCompare, symbolsText]);

  const visibleData = data && data.range === range ? data : null;

  return {
    symbolsText,
    setSymbolsText,
    range,
    chooseRange,
    sessionIndex,
    setSessionIndex,
    data: visibleData,
    busy,
    error,
    load,
  };
}
