import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createAccountApi } from "../api/accounts";
import { ApiResponseError, type ProblemFieldError } from "../api/client";
import {
  PortfolioDeskApiError,
  createPortfolioDeskApi,
  type PortfolioAssetClass,
  type PortfolioCsvImportInput,
  type PortfolioImportRecord,
  type PortfolioPositionsResponse,
  type PortfolioPositionsUpdateRequest,
} from "../api/portfolioDesk";
import {
  createServicesPrivacyClient,
  type ServiceBinding,
} from "../api/servicesPrivacy";
import { useAccountApi } from "./useNativeSession";

const launcherAccountApi = createAccountApi();

function makeIdempotencyKey(prefix: string): string {
  const rand =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID().replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 16)
      : Math.random().toString(36).slice(2, 14);
  return `${prefix}-${Date.now().toString(36)}-${rand}`;
}

export interface PortfolioDeskState {
  readonly data: PortfolioPositionsResponse | null;
  readonly loading: boolean;
  readonly saving: boolean;
  readonly importing: boolean;
  readonly togglingRoomGrant: boolean;
  readonly error: string | null;
  readonly fieldErrors: readonly ProblemFieldError[];
  readonly conflictMessage: string | null;
  readonly statusMessage: string | null;
  readonly importResult: PortfolioImportRecord | null;
  readonly portfolioBinding: ServiceBinding | null;
  readonly botReadAllowedForRoom: boolean;
  readonly bindingLoadError: string | null;
  readonly reload: () => Promise<void>;
  readonly savePositions: (
    request: PortfolioPositionsUpdateRequest,
  ) => Promise<boolean>;
  readonly importCsv: (input: PortfolioCsvImportInput) => Promise<boolean>;
  readonly setRoomBotRead: (allowed: boolean) => Promise<boolean>;
  readonly clearFeedback: () => void;
}

