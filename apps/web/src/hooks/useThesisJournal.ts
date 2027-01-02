import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { createAccountApi } from "../api/accounts";
import { ApiPayloadError, ApiProblemError } from "../api/client";
import {
  ThesesApiError,
  createThesesClient,
  type ThesesApiClient,
  type ThesisEntry,
  type ThesisEntryListResponse,
  type ThesisStance,
} from "../api/theses";
import type {
  ThesisJournalPanelData,
  ThesisJournalPanelProps,
  ThesisPanelCreateDraft,
  ThesisPanelEditDraft,
  ThesisPanelEntry,
  ThesisPanelFilterStance,
  ThesisPanelPersistedReviewStatus,
} from "../components/ThesisJournalPanel";
import { useAccountApi } from "./useNativeSession";

const launcherAccountApi = createAccountApi();

export interface UseThesisJournalOptions {
  readonly roomId: string | null;
  readonly enabled?: boolean;
  readonly canMutate?: boolean;
  readonly readOnlyReason?: string | null;
  readonly ticker?: string;
  readonly client?: ThesesApiClient;
}

export interface ThesisJournalController {
  readonly data: ThesisJournalPanelData | null;
  readonly loading: boolean;
  readonly error: string | null;
  readonly dueCount: number;
  readonly selectedStance: ThesisPanelFilterStance;
  readonly dueOnly: boolean;
  readonly setSelectedStance: (stance: ThesisPanelFilterStance) => void;
  readonly setDueOnly: (dueOnly: boolean) => void;
  readonly setActive: (active: boolean) => void;
  readonly refresh: () => void;
  readonly panelProps: ThesisJournalPanelProps | null;
}

interface ScopedThesisState {
  readonly roomId: string;
  readonly queryKey: string;
  readonly data: ThesisJournalPanelData | null;
  readonly loading: boolean;
  readonly error: string | null;
}

const DEFAULT_CREATE_DRAFT: ThesisPanelCreateDraft = {
  ticker: "",
  topic: "",
  stance: "watch",
  thesis_summary: "",
  invalidation_trigger: "",
  target_review_date: "",
};

function makeQueryKey(
  roomId: string | null,
  stance: ThesisPanelFilterStance,
  dueOnly: boolean,
  ticker: string | undefined,
): string {
  const normalizedTicker = ticker?.trim().toUpperCase() ?? "";
  return `${roomId ?? ""}::${stance}::${dueOnly ? "due" : "all"}::${normalizedTicker}`;
}

function toPanelEntry(entry: ThesisEntry): ThesisPanelEntry {
  return {
    thesis_id: entry.thesis_id,
    room_id: entry.room_id,
    author_principal_id: entry.author_principal_id,
    ticker: entry.ticker,
    topic: entry.topic,
    stance: entry.stance,
    stance_label: entry.stance_label,
    reference_price_cents: entry.reference_price_cents,
    reference_price_display: entry.reference_price_display,
    reference_price_currency: entry.reference_price_currency,
    reference_as_of: entry.reference_as_of,
    thesis_summary: entry.thesis_summary,
    invalidation_trigger: entry.invalidation_trigger,
    target_review_at: entry.target_review_at,
    review_status: entry.review_status,
    review_status_label: entry.review_status_label,
    reviewed_at: entry.reviewed_at ?? null,
    outcome_note: entry.outcome_note ?? null,
    linked_brief_id: entry.linked_brief_id,
    linked_artifact_id: entry.linked_artifact_id,
    revision: entry.revision,
    created_at: entry.created_at,
    updated_at: entry.updated_at,
  };
}

function toPanelData(response: ThesisEntryListResponse): ThesisJournalPanelData {
  return {
    room_id: response.room_id,
    items: response.items.map(toPanelEntry),
    total: response.total,
    due_count: response.due_count,
  };
}

function dateInputToUtcIso(raw: string): string | null {
  const trimmed = raw.trim();
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) {
    return `${trimmed}T14:00:00Z`;
  }
  if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/.test(trimmed)) {
    return trimmed;
  }
  return null;
}

function utcIsoToDateInput(iso: string): string {
  const match = /^(\d{4}-\d{2}-\d{2})/.exec(iso);
  return match ? match[1] : "";
}

function toPersistedReviewStatus(
  status: ThesisPanelEntry["review_status"],
): ThesisPanelPersistedReviewStatus {
  return status === "due" ? "upcoming" : status;
}

