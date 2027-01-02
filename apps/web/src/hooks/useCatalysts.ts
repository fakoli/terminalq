import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { createAccountApi } from "../api/accounts";
import {
  CatalystsApiError,
  createCatalystsClient,
  type CatalystCategory,
  type CatalystsApiClient,
  type RoomCatalystsResponse,
} from "../api/catalysts";
import { ApiPayloadError, ApiProblemError } from "../api/client";
import type {
  CatalystPanelFilterCategory,
  CatalystsPanelData,
  CatalystsPanelProps,
} from "../components/CatalystsPanel";
import { useAccountApi } from "./useNativeSession";

const launcherAccountApi = createAccountApi();

export interface UseCatalystsOptions {
  readonly roomId: string | null;
  readonly enabled?: boolean;
  readonly horizonDays?: number;
  readonly ticker?: string;
  readonly client?: CatalystsApiClient;
}

export interface CatalystsController {
  readonly data: CatalystsPanelData | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly selectedCategory: CatalystPanelFilterCategory;
  readonly setSelectedCategory: (category: CatalystPanelFilterCategory) => void;
  readonly setActive: (active: boolean) => void;
  readonly refresh: () => void;
  readonly panelProps: CatalystsPanelProps | null;
}

interface ScopedCatalystsState {
  readonly roomId: string;
  readonly queryKey: string;
  readonly data: CatalystsPanelData | null;
  readonly loading: boolean;
  readonly error: string | null;
}

function makeQueryKey(
  roomId: string | null,
  category: CatalystPanelFilterCategory,
  horizonDays: number | undefined,
  ticker: string | undefined,
): string {
  const normalizedTicker = ticker?.trim().toUpperCase() ?? "";
  return `${roomId ?? ""}::${category}::${horizonDays ?? ""}::${normalizedTicker}`;
}

function toPanelData(response: RoomCatalystsResponse): CatalystsPanelData {
  return {
    room_id: response.room_id,
    mode: response.mode,
    generated_at: response.generated_at,
    horizon_days: response.horizon_days,
    portfolio_grant_active: response.portfolio_grant_active,
    watched_tickers: response.watched_tickers,
    items: response.items.map((item) => ({
      catalyst_id: item.catalyst_id,
      category: item.category,
      title: item.title,
      ticker: item.ticker,
      ticker_origin: item.ticker_origin,
      scheduled_at: item.scheduled_at,
      window_start_at: item.window_start_at,
      window_end_at: item.window_end_at,
      confidence: item.confidence,
      confidence_label: item.confidence_label,
      source_provider_id: item.source_provider_id,
      license_class: item.license_class,
      attribution_text: item.attribution_text,
      source_url: item.source_url,
      filing_cadence_basis: item.filing_cadence_basis,
      recommended_workflow: item.recommended_workflow,
    })),
    total: response.total,
    disclaimers: response.disclaimers,
  };
}

function describeCatalystsError(cause: unknown): string {
  if (cause instanceof CatalystsApiError) {
    if (cause.status === 401 || cause.status === 403) {
      return "You do not have access to view catalysts for this room.";
    }
    return cause.detail;
  }
  if (cause instanceof ApiProblemError) {
    return cause.problem.detail || cause.message;
  }
  if (cause instanceof ApiPayloadError) {
    return "Received an unexpected catalyst schedule payload from the server.";
  }
  return "Upcoming catalysts are currently unavailable. Try again later.";
}