export function usePortfolioDesk(
  enabled: boolean,
  roomId: string | null,
): PortfolioDeskState {
  const accountApi = useAccountApi() ?? launcherAccountApi;
  const portfolioApi = useMemo(
    () => createPortfolioDeskApi(accountApi.request),
    [accountApi.request],
  );
  const servicesApi = useMemo(
    () => createServicesPrivacyClient({ fetchImplementation: accountApi.request }),
    [accountApi.request],
  );

  const [data, setData] = useState<PortfolioPositionsResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [importing, setImporting] = useState(false);
  const [togglingRoomGrant, setTogglingRoomGrant] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [fieldErrors, setFieldErrors] = useState<readonly ProblemFieldError[]>([]);
  const [conflictMessage, setConflictMessage] = useState<string | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [importResult, setImportResult] = useState<PortfolioImportRecord | null>(null);
  const [portfolioBinding, setPortfolioBinding] = useState<ServiceBinding | null>(null);
  const [bindingLoadError, setBindingLoadError] = useState<string | null>(null);

  const loadAbortRef = useRef<AbortController | null>(null);

  const clearFeedback = useCallback(() => {
    setError(null);
    setFieldErrors([]);
    setConflictMessage(null);
    setStatusMessage(null);
  }, []);

  const loadAll = useCallback(async () => {
    loadAbortRef.current?.abort();
    const controller = new AbortController();
    loadAbortRef.current = controller;
    setLoading(true);
    setError(null);
    setBindingLoadError(null);

    try {
      const positions = await portfolioApi.getPositions(controller.signal);
      if (controller.signal.aborted || loadAbortRef.current !== controller) return;
      setData(positions);
      setConflictMessage(null);
    } catch (cause) {
      if (controller.signal.aborted || loadAbortRef.current !== controller) return;
      if (cause instanceof PortfolioDeskApiError) {
        setError(
          cause.status === 401 || cause.status === 403
            ? "Owner access is required to view or manage portfolio holdings."
            : cause.detail,
        );
        setFieldErrors(cause.fieldErrors);
      } else {
        setError("Portfolio data is unavailable right now. Try refreshing.");
      }
    }

    try {
      const list = await servicesApi.listServices(
        { provider: "portfolio", status: "connected" },
        controller.signal,
      );
      if (controller.signal.aborted || loadAbortRef.current !== controller) return;
      const connected = list.items.find((b: ServiceBinding) => b.provider === "portfolio" && b.status === "connected") ?? null;
      setPortfolioBinding(connected);
    } catch {
      if (controller.signal.aborted || loadAbortRef.current !== controller) return;
      setPortfolioBinding(null);
      setBindingLoadError("Could not read room service permissions. Bot read access stays off until permissions load.");
    } finally {
      if (loadAbortRef.current === controller) {
        loadAbortRef.current = null;
        if (!controller.signal.aborted) setLoading(false);
      }
    }
  }, [portfolioApi, servicesApi]);

  useEffect(() => {
    if (!enabled) return;
    void loadAll();
    return () => {
      loadAbortRef.current?.abort();
      loadAbortRef.current = null;
    };
  }, [enabled, loadAll]);

  const savePositions = useCallback(
    async (request: PortfolioPositionsUpdateRequest): Promise<boolean> => {
      setSaving(true);
      setError(null);
      setFieldErrors([]);
      setConflictMessage(null);
      setStatusMessage(null);
      try {
        const updated = await portfolioApi.updatePositions({
          ...request,
          idempotency_key: request.idempotency_key ?? makeIdempotencyKey("port-put"),
        });
        setData(updated);
        setStatusMessage(`Saved portfolio revision ${updated.revision}.`);
        return true;
      } catch (cause) {
        if (cause instanceof PortfolioDeskApiError) {
          if (cause.status === 409) {
            setConflictMessage(
              cause.code === "stale_revision"
                ? "Another update changed this portfolio. Refresh to load the latest revision before saving again."
                : cause.detail,
            );
          } else {
            setError(cause.detail);
            setFieldErrors(cause.fieldErrors);
          }
        } else {
          setError("Could not save portfolio changes. Check your entries and try again.");
        }
        return false;
      } finally {
        setSaving(false);
      }
    },
    [portfolioApi],
  );

  const importCsv = useCallback(
    async (input: PortfolioCsvImportInput): Promise<boolean> => {
      setImporting(true);
      setError(null);
      setFieldErrors([]);
      setConflictMessage(null);
      setStatusMessage(null);
      setImportResult(null);
      try {
        const record = await portfolioApi.importCsv({
          ...input,
          idempotency_key: input.idempotency_key ?? makeIdempotencyKey("port-csv"),
        });
        setImportResult(record);
        setStatusMessage(
          `Imported ${record.holding_count} holdings (${record.total_market_value_display}). Bot access remains off until you enable it for a room.`,
        );
        await loadAll();
        return true;
      } catch (cause) {
        if (cause instanceof PortfolioDeskApiError) {
          if (cause.status === 409) {
            setConflictMessage(cause.detail);
          } else {
            setError(cause.detail);
            setFieldErrors(cause.fieldErrors);
          }
        } else {
          setError("Could not import the CSV file. Check the rows and try again.");
        }
        return false;
      } finally {
        setImporting(false);
      }
    },
    [loadAll, portfolioApi],
  );

  const setRoomBotRead = useCallback(
    async (allowed: boolean): Promise<boolean> => {
      if (!roomId || !portfolioBinding) return false;
      setTogglingRoomGrant(true);
      setError(null);
      setConflictMessage(null);
      setStatusMessage(null);
      const currentRooms = new Set(portfolioBinding.permitted_room_ids);
      if (allowed) {
        currentRooms.add(roomId);
      } else {
        currentRooms.delete(roomId);
      }
      try {
        const updated = await servicesApi.updateService(portfolioBinding.binding_id, {
          expected_revision: portfolioBinding.revision,
          permitted_room_ids: Array.from(currentRooms).sort(),
          idempotency_key: makeIdempotencyKey("port-grant"),
        });
        setPortfolioBinding(updated);
        setStatusMessage(
          allowed
            ? "Bots in this room can read portfolio positions. Posting holdings to a shared room still requires disclosure approval."
            : "Bot portfolio access is off for this room.",
        );
        return true;
      } catch (cause) {
        if (
          (cause instanceof PortfolioDeskApiError || cause instanceof ApiResponseError) &&
          cause.status === 409
        ) {
          setConflictMessage(
            "Room service permissions changed in another tab. Refresh before toggling again.",
          );
        } else {
          setError("Could not update room portfolio access. Refresh and try again.");
        }
        return false;
      } finally {
        setTogglingRoomGrant(false);
      }
    },
    [portfolioBinding, roomId, servicesApi],
  );

  // Fail closed: default false unless a connected portfolio binding explicitly permits this room.
  const botReadAllowedForRoom = useMemo(() => {
    if (!roomId || !portfolioBinding || portfolioBinding.status !== "connected") return false;
    return portfolioBinding.permitted_room_ids.includes(roomId);
  }, [portfolioBinding, roomId]);

  return {
    data,
    loading,
    saving,
    importing,
    togglingRoomGrant,
    error,
    fieldErrors,
    conflictMessage,
    statusMessage,
    importResult,
    portfolioBinding,
    botReadAllowedForRoom,
    bindingLoadError,
    reload: loadAll,
    savePositions,
    importCsv,
    setRoomBotRead,
    clearFeedback,
  };
}

