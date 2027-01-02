import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { createAccountApi } from "../api/accounts";
import { ApiPayloadError, ApiProblemError } from "../api/client";
import {
  CompiledBriefsApiError,
  createCompiledBriefsClient,
  type CompiledBrief,
  type CompiledBriefCompileRequest,
  type CompiledBriefsApiClient,
} from "../api/compiledBriefs";
import type {
  CompiledBriefViewArtifact,
  CompiledBriefViewProps,
} from "../components/CompiledBriefView";
import { useAccountApi } from "./useNativeSession";

const launcherAccountApi = createAccountApi();

export interface UseCompiledBriefOptions {
  readonly roomId: string | null;
  readonly canCompile?: boolean;
  readonly enabled?: boolean;
  readonly client?: CompiledBriefsApiClient;
  readonly onPrint?: () => void;
  readonly onClose?: () => void;
}

export interface CompiledBriefController {
  readonly open: boolean;
  readonly briefs: readonly CompiledBriefViewArtifact[];
  readonly selectedBriefId: string | null;
  readonly loading: boolean;
  readonly compiling: boolean;
  readonly downloading: boolean;
  readonly error: string | null;
  readonly openView: () => void;
  readonly closeView: () => void;
  readonly setActive: (active: boolean) => void;
  readonly refresh: () => void;
  readonly selectBrief: (briefId: string) => void;
  readonly compileBrief: (request?: CompiledBriefCompileRequest) => Promise<void>;
  readonly downloadMarkdown: (brief: CompiledBriefViewArtifact) => Promise<void>;
  readonly printBrief: () => void;
  readonly viewProps: CompiledBriefViewProps;
}

function toViewArtifact(brief: CompiledBrief): CompiledBriefViewArtifact {
  return {
    brief_id: brief.brief_id,
    room_id: brief.room_id,
    version: brief.version,
    supersedes_brief_id: brief.supersedes_brief_id,
    title: brief.title,
    subject_tickers: brief.subject_tickers,
    compiled_by_principal_id: brief.compiled_by_principal_id,
    room_visibility: brief.room_visibility,
    redaction_mode: brief.redaction_mode,
    verdict: brief.verdict,
    stance_label: brief.stance_label,
    bull_case: brief.bull_case,
    dissent_bear_case: brief.dissent_bear_case,
    key_numbers: brief.key_numbers.map((row) => ({
      metric: row.metric,
      value_display: row.value_display,
      as_of: row.as_of ?? null,
      source_label: row.source_label,
      citation_id: row.citation_id ?? null,
    })),
    cited_sources: brief.cited_sources.map((src) => ({
      citation_id: src.citation_id,
      title: src.title,
      source_label: src.source_label,
      provider_id: src.provider_id ?? null,
      locator: src.locator ?? null,
      source_url: src.source_url ?? null,
      license_class: src.license_class,
      redistribution_allowed: src.redistribution_allowed,
      observed_at: src.observed_at ?? null,
    })),
    open_risks: brief.open_risks,
    disclaimers: brief.disclaimers,
    source_watermark_seq: brief.source_watermark_seq,
    markdown_url: brief.markdown_url,
    compiled_at: brief.compiled_at,
  };
}

function describeBriefError(cause: unknown): string {
  if (cause instanceof CompiledBriefsApiError) {
    if (cause.status === 401 || cause.status === 403) {
      return "You do not have permission for this compiled brief action.";
    }
    return cause.detail;
  }
  if (cause instanceof ApiProblemError) {
    return cause.problem.detail || cause.message;
  }
  if (cause instanceof ApiPayloadError) {
    return "Received an unexpected compiled brief payload from the server.";
  }
  return "Compiled briefs are currently unavailable. Try again later.";
}

function triggerOfflineMarkdownSave(filename: string, markdown: string): void {
  if (typeof document === "undefined" || typeof URL === "undefined") {
    return;
  }
  const blob = new Blob([markdown], { type: "text/markdown;charset=utf-8" });
  const objectUrl = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = objectUrl;
  link.download = filename;
  link.rel = "noopener";
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => {
    URL.revokeObjectURL(objectUrl);
  }, 1000);
}

