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

function parseFiniteNonNegative(raw: string): number | null {
  const trimmed = raw.trim();
  if (trimmed === "") return null;
  const num = Number(trimmed);
  return Number.isFinite(num) && num >= 0 ? num : null;
}

function parseNonNegativeSafeInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (trimmed === "" || !/^\d+$/.test(trimmed)) return null;
  const num = Number(trimmed);
  return Number.isSafeInteger(num) && num >= 0 ? num : null;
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
  readonly savePositions: (request: PortfolioPositionsUpdateRequest) => Promise<boolean>;
  readonly importCsv: (input: PortfolioCsvImportInput) => Promise<boolean>;
  readonly setRoomBotRead: (allowed: boolean) => Promise<boolean>;
  readonly reportValidationError: (message: string, errors: readonly ProblemFieldError[]) => void;
}

export function usePortfolioDesk(roomId: string | null): PortfolioDeskState {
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

  const mountedRef = useRef(true);
  const loadAbortRef = useRef<AbortController | null>(null);
  const saveAbortRef = useRef<AbortController | null>(null);
  const importAbortRef = useRef<AbortController | null>(null);
  const roomGrantAbortRef = useRef<AbortController | null>(null);
  const pendingSaveKeyRef = useRef<{ fingerprint: string; key: string } | null>(null);
  const pendingCsvKeyRef = useRef<{ fingerprint: string; key: string } | null>(null);
  const pendingGrantKeyRef = useRef<{ fingerprint: string; key: string } | null>(null);

  const handleAuthFailure = useCallback(() => {
    setData(null);
    setImportResult(null);
    setPortfolioBinding(null);
    setConflictMessage(null);
    setStatusMessage(null);
    setError("Owner access is required to view or manage portfolio holdings.");
    setFieldErrors([]);
  }, []);

  const abortActiveLoad = useCallback(() => {
    if (loadAbortRef.current) {
      loadAbortRef.current.abort();
      loadAbortRef.current = null;
      if (mountedRef.current) setLoading(false);
    }
  }, []);

  const reportValidationError = useCallback(
    (message: string, errors: readonly ProblemFieldError[]) => {
      setError(message);
      setFieldErrors(errors);
      setConflictMessage(null);
      setStatusMessage(null);
    },
    [],
  );

  const loadAll = useCallback(async () => {
    loadAbortRef.current?.abort();
    const controller = new AbortController();
    loadAbortRef.current = controller;
    setLoading(true);
    setError(null);
    setFieldErrors([]);
    setBindingLoadError(null);

    try {
      const positions = await portfolioApi.getPositions(controller.signal);
      if (!mountedRef.current || controller.signal.aborted || loadAbortRef.current !== controller) {
        return;
      }
      setData(positions);
      setConflictMessage(null);
    } catch (cause) {
      if (!mountedRef.current || controller.signal.aborted || loadAbortRef.current !== controller) {
        return;
      }
      if (cause instanceof PortfolioDeskApiError) {
        if (cause.status === 401 || cause.status === 403) {
          handleAuthFailure();
        } else {
          setError(cause.detail);
          setFieldErrors(cause.fieldErrors);
        }
      } else {
        setError("Portfolio data is unavailable right now. Try refreshing.");
        setFieldErrors([]);
      }
    }

    try {
      const list = await servicesApi.listServices(
        { provider: "portfolio", status: "connected" },
        controller.signal,
      );
      if (!mountedRef.current || controller.signal.aborted || loadAbortRef.current !== controller) {
        return;
      }
      const connected =
        list.items.find((b: ServiceBinding) => b.provider === "portfolio" && b.status === "connected") ??
        null;
      setPortfolioBinding(connected);
    } catch (cause) {
      if (!mountedRef.current || controller.signal.aborted || loadAbortRef.current !== controller) {
        return;
      }
      if (cause instanceof ApiResponseError && (cause.status === 401 || cause.status === 403)) {
        handleAuthFailure();
      } else {
        setPortfolioBinding(null);
        setBindingLoadError(
          "Could not read room service permissions. Bot read access stays off until permissions load.",
        );
      }
    } finally {
      if (loadAbortRef.current === controller) {
        loadAbortRef.current = null;
        if (mountedRef.current && !controller.signal.aborted) {
          setLoading(false);
        }
      }
    }
  }, [handleAuthFailure, portfolioApi, servicesApi]);

  useEffect(() => {
    mountedRef.current = true;
    void loadAll();
    return () => {
      mountedRef.current = false;
      loadAbortRef.current?.abort();
      loadAbortRef.current = null;
      saveAbortRef.current?.abort();
      saveAbortRef.current = null;
      importAbortRef.current?.abort();
      importAbortRef.current = null;
      roomGrantAbortRef.current?.abort();
      roomGrantAbortRef.current = null;
    };
  }, [loadAll]);

  const savePositions = useCallback(
    async (request: PortfolioPositionsUpdateRequest): Promise<boolean> => {
      abortActiveLoad();
      saveAbortRef.current?.abort();
      const controller = new AbortController();
      saveAbortRef.current = controller;
      const fingerprint = JSON.stringify({
        expected_revision: request.expected_revision,
        base_currency: request.base_currency,
        single_name_cap_tenths_pct: request.single_name_cap_tenths_pct,
        target_mix: request.target_mix,
        positions: request.positions,
      });
      let idempotencyKey = request.idempotency_key;
      if (!idempotencyKey) {
        if (pendingSaveKeyRef.current?.fingerprint === fingerprint) {
          idempotencyKey = pendingSaveKeyRef.current.key;
        } else {
          idempotencyKey = makeIdempotencyKey("port-put");
          pendingSaveKeyRef.current = { fingerprint, key: idempotencyKey };
        }
      }
      setSaving(true);
      setError(null);
      setFieldErrors([]);
      setConflictMessage(null);
      setStatusMessage(null);
      try {
        const updated = await portfolioApi.updatePositions(
          {
            ...request,
            idempotency_key: idempotencyKey,
          },
          controller.signal,
        );
        if (!mountedRef.current || controller.signal.aborted || saveAbortRef.current !== controller) {
          return false;
        }
        pendingSaveKeyRef.current = null;
        setData(updated);
        setStatusMessage(`Saved portfolio revision ${updated.revision}.`);
        return true;
      } catch (cause) {
        if (!mountedRef.current || controller.signal.aborted || saveAbortRef.current !== controller) {
          return false;
        }
        if (cause instanceof PortfolioDeskApiError) {
          if (cause.status === 401 || cause.status === 403) {
            pendingSaveKeyRef.current = null;
            handleAuthFailure();
          } else if (cause.status === 409) {
            pendingSaveKeyRef.current = null;
            setConflictMessage(
              cause.code === "stale_revision"
                ? "Another update changed this portfolio. Refresh to load the latest revision before saving again."
                : cause.detail,
            );
          } else {
            if (cause.status >= 400 && cause.status < 500) {
              pendingSaveKeyRef.current = null;
            }
            setError(cause.detail);
            setFieldErrors(cause.fieldErrors);
          }
        } else {
          setError("Could not save portfolio changes. Check your entries and try again.");
        }
        return false;
      } finally {
        if (saveAbortRef.current === controller) {
          saveAbortRef.current = null;
          if (mountedRef.current) setSaving(false);
        }
      }
    },
    [abortActiveLoad, handleAuthFailure, portfolioApi],
  );

  const importCsv = useCallback(
    async (input: PortfolioCsvImportInput): Promise<boolean> => {
      abortActiveLoad();
      importAbortRef.current?.abort();
      const controller = new AbortController();
      importAbortRef.current = controller;
      const fingerprint = `${input.account_label}\0${input.as_of}\0${input.currency}\0${input.holdings_csv}`;
      let idempotencyKey = input.idempotency_key;
      if (!idempotencyKey) {
        if (pendingCsvKeyRef.current?.fingerprint === fingerprint) {
          idempotencyKey = pendingCsvKeyRef.current.key;
        } else {
          idempotencyKey = makeIdempotencyKey("port-csv");
          pendingCsvKeyRef.current = { fingerprint, key: idempotencyKey };
        }
      }

      setImporting(true);
      setError(null);
      setFieldErrors([]);
      setConflictMessage(null);
      setStatusMessage(null);
      setImportResult(null);
      try {
        const record = await portfolioApi.importCsv(
          {
            ...input,
            idempotency_key: idempotencyKey,
          },
          controller.signal,
        );
        if (!mountedRef.current || controller.signal.aborted || importAbortRef.current !== controller) {
          return false;
        }
        pendingCsvKeyRef.current = null;
        setImportResult(record);
        setStatusMessage(
          `Imported ${record.holding_count} holdings (${record.total_market_value_display}). Bot access remains off until you enable it for a room.`,
        );
        await loadAll();
        return mountedRef.current && !controller.signal.aborted;
      } catch (cause) {
        if (!mountedRef.current || controller.signal.aborted || importAbortRef.current !== controller) {
          return false;
        }
        if (cause instanceof PortfolioDeskApiError) {
          if (cause.status === 401 || cause.status === 403) {
            pendingCsvKeyRef.current = null;
            handleAuthFailure();
          } else if (cause.status === 409) {
            pendingCsvKeyRef.current = null;
            setConflictMessage(cause.detail);
          } else {
            if (cause.status >= 400 && cause.status < 500) {
              pendingCsvKeyRef.current = null;
            }
            setError(cause.detail);
            setFieldErrors(cause.fieldErrors);
          }
        } else {
          setError("Could not import the CSV file. Check the rows and try again.");
        }
        return false;
      } finally {
        if (importAbortRef.current === controller) {
          importAbortRef.current = null;
          if (mountedRef.current) setImporting(false);
        }
      }
    },
    [abortActiveLoad, handleAuthFailure, loadAll, portfolioApi],
  );

  const setRoomBotRead = useCallback(
    async (allowed: boolean): Promise<boolean> => {
      if (!roomId || !portfolioBinding) return false;
      abortActiveLoad();
      roomGrantAbortRef.current?.abort();
      const controller = new AbortController();
      roomGrantAbortRef.current = controller;
      setTogglingRoomGrant(true);
      setError(null);
      setFieldErrors([]);
      setConflictMessage(null);
      setStatusMessage(null);
      const currentRooms = new Set(portfolioBinding.permitted_room_ids);
      if (allowed) {
        currentRooms.add(roomId);
      } else {
        currentRooms.delete(roomId);
      }
      const nextRooms = Array.from(currentRooms).sort();
      const fingerprint = `${portfolioBinding.binding_id}\0${portfolioBinding.revision}\0${nextRooms.join(",")}`;
      let idempotencyKey: string;
      if (pendingGrantKeyRef.current?.fingerprint === fingerprint) {
        idempotencyKey = pendingGrantKeyRef.current.key;
      } else {
        idempotencyKey = makeIdempotencyKey("port-grant");
        pendingGrantKeyRef.current = { fingerprint, key: idempotencyKey };
      }
      try {
        const updated = await servicesApi.updateService(
          portfolioBinding.binding_id,
          {
            expected_revision: portfolioBinding.revision,
            permitted_room_ids: nextRooms,
            idempotency_key: idempotencyKey,
          },
          controller.signal,
        );
        if (!mountedRef.current || controller.signal.aborted || roomGrantAbortRef.current !== controller) {
          return false;
        }
        pendingGrantKeyRef.current = null;
        setPortfolioBinding(updated);
        setStatusMessage(
          allowed
            ? "Bots in this room can read portfolio positions. Posting holdings to a shared room still requires disclosure approval."
            : "Bot portfolio access is off for this room.",
        );
        return true;
      } catch (cause) {
        if (!mountedRef.current || controller.signal.aborted || roomGrantAbortRef.current !== controller) {
          return false;
        }
        if (cause instanceof ApiResponseError && (cause.status === 401 || cause.status === 403)) {
          pendingGrantKeyRef.current = null;
          handleAuthFailure();
        } else if (cause instanceof ApiResponseError && cause.status === 409) {
          pendingGrantKeyRef.current = null;
          setConflictMessage(
            "Room service permissions changed in another tab. Refresh before toggling again.",
          );
        } else {
          if (cause instanceof ApiResponseError && cause.status >= 400 && cause.status < 500) {
            pendingGrantKeyRef.current = null;
          }
          setError("Could not update room portfolio access. Refresh and try again.");
          setFieldErrors([]);
        }
        return false;
      } finally {
        if (roomGrantAbortRef.current === controller) {
          roomGrantAbortRef.current = null;
          if (mountedRef.current) setTogglingRoomGrant(false);
        }
      }
    },
    [abortActiveLoad, handleAuthFailure, portfolioBinding, roomId, servicesApi],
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
    reportValidationError,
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
  readonly refreshBtnRef: { readonly current: HTMLButtonElement | null };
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
  readonly fileReadError: string | null;
  readonly reportFileReadError: (message: string) => void;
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

export function usePortfolioCapsDialog(roomId: string | null): PortfolioCapsDialogControls {
  const desk = usePortfolioDesk(roomId);
  const refreshBtnRef = useRef<HTMLButtonElement | null>(null);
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
  const [fileReadError, setFileReadError] = useState<string | null>(null);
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

  useEffect(() => {
    if (desk.conflictMessage) {
      refreshBtnRef.current?.focus();
    }
  }, [desk.conflictMessage]);

  const submitSave = useCallback(async () => {
    if (!desk.data) return;
    const errors: ProblemFieldError[] = [];

    const parsedCap = parseNonNegativeSafeInt(capTenths);
    if (parsedCap === null) {
      errors.push({
        field: "single_name_cap_tenths_pct",
        code: "invalid_number",
        message: "Enter a whole number for the single-name cap.",
      });
    }
    const parsedEquity = parseFiniteNonNegative(equityPct);
    if (parsedEquity === null) {
      errors.push({
        field: "target_mix.equity_pct",
        code: "invalid_number",
        message: "Enter a non-negative target equity percentage.",
      });
    }
    const parsedFixedIncome = parseFiniteNonNegative(fixedIncomePct);
    if (parsedFixedIncome === null) {
      errors.push({
        field: "target_mix.fixed_income_pct",
        code: "invalid_number",
        message: "Enter a non-negative target fixed-income percentage.",
      });
    }
    const parsedCash = parseFiniteNonNegative(cashPct);
    if (parsedCash === null) {
      errors.push({
        field: "target_mix.cash_pct",
        code: "invalid_number",
        message: "Enter a non-negative target cash percentage.",
      });
    }

    const mappedPositions: PortfolioPositionsUpdateRequest["positions"] = [];
    for (let i = 0; i < positions.length; i++) {
      const row = positions[i]!;
      const shares = parseFiniteNonNegative(row.shares);
      if (shares === null) {
        errors.push({
          field: `positions[${i}].shares`,
          code: "invalid_number",
          message: "Enter a non-negative share count.",
        });
      }
      const lastPriceCents = parseNonNegativeSafeInt(row.last_price_cents);
      if (lastPriceCents === null) {
        errors.push({
          field: `positions[${i}].last_price_cents`,
          code: "invalid_number",
          message: "Enter a whole-number price in cents.",
        });
      }
      let costBasisCents: number | null = null;
      if (row.cost_basis_cents.trim() !== "") {
        const parsedCost = parseNonNegativeSafeInt(row.cost_basis_cents);
        if (parsedCost === null) {
          errors.push({
            field: `positions[${i}].cost_basis_cents`,
            code: "invalid_number",
            message: "Enter a whole-number cost basis in cents, or leave blank.",
          });
        } else {
          costBasisCents = parsedCost;
        }
      }
      if (shares !== null && lastPriceCents !== null) {
        mappedPositions.push({
          symbol: row.symbol.trim().toUpperCase(),
          name: row.name.trim(),
          asset_class: row.asset_class,
          shares,
          last_price_cents: lastPriceCents,
          cost_basis_cents: costBasisCents,
          sector: row.sector.trim() === "" ? null : row.sector.trim(),
        });
      }
    }

    if (
      errors.length > 0 ||
      parsedCap === null ||
      parsedEquity === null ||
      parsedFixedIncome === null ||
      parsedCash === null
    ) {
      desk.reportValidationError("Fix the invalid numeric fields before saving.", errors);
      return;
    }

    const ok = await desk.savePositions({
      expected_revision: desk.data.revision,
      base_currency: baseCurrency.trim().toUpperCase(),
      single_name_cap_tenths_pct: parsedCap,
      target_mix: {
        equity_pct: parsedEquity,
        fixed_income_pct: parsedFixedIncome,
        cash_pct: parsedCash,
      },
      positions: mappedPositions,
    });
    if (ok) {
      setSyncedRevision(null);
    }
  }, [baseCurrency, capTenths, cashPct, desk, equityPct, fixedIncomePct, positions]);

  const submitImport = useCallback(async () => {
    setFileReadError(null);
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
    setFileReadError(null);
    setCsvText(content);
  }, []);

  const reportFileReadError = useCallback((message: string) => {
    setFileReadError(message);
  }, []);

  const refresh = useCallback(() => {
    setSyncedRevision(null);
    void desk.reload();
  }, [desk]);

  return {
    desk,
    refreshBtnRef,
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
    fileReadError,
    reportFileReadError,
    dragActive,
    setDragActive,
    applyCsvContent,
    submitImport,
    submitSave,
    refresh,
  };
}
