import { useCallback, useEffect, useRef, useState } from "react";
import { fetchMarketTicker, type MarketTickerResponse } from "../api/marketTicker";

const STORAGE_KEY = "tq.marketTickerPrefs.v1";
const POLL_INTERVAL_MS = 60_000;
const MAX_CUSTOM_SYMBOLS = 16;
const SYMBOL_RE = /^[A-Z0-9^][A-Z0-9.\-^=]{0,15}$/;

interface TickerPreferences {
  customSymbols: string[];
  roomAware: boolean;
  paused: boolean;
  hidden: boolean;
}

const DEFAULT_PREFS: TickerPreferences = {
  customSymbols: [],
  roomAware: true,
  paused: false,
  hidden: false,
};

function loadPrefs(): TickerPreferences {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return DEFAULT_PREFS;
    const parsed = JSON.parse(raw) as Partial<TickerPreferences>;
    const customSymbols = Array.isArray(parsed.customSymbols)
      ? parsed.customSymbols
          .filter((s): s is string => typeof s === "string" && SYMBOL_RE.test(s.toUpperCase()))
          .map((s) => s.toUpperCase())
          .slice(0, MAX_CUSTOM_SYMBOLS)
      : [];
    return {
      customSymbols,
      roomAware: typeof parsed.roomAware === "boolean" ? parsed.roomAware : true,
      paused: typeof parsed.paused === "boolean" ? parsed.paused : false,
      hidden: typeof parsed.hidden === "boolean" ? parsed.hidden : false,
    };
  } catch {
    return DEFAULT_PREFS;
  }
}

function savePrefs(prefs: TickerPreferences): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // Ignore storage quota or private-browsing failures.
  }
}

export interface MarketTickerController {
  readonly data: MarketTickerResponse | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly paused: boolean;
  readonly hidden: boolean;
  readonly roomAware: boolean;
  readonly customSymbols: readonly string[];
  readonly customizeOpen: boolean;
  readonly inputValue: string;
  readonly inputError: string | null;
  readonly togglePaused: () => void;
  readonly toggleHidden: () => void;
  readonly toggleRoomAware: () => void;
  readonly toggleCustomize: () => void;
  readonly closeCustomize: () => void;
  readonly setInputValue: (next: string) => void;
  readonly submitInputSymbol: () => void;
  readonly addSymbol: (raw: string) => string | null;
  readonly removeSymbol: (symbol: string) => void;
  readonly resetSymbols: () => void;
  readonly refresh: () => void;
}