export function useCompiledBrief({
  roomId,
  canCompile = true,
  enabled = false,
  client: providedClient,
  onPrint: providedOnPrint,
  onClose: providedOnClose,
}: UseCompiledBriefOptions): CompiledBriefController {
  const accountApi = useAccountApi() ?? launcherAccountApi;
  const client = useMemo(
    () => providedClient ?? createCompiledBriefsClient(accountApi.request),
    [providedClient, accountApi.request],
  );

  const [open, setOpen] = useState(enabled);
  const isActive = enabled || open;
  const [briefs, setBriefs] = useState<readonly CompiledBriefViewArtifact[]>([]);
  const [selectedBriefId, setSelectedBriefId] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [compiling, setCompiling] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refreshTick, setRefreshTick] = useState(0);
  const mountedRef = useRef(true);
  const activeRoomIdRef = useRef<string | null>(roomId);
  const compileSeqRef = useRef(0);
  const downloadSeqRef = useRef(0);
  const compileAbortRef = useRef<AbortController | null>(null);
  const downloadAbortRef = useRef<AbortController | null>(null);
  activeRoomIdRef.current = roomId;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      compileAbortRef.current?.abort();
      downloadAbortRef.current?.abort();
    };
  }, []);

  // Reset room-scoped state and cancel in-flight mutations when switching rooms.
  useEffect(() => {
    compileAbortRef.current?.abort();
    compileAbortRef.current = null;
    downloadAbortRef.current?.abort();
    downloadAbortRef.current = null;
    compileSeqRef.current += 1;
    downloadSeqRef.current += 1;
    setBriefs([]);
    setSelectedBriefId(null);
    setCompiling(false);
    setDownloading(false);
    setError(null);
  }, [roomId]);

  useEffect(() => {
    if (!isActive || !roomId) {
      return;
    }
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    void client
      .list(roomId, controller.signal)
      .then((res) => {
        if (!mountedRef.current || controller.signal.aborted) {
          return;
        }
        const mapped = res.items.map(toViewArtifact);
        setBriefs(mapped);
        setSelectedBriefId((current) => {
          if (current && mapped.some((b) => b.brief_id === current)) {
            return current;
          }
          return mapped[0]?.brief_id ?? null;
        });
      })
      .catch((cause: unknown) => {
        if (!mountedRef.current || controller.signal.aborted) {
          return;
        }
        setError(describeBriefError(cause));
      })
      .finally(() => {
        if (mountedRef.current && !controller.signal.aborted) {
          setLoading(false);
        }
      });

    return () => {
      controller.abort();
    };
  }, [client, isActive, roomId, refreshTick]);

  const openView = useCallback(() => {
    setOpen(true);
  }, []);

  const closeView = useCallback(() => {
    setOpen(false);
    providedOnClose?.();
  }, [providedOnClose]);

  const setActive = useCallback((active: boolean) => {
    setOpen(active);
  }, []);

  const refresh = useCallback(() => {
    setRefreshTick((n) => n + 1);
  }, []);

  const selectBrief = useCallback((briefId: string) => {
    setSelectedBriefId(briefId);
  }, []);

  const compileBrief = useCallback(
    async (request: CompiledBriefCompileRequest = {}) => {
      if (!roomId || !canCompile) {
        return;
      }
      const requestRoomId = roomId;
      compileAbortRef.current?.abort();
      const controller = new AbortController();
      compileAbortRef.current = controller;
      const requestSeq = ++compileSeqRef.current;

      setCompiling(true);
      setError(null);
      try {
        const created = await client.compile(requestRoomId, request, controller.signal);
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          activeRoomIdRef.current !== requestRoomId ||
          compileSeqRef.current !== requestSeq
        ) {
          return;
        }
        const artifact = toViewArtifact(created);
        setBriefs((prev) => [
          artifact,
          ...prev.filter((item) => item.brief_id !== artifact.brief_id),
        ]);
        setSelectedBriefId(artifact.brief_id);
      } catch (cause: unknown) {
        if (
          mountedRef.current &&
          !controller.signal.aborted &&
          activeRoomIdRef.current === requestRoomId &&
          compileSeqRef.current === requestSeq
        ) {
          setError(describeBriefError(cause));
        }
      } finally {
        if (
          mountedRef.current &&
          activeRoomIdRef.current === requestRoomId &&
          compileSeqRef.current === requestSeq
        ) {
          setCompiling(false);
        }
      }
    },
    [canCompile, client, roomId],
  );

  const downloadMarkdown = useCallback(
    async (brief: CompiledBriefViewArtifact) => {
      if (!roomId) {
        return;
      }
      const requestRoomId = roomId;
      downloadAbortRef.current?.abort();
      const controller = new AbortController();
      downloadAbortRef.current = controller;
      const requestSeq = ++downloadSeqRef.current;

      setDownloading(true);
      setError(null);
      try {
        const result = await client.downloadMarkdown(
          requestRoomId,
          brief.brief_id,
          controller.signal,
        );
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          activeRoomIdRef.current !== requestRoomId ||
          downloadSeqRef.current !== requestSeq
        ) {
          return;
        }
        triggerOfflineMarkdownSave(result.filename, result.markdown);
      } catch (cause: unknown) {
        if (
          mountedRef.current &&
          !controller.signal.aborted &&
          activeRoomIdRef.current === requestRoomId &&
          downloadSeqRef.current === requestSeq
        ) {
          setError(describeBriefError(cause));
        }
      } finally {
        if (
          mountedRef.current &&
          activeRoomIdRef.current === requestRoomId &&
          downloadSeqRef.current === requestSeq
        ) {
          setDownloading(false);
        }
      }
    },
    [client, roomId],
  );

  const printBrief = useCallback(() => {
    if (providedOnPrint) {
      providedOnPrint();
      return;
    }
    if (typeof window !== "undefined" && typeof window.print === "function") {
      window.print();
    }
  }, [providedOnPrint]);

  const viewProps: CompiledBriefViewProps = useMemo(
    () => ({
      briefs,
      selectedBriefId,
      loading,
      compiling,
      downloading,
      canCompile,
      error,
      onSelectBrief: selectBrief,
      onCompile: () => {
        void compileBrief();
      },
      onDownloadMarkdown: (brief) => {
        void downloadMarkdown(brief);
      },
      onPrint: printBrief,
      onClose: closeView,
    }),
    [
      briefs,
      canCompile,
      closeView,
      compileBrief,
      compiling,
      downloadMarkdown,
      downloading,
      error,
      loading,
      printBrief,
      selectBrief,
      selectedBriefId,
    ],
  );

  return {
    open,
    briefs,
    selectedBriefId,
    loading,
    compiling,
    downloading,
    error,
    openView,
    closeView,
    setActive,
    refresh,
    selectBrief,
    compileBrief,
    downloadMarkdown,
    printBrief,
    viewProps,
  };
}