export interface PortfolioDraftPosition {
  readonly symbol: string;
  readonly name: string;
  readonly asset_class: PortfolioAssetClass;
  readonly shares: string;
  readonly last_price_cents: string;
  readonly cost_basis_cents: string;
  readonly sector: string;
}

export interface PortfolioCapsDialogControls {
  readonly desk: PortfolioDeskState;
  readonly baseCurrency: string;
  readonly setBaseCurrency: (value: string) => void;
  readonly capTenths: string;
  readonly setCapTenths: (value: string) => void;
  readonly equityPct: string;
  readonly setEquityPct: (value: string) => void;
  readonly fixedIncomePct: string;
  readonly setFixedIncomePct: (value: string) => void;
  readonly cashPct: string;
  readonly setCashPct: (value: string) => void;
  readonly positions: readonly PortfolioDraftPosition[];
  readonly updateRow: (index: number, patch: Partial<PortfolioDraftPosition>) => void;
  readonly addRow: () => void;
  readonly removeRow: (index: number) => void;
  readonly csvAccountLabel: string;
  readonly setCsvAccountLabel: (value: string) => void;
  readonly csvAsOf: string;
  readonly setCsvAsOf: (value: string) => void;
  readonly csvCurrency: string;
  readonly setCsvCurrency: (value: string) => void;
  readonly csvText: string;
  readonly setCsvText: (value: string) => void;
  readonly dragActive: boolean;
  readonly setDragActive: (value: boolean) => void;
  readonly applyCsvContent: (content: string) => void;
  readonly submitImport: () => Promise<void>;
  readonly submitSave: () => Promise<void>;
  readonly refresh: () => void;
}

function toDraftPositions(data: PortfolioPositionsResponse): PortfolioDraftPosition[] {
  return data.positions.map((pos) => ({
    symbol: pos.symbol,
    name: pos.name,
    asset_class: pos.asset_class,
    shares: String(pos.shares),
    last_price_cents: String(pos.last_price_cents),
    cost_basis_cents:
      pos.cost_basis_cents === null || pos.cost_basis_cents === undefined
        ? ""
        : String(pos.cost_basis_cents),
    sector: pos.sector ?? "",
  }));
}

