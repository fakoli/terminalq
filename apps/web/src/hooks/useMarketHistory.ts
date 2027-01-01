import { useEffect, useRef, useState } from "react";
import type { ChartRequest, MarketHistory } from "../api/marketHistory";
import { createAccountApi } from "../api/accounts";
import { ApiResponseError } from "../api/client";
import { useAccountApi } from "./useNativeSession";

// The local launcher also supports an owner session without a native account.
const launcher = createAccountApi();

export interface MarketHistoryControls {
  history?: MarketHistory;
  busy: boolean;
  error: string;
  ticker: string;
  setTicker: (ticker: string) => void;
  range: ChartRequest["range"];
  candles: boolean;
  setCandles: (enabled: boolean) => void;
  index: number;
  setIndex: (index: number) => void;
  load: () => void;
  choosePeriod: (period: ChartRequest["range"]) => void;
}

export function useMarketHistory(initialSymbol?: string | null): MarketHistoryControls {
  const api = useAccountApi() ?? launcher;
  const pending = useRef<AbortController | null>(null);
  const autoLoadedRef = useRef<string | null>(null);
  const [ticker, setTicker] = useState(() => (initialSymbol ? initialSymbol.trim().toUpperCase() : ""));
  const [range, setRange] = useState<ChartRequest["range"]>("1mo");
  const [candles, setCandles] = useState(true);
  const [index, setIndex] = useState(0);
  const [history, setHistory] = useState<MarketHistory>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => () => {
    pending.current?.abort();
    pending.current = null;
    autoLoadedRef.current = null;
  }, []);

  async function requestHistory(query: ChartRequest) {
    pending.current?.abort();
    setHistory(undefined);
    if (!/^[A-Z0-9][A-Z0-9.-]{0,15}$/.test(query.symbol)) {
      pending.current = null;
      setBusy(false);
      setError("Enter a stock or ETF ticker, such as MSFT.");
      return;
    }
    const controller = new AbortController();
    pending.current = controller;
    setBusy(true);
    setError("");
    try {
      const result = await api.marketHistory(query, controller.signal);
      if (pending.current === controller && !controller.signal.aborted) {
        setIndex(result.bars.length - 1);
        setHistory(result);
      }
    } catch (cause) {
      if (pending.current === controller && !controller.signal.aborted) {
        setError(cause instanceof ApiResponseError && [401, 403].includes(cause.status)
          ? "Sign in as the live workspace owner to view charts."
          : `Daily prices unavailable for ${query.symbol}. Check the ticker or try again later.`);
      }
    } finally {
      if (pending.current === controller) {
        pending.current = null;
        if (!controller.signal.aborted) setBusy(false);
      }
    }
  }

  useEffect(() => {
    const normalized = initialSymbol ? initialSymbol.trim().toUpperCase() : "";
    if (normalized && normalized !== autoLoadedRef.current && /^[A-Z0-9][A-Z0-9.-]{0,15}$/.test(normalized)) {
      autoLoadedRef.current = normalized;
      setTicker(normalized);
      void requestHistory({ symbol: normalized, range: "1mo" });
    }
  }, [initialSymbol]);
  const symbol = ticker.trim().toUpperCase();
  const visible = history?.symbol === symbol && history.range === range ? history : undefined;
  return {
    history: visible, busy, error, ticker, setTicker, range, candles, setCandles, index, setIndex,
    load: () => { if (!busy) void requestHistory({ symbol, range }); },
    choosePeriod(period: ChartRequest["range"]) {
      if (busy || period === range) return;
      setRange(period);
      if (visible) void requestHistory({ symbol, range: period });
    },
  };
}
