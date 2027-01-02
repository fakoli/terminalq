import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  createChartSnapshotClient,
  type ChartSnapshotCard,
  type ChartSnapshotRequest,
} from "../api/chartSnapshot";
import { createAccountApi } from "../api/accounts";
import { ApiProblemError } from "../api/client";
import { useAccountApi } from "./useNativeSession";

const launcherAccountApi = createAccountApi();

export interface ChartSnapshotControls {
  readonly pinBusy: boolean;
  readonly pinError: string | null;
  readonly pinCard: ChartSnapshotCard | null;
  readonly pin: (request: Omit<ChartSnapshotRequest, "idempotency_key">) => void;
  readonly clearStatus: () => void;
}

function makeIdempotencyKey(): string {
  const bytes = new Uint8Array(8);
  if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
    crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i += 1) {
      bytes[i] = Math.floor(Math.random() * 256);
    }
  }
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return `snap-${hex}`;
}

export function useChartSnapshot(roomId: string | null): ChartSnapshotControls {
  const accountApi = useAccountApi() ?? launcherAccountApi;
  const client = useMemo(
    () => createChartSnapshotClient(accountApi.request),
    [accountApi.request],
  );
  const [pinBusy, setPinBusy] = useState(false);
  const [pinError, setPinError] = useState<string | null>(null);
  const [pinCard, setPinCard] = useState<ChartSnapshotCard | null>(null);
  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const pendingKeyRef = useRef<{ fingerprint: string; key: string } | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    setPinBusy(false);
    setPinError(null);
    setPinCard(null);
    pendingKeyRef.current = null;
  }, [roomId]);

  const pin = useCallback(
    (request: Omit<ChartSnapshotRequest, "idempotency_key">) => {
      if (!roomId || pinBusy) return;
      const fingerprint = `${roomId}:${JSON.stringify(request)}`;
      let idempotencyKey: string;
      if (pendingKeyRef.current && pendingKeyRef.current.fingerprint === fingerprint) {
        idempotencyKey = pendingKeyRef.current.key;
      } else {
        idempotencyKey = makeIdempotencyKey();
        pendingKeyRef.current = { fingerprint, key: idempotencyKey };
      }

      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      setPinBusy(true);
      setPinError(null);
      setPinCard(null);

      void (async () => {
        try {
          const card = await client.pin(
            roomId,
            { ...request, idempotency_key: idempotencyKey },
            controller.signal,
          );
          if (!mountedRef.current || controller.signal.aborted) return;
          pendingKeyRef.current = null;
          setPinCard(card);
        } catch (err) {
          if (!mountedRef.current || controller.signal.aborted) return;
          const message =
            err instanceof ApiProblemError
              ? err.problem.detail || err.message
              : err instanceof Error
                ? err.message
                : "Could not pin snapshot to room.";
          setPinError(message);
        } finally {
          if (mountedRef.current && abortRef.current === controller) {
            setPinBusy(false);
          }
        }
      })();
    },
    [client, pinBusy, roomId],
  );

  const clearStatus = useCallback(() => {
    setPinError(null);
    setPinCard(null);
  }, []);

  return { pinBusy, pinError, pinCard, pin, clearStatus };
}