export function usePortfolioCapsDialog(
  enabled: boolean,
  roomId: string | null,
): PortfolioCapsDialogControls {
  const desk = usePortfolioDesk(enabled, roomId);
  const [baseCurrency, setBaseCurrency] = useState("USD");
  const [capTenths, setCapTenths] = useState("150");
  const [equityPct, setEquityPct] = useState("60");
  const [fixedIncomePct, setFixedIncomePct] = useState("30");
  const [cashPct, setCashPct] = useState("10");
  const [positions, setPositions] = useState<PortfolioDraftPosition[]>([]);
  const [syncedRevision, setSyncedRevision] = useState<number | null>(null);
  const [csvAccountLabel, setCsvAccountLabel] = useState("Main brokerage");
  const [csvAsOf, setCsvAsOf] = useState(() => new Date().toISOString().slice(0, 10));
  const [csvCurrency, setCsvCurrency] = useState("USD");
  const [csvText, setCsvText] = useState("");
  const [dragActive, setDragActive] = useState(false);

  useEffect(() => {
    if (desk.data && desk.data.revision !== syncedRevision) {
      setBaseCurrency(desk.data.base_currency);
      setCapTenths(String(desk.data.single_name_cap_tenths_pct));
      setEquityPct(String(desk.data.target_mix.equity_pct));
      setFixedIncomePct(String(desk.data.target_mix.fixed_income_pct));
      setCashPct(String(desk.data.target_mix.cash_pct));
      setPositions(toDraftPositions(desk.data));
      setSyncedRevision(desk.data.revision);
    }
  }, [desk.data, syncedRevision]);

  const submitSave = useCallback(async () => {
    if (!desk.data) return;
    const ok = await desk.savePositions({
      expected_revision: desk.data.revision,
      base_currency: baseCurrency.trim().toUpperCase(),
      single_name_cap_tenths_pct: Number(capTenths),
      target_mix: {
        equity_pct: Number(equityPct),
        fixed_income_pct: Number(fixedIncomePct),
        cash_pct: Number(cashPct),
      },
      positions: positions.map((row) => ({
        symbol: row.symbol.trim().toUpperCase(),
        name: row.name.trim(),
        asset_class: row.asset_class,
        shares: Number(row.shares),
        last_price_cents: Number(row.last_price_cents),
        cost_basis_cents:
          row.cost_basis_cents.trim() === "" ? null : Number(row.cost_basis_cents),
        sector: row.sector.trim() === "" ? null : row.sector.trim(),
      })),
    });
    if (ok) {
      setSyncedRevision(null);
    }
  }, [baseCurrency, capTenths, cashPct, desk, equityPct, fixedIncomePct, positions]);

  const submitImport = useCallback(async () => {
    const ok = await desk.importCsv({
      account_label: csvAccountLabel.trim(),
      as_of: csvAsOf.trim(),
      currency: csvCurrency.trim().toUpperCase(),
      holdings_csv: csvText,
    });
    if (ok) {
      setSyncedRevision(null);
    }
  }, [csvAccountLabel, csvAsOf, csvCurrency, csvText, desk]);

  const updateRow = useCallback((index: number, patch: Partial<PortfolioDraftPosition>) => {
    setPositions((prev) => prev.map((row, i) => (i === index ? { ...row, ...patch } : row)));
  }, []);

  const addRow = useCallback(() => {
    setPositions((prev) => [
      ...prev,
      {
        symbol: "",
        name: "",
        asset_class: "single_name_equity",
        shares: "0",
        last_price_cents: "0",
        cost_basis_cents: "",
        sector: "",
      },
    ]);
  }, []);

  const removeRow = useCallback((index: number) => {
    setPositions((prev) => prev.filter((_, i) => i !== index));
  }, []);

  const applyCsvContent = useCallback((content: string) => {
    setCsvText(content);
  }, []);

  const refresh = useCallback(() => {
    setSyncedRevision(null);
    void desk.reload();
  }, [desk]);

  return {
    desk,
    baseCurrency,
    setBaseCurrency,
    capTenths,
    setCapTenths,
    equityPct,
    setEquityPct,
    fixedIncomePct,
    setFixedIncomePct,
    cashPct,
    setCashPct,
    positions,
    updateRow,
    addRow,
    removeRow,
    csvAccountLabel,
    setCsvAccountLabel,
    csvAsOf,
    setCsvAsOf,
    csvCurrency,
    setCsvCurrency,
    csvText,
    setCsvText,
    dragActive,
    setDragActive,
    applyCsvContent,
    submitImport,
    submitSave,
    refresh,
  };
}