function describeThesisError(cause: unknown): string {
  if (cause instanceof ThesesApiError) {
    if (cause.status === 401 || cause.status === 403) {
      return "You do not have permission to modify thesis entries in this room.";
    }
    if (cause.status === 409 && cause.code === "stale_revision") {
      return "This thesis entry was updated elsewhere. Refresh and try again.";
    }
    return cause.detail;
  }
  if (cause instanceof ApiProblemError) {
    return cause.problem.detail || cause.message;
  }
  if (cause instanceof ApiPayloadError) {
    return "Received an unexpected thesis journal payload from the server.";
  }
  return "Thesis journal is currently unavailable. Try again later.";
}

export function useThesisJournal({
  roomId,
  enabled = true,
  canMutate = true,
  readOnlyReason = null,
  ticker,
  client: providedClient,
}: UseThesisJournalOptions): ThesisJournalController {
  const accountApi = useAccountApi() ?? launcherAccountApi;
  const client = useMemo(
    () => providedClient ?? createThesesClient(accountApi.request),
    [providedClient, accountApi.request],
  );

  const [selectedStance, setSelectedStanceState] = useState<ThesisPanelFilterStance>("all");
  const [dueOnly, setDueOnlyState] = useState(false);
  const [activeOverride, setActiveOverride] = useState<boolean | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);
  const [scopedState, setScopedState] = useState<ScopedThesisState | null>(null);

  const [createOpen, setCreateOpen] = useState(false);
  const [createDraft, setCreateDraft] = useState<ThesisPanelCreateDraft>(DEFAULT_CREATE_DRAFT);
  const [editDraft, setEditDraft] = useState<ThesisPanelEditDraft | null>(null);
  const [pendingDeleteId, setPendingDeleteId] = useState<string | null>(null);
  const [mutating, setMutating] = useState(false);
  const [mutationError, setMutationError] = useState<string | null>(null);

  const isEnabled = activeOverride ?? enabled;
  const activeQueryKey = makeQueryKey(roomId, selectedStance, dueOnly, ticker);

  const mountedRef = useRef(true);
  const abortRef = useRef<AbortController | null>(null);
  const mutationAbortRef = useRef<AbortController | null>(null);
  const requestSeqRef = useRef(0);
  const activeRoomRef = useRef<string | null>(roomId);
  activeRoomRef.current = roomId;

  const abortInFlight = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
  }, []);

  const abortMutation = useCallback(() => {
    mutationAbortRef.current?.abort();
    mutationAbortRef.current = null;
  }, []);

  // Reset filters, forms, and abort in-flight requests immediately on room switch.
  useEffect(() => {
    requestSeqRef.current += 1;
    abortInFlight();
    abortMutation();
    setSelectedStanceState("all");
    setDueOnlyState(false);
    setCreateOpen(false);
    setCreateDraft(DEFAULT_CREATE_DRAFT);
    setEditDraft(null);
    setPendingDeleteId(null);
    setMutating(false);
    setMutationError(null);
  }, [abortInFlight, abortMutation, roomId]);

  // Clear mutation forms if write permission is revoked (e.g. viewer role).
  useEffect(() => {
    if (!canMutate) {
      setCreateOpen(false);
      setEditDraft(null);
      setPendingDeleteId(null);
    }
  }, [canMutate]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortInFlight();
      abortMutation();
    };
  }, [abortInFlight, abortMutation]);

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

    const stanceParam: ThesisStance | undefined =
      selectedStance === "all" ? undefined : selectedStance;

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
          ticker,
          stance: stanceParam,
          dueOnly,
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
          error: describeThesisError(cause),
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
    dueOnly,
    isEnabled,
    reloadNonce,
    roomId,
    selectedStance,
    ticker,
  ]);

  const setSelectedStance = useCallback((stance: ThesisPanelFilterStance) => {
    setSelectedStanceState(stance);
  }, []);

  const setDueOnly = useCallback((next: boolean) => {
    setDueOnlyState(next);
  }, []);

  const setActive = useCallback((active: boolean) => {
    setActiveOverride((prev) => (prev === active ? prev : active));
  }, []);

  const refresh = useCallback(() => {
    setReloadNonce((n) => n + 1);
  }, []);

  const handleOpenCreate = useCallback(() => {
    if (!canMutate) {
      return;
    }
    setMutationError(null);
    setEditDraft(null);
    setPendingDeleteId(null);
    setCreateOpen(true);
  }, [canMutate]);

  const handleCancelCreate = useCallback(() => {
    setCreateOpen(false);
    setCreateDraft(DEFAULT_CREATE_DRAFT);
    setMutationError(null);
  }, []);

  const handleChangeCreateDraft = useCallback((patch: Partial<ThesisPanelCreateDraft>) => {
    setCreateDraft((prev) => ({ ...prev, ...patch }));
  }, []);

  const handleSubmitCreate = useCallback(() => {
    if (!roomId || !canMutate || mutating) {
      return;
    }
    const targetReviewAt = dateInputToUtcIso(createDraft.target_review_date);
    if (!targetReviewAt) {
      setMutationError("Choose a valid target review date.");
      return;
    }
    const normalizedTicker = createDraft.ticker.trim().toUpperCase();
    const targetRoom = roomId;
    abortMutation();
    const controller = new AbortController();
    mutationAbortRef.current = controller;
    setMutating(true);
    setMutationError(null);

    void client
      .create(
        targetRoom,
        {
          ticker: normalizedTicker.length > 0 ? normalizedTicker : null,
          topic: createDraft.topic.trim(),
          stance: createDraft.stance,
          thesis_summary: createDraft.thesis_summary.trim(),
          invalidation_trigger: createDraft.invalidation_trigger.trim(),
          target_review_at: targetReviewAt,
        },
        controller.signal,
      )
      .then(() => {
        if (!mountedRef.current || controller.signal.aborted || activeRoomRef.current !== targetRoom) {
          return;
        }
        setCreateOpen(false);
        setCreateDraft(DEFAULT_CREATE_DRAFT);
        setReloadNonce((n) => n + 1);
      })
      .catch((cause) => {
        if (!mountedRef.current || controller.signal.aborted || activeRoomRef.current !== targetRoom) {
          return;
        }
        setMutationError(describeThesisError(cause));
      })
      .finally(() => {
        if (mutationAbortRef.current === controller) {
          mutationAbortRef.current = null;
        }
        if (mountedRef.current) {
          setMutating(false);
        }
      });
  }, [abortMutation, canMutate, client, createDraft, mutating, roomId]);

  const handleStartEdit = useCallback(
    (entry: ThesisPanelEntry) => {
      if (!canMutate) {
        return;
      }
      setMutationError(null);
      setCreateOpen(false);
      setPendingDeleteId(null);
      setEditDraft({
        thesis_id: entry.thesis_id,
        expected_revision: entry.revision,
        topic: entry.topic,
        stance: entry.stance,
        thesis_summary: entry.thesis_summary,
        invalidation_trigger: entry.invalidation_trigger,
        target_review_date: utcIsoToDateInput(entry.target_review_at),
        review_status: toPersistedReviewStatus(entry.review_status),
        outcome_note: entry.outcome_note ?? "",
      });
    },
    [canMutate],
  );

  const handleCancelEdit = useCallback(() => {
    setEditDraft(null);
    setMutationError(null);
  }, []);

  const handleChangeEditDraft = useCallback((patch: Partial<ThesisPanelEditDraft>) => {
    setEditDraft((prev) => (prev ? { ...prev, ...patch } : prev));
  }, []);

  const handleSubmitEdit = useCallback(() => {
    if (!roomId || !canMutate || !editDraft || mutating) {
      return;
    }
    const targetReviewAt = dateInputToUtcIso(editDraft.target_review_date);
    if (!targetReviewAt) {
      setMutationError("Choose a valid target review date.");
      return;
    }
    const targetRoom = roomId;
    const outcomeTrimmed = editDraft.outcome_note.trim();
    abortMutation();
    const controller = new AbortController();
    mutationAbortRef.current = controller;
    setMutating(true);
    setMutationError(null);

    void client
      .update(
        targetRoom,
        editDraft.thesis_id,
        {
          expected_revision: editDraft.expected_revision,
          topic: editDraft.topic.trim(),
          stance: editDraft.stance,
          thesis_summary: editDraft.thesis_summary.trim(),
          invalidation_trigger: editDraft.invalidation_trigger.trim(),
          target_review_at: targetReviewAt,
          review_status: editDraft.review_status,
          outcome_note: outcomeTrimmed.length > 0 ? outcomeTrimmed : null,
        },
        controller.signal,
      )
      .then(() => {
        if (!mountedRef.current || controller.signal.aborted || activeRoomRef.current !== targetRoom) {
          return;
        }
        setEditDraft(null);
        setReloadNonce((n) => n + 1);
      })
      .catch((cause) => {
        if (!mountedRef.current || controller.signal.aborted || activeRoomRef.current !== targetRoom) {
          return;
        }
        setMutationError(describeThesisError(cause));
      })
      .finally(() => {
        if (mutationAbortRef.current === controller) {
          mutationAbortRef.current = null;
        }
        if (mountedRef.current) {
          setMutating(false);
        }
      });
  }, [abortMutation, canMutate, client, editDraft, mutating, roomId]);

  const handleMarkReviewed = useCallback(
    (entry: ThesisPanelEntry) => {
      if (!roomId || !canMutate || mutating) {
        return;
      }
      const targetRoom = roomId;
      abortMutation();
      const controller = new AbortController();
      mutationAbortRef.current = controller;
      setMutating(true);
      setMutationError(null);

      void client
        .update(
          targetRoom,
          entry.thesis_id,
          {
            expected_revision: entry.revision,
            review_status: "reviewed",
          },
          controller.signal,
        )
        .then(() => {
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            activeRoomRef.current !== targetRoom
          ) {
            return;
          }
          setReloadNonce((n) => n + 1);
        })
        .catch((cause) => {
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            activeRoomRef.current !== targetRoom
          ) {
            return;
          }
          setMutationError(describeThesisError(cause));
        })
        .finally(() => {
          if (mutationAbortRef.current === controller) {
            mutationAbortRef.current = null;
          }
          if (mountedRef.current) {
            setMutating(false);
          }
        });
    },
    [abortMutation, canMutate, client, mutating, roomId],
  );

  const handleRequestDelete = useCallback(
    (thesisId: string | null) => {
      if (!canMutate && thesisId !== null) {
        return;
      }
      setMutationError(null);
      setPendingDeleteId(thesisId);
    },
    [canMutate],
  );

  const handleConfirmDelete = useCallback(
    (thesisId: string) => {
      if (!roomId || !canMutate || mutating) {
        return;
      }
      const targetRoom = roomId;
      abortMutation();
      const controller = new AbortController();
      mutationAbortRef.current = controller;
      setMutating(true);
      setMutationError(null);

      void client
        .remove(targetRoom, thesisId, controller.signal)
        .then(() => {
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            activeRoomRef.current !== targetRoom
          ) {
            return;
          }
          setPendingDeleteId(null);
          setEditDraft((prev) => (prev?.thesis_id === thesisId ? null : prev));
          setReloadNonce((n) => n + 1);
        })
        .catch((cause) => {
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            activeRoomRef.current !== targetRoom
          ) {
            return;
          }
          setMutationError(describeThesisError(cause));
        })
        .finally(() => {
          if (mutationAbortRef.current === controller) {
            mutationAbortRef.current = null;
          }
          if (mountedRef.current) {
            setMutating(false);
          }
        });
    },
    [abortMutation, canMutate, client, mutating, roomId],
  );

  // Derive synchronously from roomId + active query scope so prior-room data never flashes.
  const current = scopedState && scopedState.queryKey === activeQueryKey ? scopedState : null;
  const data = current?.data ?? null;
  const loading = current?.loading ?? false;
  const error = current?.error ?? null;
  const dueCount = data?.due_count ?? 0;

  const panelProps: ThesisJournalPanelProps | null = useMemo(
    () =>
      roomId
        ? {
            data,
            loading,
            error,
            canMutate,
            readOnlyReason,
            selectedStance,
            dueOnly,
            mutating,
            mutationError,
            createOpen,
            createDraft,
            editDraft,
            pendingDeleteId,
            onSelectStance: setSelectedStance,
            onToggleDueOnly: setDueOnly,
            onRefresh: refresh,
            onOpenCreate: handleOpenCreate,
            onCancelCreate: handleCancelCreate,
            onChangeCreateDraft: handleChangeCreateDraft,
            onSubmitCreate: handleSubmitCreate,
            onStartEdit: handleStartEdit,
            onCancelEdit: handleCancelEdit,
            onChangeEditDraft: handleChangeEditDraft,
            onSubmitEdit: handleSubmitEdit,
            onMarkReviewed: handleMarkReviewed,
            onRequestDelete: handleRequestDelete,
            onConfirmDelete: handleConfirmDelete,
          }
        : null,
    [
      canMutate,
      createDraft,
      createOpen,
      data,
      dueOnly,
      editDraft,
      error,
      handleCancelCreate,
      handleCancelEdit,
      handleChangeCreateDraft,
      handleChangeEditDraft,
      handleConfirmDelete,
      handleMarkReviewed,
      handleOpenCreate,
      handleRequestDelete,
      handleStartEdit,
      handleSubmitCreate,
      handleSubmitEdit,
      loading,
      mutating,
      mutationError,
      pendingDeleteId,
      readOnlyReason,
      refresh,
      roomId,
      selectedStance,
      setDueOnly,
      setSelectedStance,
    ],
  );

  return {
    data,
    loading,
    error,
    dueCount,
    selectedStance,
    dueOnly,
    setSelectedStance,
    setDueOnly,
    setActive,
    refresh,
    panelProps,
  };
}