export function useCatalysts({
  roomId,
  enabled = true,
  horizonDays,
  ticker,
  client: providedClient,
}: UseCatalystsOptions): CatalystsController {
  const accountApi = useAccountApi() ?? launcherAccountApi;
  const client = useMemo(
    () => providedClient ?? createCatalystsClient(accountApi.request),
    [providedClient, accountApi.request],
  );

  const [selectedCategory, setSelectedCategoryState] =
    useState<CatalystPanelFilterCategory>("all");
  const [activeOverride, setActiveOverride] = useState<boolean | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);
  const [scopedState, setScopedState] = useState<ScopedCatalystsState | null>(null);
  const isEnabled = activeOverride ?? enabled;
  const activeQueryKey = makeQueryKey(roomId, selectedCategory, horizonDays, ticker);

  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const requestSeqRef = useRef(0);
  const activeRoomRef = useRef<string | null>(roomId);
  activeRoomRef.current = roomId;

  const abortInFlight = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
  }, []);

  // Reset category filter and abort in-flight request immediately on room switch.
  useEffect(() => {
    requestSeqRef.current += 1;
    abortInFlight();
    setSelectedCategoryState("all");
  }, [abortInFlight, roomId]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortInFlight();
    };
  }, [abortInFlight]);

  useEffect(() => {
    if (!roomId || !isEnabled) {
      abortInFlight();
      setScopedState((prev) => (prev && prev.loading ? { ...prev, loading: false } : prev));
      return;
    }

    const requestedRoom = roomId;
    const requestedQueryKey = activeQueryKey;
    abortInFlight();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;

    const categoryParam: CatalystCategory | undefined =
      selectedCategory === "all" ? undefined : selectedCategory;

    setScopedState((prev) => ({
      roomId: requestedRoom,
      queryKey: requestedQueryKey,
      data: prev && prev.queryKey === requestedQueryKey ? prev.data : null,
      loading: true,
      error: null,
    }));

    void client
      .list(
        requestedRoom,
        {
          horizonDays,
          ticker,
          category: categoryParam,
        },
        controller.signal,
      )
      .then((response) => {
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          activeRoomRef.current !== requestedRoom ||
          requestSeqRef.current !== seq
        ) {
          return;
        }
        setScopedState({
          roomId: requestedRoom,
          queryKey: requestedQueryKey,
          data: toPanelData(response),
          loading: false,
          error: null,
        });
      })
      .catch((cause) => {
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          activeRoomRef.current !== requestedRoom ||
          requestSeqRef.current !== seq
        ) {
          return;
        }
        setScopedState((prev) => ({
          roomId: requestedRoom,
          queryKey: requestedQueryKey,
          data: prev && prev.queryKey === requestedQueryKey ? prev.data : null,
          loading: false,
          error: describeCatalystsError(cause),
        }));
      })
      .finally(() => {
        if (abortRef.current === controller) {
          abortRef.current = null;
        }
      });

    return () => {
      if (abortRef.current === controller) {
        controller.abort();
        abortRef.current = null;
      }
    };
  }, [
    abortInFlight,
    activeQueryKey,
    client,
    horizonDays,
    isEnabled,
    reloadNonce,
    roomId,
    selectedCategory,
    ticker,
  ]);

  const setSelectedCategory = useCallback((category: CatalystPanelFilterCategory) => {
    setSelectedCategoryState(category);
  }, []);

  const setActive = useCallback((active: boolean) => {
    setActiveOverride((prev) => (prev === active ? prev : active));
  }, []);

  const refresh = useCallback(() => {
    setReloadNonce((n) => n + 1);
  }, []);

  // Derive synchronously from roomId + active query scope so prior-room or prior-filter data never flashes.
  const current = scopedState && scopedState.queryKey === activeQueryKey ? scopedState : null;
  const data = current?.data ?? null;
  const loading = current?.loading ?? false;
  const error = current?.error ?? null;

  const panelProps: CatalystsPanelProps | null = useMemo(
    () =>
      roomId
        ? {
            data,
            loading,
            error,
            selectedCategory,
            onSelectCategory: setSelectedCategory,
            onRefresh: refresh,
          }
        : null,
    [data, error, loading, refresh, roomId, selectedCategory, setSelectedCategory],
  );

  return {
    data,
    loading,
    error,
    selectedCategory,
    setSelectedCategory,
    setActive,
    refresh,
    panelProps,
  };
}