export function useMarketTicker({
  roomId,
  enabled = true,
}: {
  readonly roomId: string | null;
  readonly enabled?: boolean;
}): MarketTickerController {
  const [prefs, setPrefs] = useState<TickerPreferences>(loadPrefs);
  const [data, setData] = useState<MarketTickerResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);
  const [customizeOpen, setCustomizeOpen] = useState(false);
  const [inputValue, setInputValueState] = useState("");
  const [inputError, setInputError] = useState<string | null>(null);
  const activeAbort = useRef<AbortController | null>(null);

  useEffect(() => {
    if (!customizeOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setCustomizeOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [customizeOpen]);

  const updatePrefs = useCallback((updater: (prev: TickerPreferences) => TickerPreferences) => {
    setPrefs(updater);
  }, []);

  useEffect(() => {
    savePrefs(prefs);
  }, [prefs]);

  useEffect(() => {
    if (!enabled || prefs.hidden) {
      activeAbort.current?.abort();
      return;
    }

    let cancelled = false;
    const runFetch = async (showSpinner: boolean) => {
      activeAbort.current?.abort();
      const controller = new AbortController();
      activeAbort.current = controller;
      if (showSpinner) setLoading(true);
      try {
        const result = await fetchMarketTicker({
          symbols: prefs.customSymbols.length > 0 ? prefs.customSymbols : undefined,
          roomId,
          roomAware: prefs.roomAware,
          signal: controller.signal,
        });
        if (!cancelled && !controller.signal.aborted) {
          setData(result);
          setError(null);
        }
      } catch {
        if (!cancelled && !controller.signal.aborted) {
          setError("Market tape temporarily unavailable.");
        }
      } finally {
        if (!cancelled && !controller.signal.aborted) {
          setLoading(false);
        }
      }
    };

    void runFetch(true);
    const interval = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void runFetch(false);
      }
    }, POLL_INTERVAL_MS);

    return () => {
      cancelled = true;
      window.clearInterval(interval);
      activeAbort.current?.abort();
    };
  }, [enabled, prefs.hidden, prefs.customSymbols, prefs.roomAware, roomId, reloadNonce]);

  const togglePaused = useCallback(() => {
    updatePrefs((prev) => ({ ...prev, paused: !prev.paused }));
  }, [updatePrefs]);

  const toggleHidden = useCallback(() => {
    updatePrefs((prev) => ({ ...prev, hidden: !prev.hidden }));
  }, [updatePrefs]);

  const toggleRoomAware = useCallback(() => {
    updatePrefs((prev) => ({ ...prev, roomAware: !prev.roomAware }));
  }, [updatePrefs]);

  const addSymbol = useCallback(
    (raw: string): string | null => {
      const symbol = raw.trim().toUpperCase();
      if (!symbol) return "Enter a ticker symbol (e.g. NVDA, SPY, ^VIX).";
      if (!SYMBOL_RE.test(symbol)) {
        return "Use uppercase letters, digits, '.', '-', '^', or '=' (max 16 chars).";
      }
      const base =
        prefs.customSymbols.length > 0 ? prefs.customSymbols : data?.default_symbols ?? [];
      if (base.includes(symbol)) {
        return null;
      }
      if (base.length >= MAX_CUSTOM_SYMBOLS) {
        return "You can pin up to 16 symbols on the tape.";
      }
      updatePrefs((prev) => {
        const current =
          prev.customSymbols.length > 0 ? prev.customSymbols : data?.default_symbols ?? [];
        if (current.includes(symbol) || current.length >= MAX_CUSTOM_SYMBOLS) {
          return prev;
        }
        return { ...prev, customSymbols: [...current, symbol] };
      });
      return null;
    },
    [prefs.customSymbols, data?.default_symbols, updatePrefs],
  );

  const removeSymbol = useCallback(
    (symbol: string) => {
      const target = symbol.toUpperCase();
      updatePrefs((prev) => {
        const base =
          prev.customSymbols.length > 0 ? prev.customSymbols : data?.default_symbols ?? [];
        return { ...prev, customSymbols: base.filter((s) => s !== target) };
      });
    },
    [data?.default_symbols, updatePrefs],
  );

  const resetSymbols = useCallback(() => {
    updatePrefs((prev) => ({ ...prev, customSymbols: [] }));
  }, [updatePrefs]);

  const refresh = useCallback(() => {
    setReloadNonce((n) => n + 1);
  }, []);

  const toggleCustomize = useCallback(() => {
    setCustomizeOpen((prev) => !prev);
  }, []);

  const closeCustomize = useCallback(() => {
    setCustomizeOpen(false);
  }, []);

  const setInputValue = useCallback((next: string) => {
    setInputValueState(next);
    setInputError(null);
  }, []);

  const submitInputSymbol = useCallback(() => {
    const err = addSymbol(inputValue);
    if (err) {
      setInputError(err);
    } else {
      setInputError(null);
      setInputValueState("");
    }
  }, [addSymbol, inputValue]);

  return {
    data,
    loading,
    error,
    paused: prefs.paused,
    hidden: prefs.hidden,
    roomAware: prefs.roomAware,
    customSymbols: prefs.customSymbols,
    customizeOpen,
    inputValue,
    inputError,
    togglePaused,
    toggleHidden,
    toggleRoomAware,
    toggleCustomize,
    closeCustomize,
    setInputValue,
    submitInputSymbol,
    addSymbol,
    removeSymbol,
    resetSymbols,
    refresh,
  };
}
