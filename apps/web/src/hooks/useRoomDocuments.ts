import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import type { ChangeEvent } from "react";

import {
  DOCUMENT_ACCEPT_ATTR,
  MAX_DOCUMENT_BYTES,
  RoomDocumentApiError,
  createRoomDocumentsClient,
  inferDocumentMimeType,
  type DocumentExcerptListResponse,
  type DocumentRecord,
  type DocumentScope,
  type RoomDocumentsApiClient,
} from "../api/roomDocuments";

export type UploadOutcome =
  | { readonly ok: true; readonly document: DocumentRecord }
  | { readonly ok: false; readonly error: string };

export interface UseRoomDocumentsOptions {
  readonly roomId: string | null;
  /** Fetch the document list automatically only when enabled (e.g., sheet opened). */
  readonly enabled: boolean;
  readonly client?: RoomDocumentsApiClient;
}

export interface RoomDocumentsState {
  readonly items: readonly DocumentRecord[];
  readonly vaultUsedBytes: number | null;
  readonly vaultCapBytes: number | null;
  readonly loading: boolean;
  readonly uploading: boolean;
  readonly uploadProgress: number | null;
  readonly deletingIds: ReadonlySet<string>;
  readonly error: string | null;
  readonly clearError: () => void;
  readonly refresh: () => Promise<void>;
  readonly uploadDocument: (
    file: File,
    scope: DocumentScope,
    idempotencyKey?: string,
  ) => Promise<UploadOutcome>;
  readonly deleteDocument: (documentId: string) => Promise<boolean>;
  readonly fetchExcerpts: (
    documentId: string,
    options?: { readonly pageOrRow?: number; readonly q?: string },
  ) => Promise<DocumentExcerptListResponse>;
}

function bytesToBase64(bytes: Uint8Array): string {
  const CHUNK = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += CHUNK) {
    const slice = bytes.subarray(i, Math.min(i + CHUNK, bytes.length));
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

/** Encode a browser File to standard Base64 while emitting progress percentages. */
export async function encodeFileToBase64(
  file: File,
  onProgress?: (percent: number) => void,
): Promise<string> {
  if (typeof FileReader !== "undefined") {
    return new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onprogress = (event) => {
        if (event.lengthComputable && event.total > 0) {
          onProgress?.(Math.min(80, Math.round((event.loaded / event.total) * 80)));
        }
      };
      reader.onerror = () => {
        reject(new Error("Unable to read the selected file."));
      };
      reader.onload = () => {
        const result = reader.result;
        if (typeof result !== "string") {
          reject(new Error("Unable to encode the selected file."));
          return;
        }
        const comma = result.indexOf(",");
        const base64 = comma >= 0 ? result.slice(comma + 1) : result;
        onProgress?.(85);
        resolve(base64);
      };
      reader.readAsDataURL(file);
    });
  }
  const buffer = await file.arrayBuffer();
  onProgress?.(85);
  return bytesToBase64(new Uint8Array(buffer));
}

function createUploadIdempotencyKey(): string {
  const randomBytes = new Uint8Array(12);
  if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
    crypto.getRandomValues(randomBytes);
  } else {
    for (let i = 0; i < randomBytes.length; i += 1) {
      randomBytes[i] = Math.floor(Math.random() * 256);
    }
  }
  let hex = "";
  for (const byte of randomBytes) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return `docup_${hex}`;
}

function extractErrorMessage(err: unknown): string {
  if (err instanceof RoomDocumentApiError) {
    return err.detail;
  }
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message;
  }
  return "Document request failed.";
}

export function useRoomDocuments({
  roomId,
  enabled,
  client: providedClient,
}: UseRoomDocumentsOptions): RoomDocumentsState {
  const client = useMemo(
    () => providedClient ?? createRoomDocumentsClient(),
    [providedClient],
  );
  const [items, setItems] = useState<readonly DocumentRecord[]>([]);
  const [vaultUsedBytes, setVaultUsedBytes] = useState<number | null>(null);
  const [vaultCapBytes, setVaultCapBytes] = useState<number | null>(null);
  const [loading, setLoading] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [uploadProgress, setUploadProgress] = useState<number | null>(null);
  const [deletingIds, setDeletingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [error, setError] = useState<string | null>(null);
  const roomRef = useRef<string | null>(roomId);
  roomRef.current = roomId;
  const mutationEpochRef = useRef(0);
  const activeListTokenRef = useRef(0);
  const activeUploadTokenRef = useRef(0);

  useEffect(() => {
    mutationEpochRef.current += 1;
    activeListTokenRef.current += 1;
    activeUploadTokenRef.current += 1;
    setItems([]);
    setVaultUsedBytes(null);
    setVaultCapBytes(null);
    setLoading(false);
    setUploading(false);
    setError(null);
    setUploadProgress(null);
    setDeletingIds(new Set());
  }, [roomId]);

  const refresh = useCallback(async () => {
    if (!roomId) return;
    const requestedRoom = roomId;
    const epochBefore = mutationEpochRef.current;
    const listToken = activeListTokenRef.current + 1;
    activeListTokenRef.current = listToken;
    setLoading(true);
    setError(null);
    try {
      const response = await client.list(requestedRoom);
      if (roomRef.current !== requestedRoom || mutationEpochRef.current !== epochBefore) return;
      setItems(response.items);
      setVaultUsedBytes(response.vault_used_bytes);
      setVaultCapBytes(response.vault_cap_bytes);
    } catch (err) {
      if (roomRef.current !== requestedRoom || mutationEpochRef.current !== epochBefore) return;
      setError(extractErrorMessage(err));
    } finally {
      if (roomRef.current === requestedRoom && activeListTokenRef.current === listToken) {
        setLoading(false);
      }
    }
  }, [client, roomId]);

  useEffect(() => {
    if (!enabled || !roomId) {
      activeListTokenRef.current += 1;
      setLoading(false);
      return;
    }
    let cancelled = false;
    const controller = new AbortController();
    const epochBefore = mutationEpochRef.current;
    const listToken = activeListTokenRef.current + 1;
    activeListTokenRef.current = listToken;
    setLoading(true);
    setError(null);
    void client
      .list(roomId, controller.signal)
      .then((response) => {
        if (
          cancelled ||
          roomRef.current !== roomId ||
          mutationEpochRef.current !== epochBefore
        ) {
          return;
        }
        setItems(response.items);
        setVaultUsedBytes(response.vault_used_bytes);
        setVaultCapBytes(response.vault_cap_bytes);
      })
      .catch((err) => {
        if (
          cancelled ||
          controller.signal.aborted ||
          roomRef.current !== roomId ||
          mutationEpochRef.current !== epochBefore
        ) {
          return;
        }
        setError(extractErrorMessage(err));
      })
      .finally(() => {
        if (
          !cancelled &&
          roomRef.current === roomId &&
          activeListTokenRef.current === listToken
        ) {
          setLoading(false);
        }
      });
    return () => {
      cancelled = true;
      controller.abort();
      if (activeListTokenRef.current === listToken) {
        setLoading(false);
      }
    };
  }, [client, enabled, roomId]);

  const uploadDocument = useCallback(
    async (
      file: File,
      scope: DocumentScope,
      idempotencyKey?: string,
    ): Promise<UploadOutcome> => {
      if (!roomId) {
        const msg = "Select a room before uploading a document.";
        setError(msg);
        return { ok: false, error: msg };
      }
      const mimeType = inferDocumentMimeType(file);
      if (!mimeType) {
        const msg = "Unsupported file type. Upload a PDF, CSV, Markdown, or plain text file.";
        setError(msg);
        return { ok: false, error: msg };
      }
      if (file.size === 0) {
        const msg = "Document must not be empty.";
        setError(msg);
        return { ok: false, error: msg };
      }
      if (file.size > MAX_DOCUMENT_BYTES) {
        const msg = "Document exceeds maximum 25 MiB per-file limit.";
        setError(msg);
        return { ok: false, error: msg };
      }
      const requestedRoom = roomId;
      const uploadToken = activeUploadTokenRef.current + 1;
      activeUploadTokenRef.current = uploadToken;
      const stableKey = idempotencyKey ?? createUploadIdempotencyKey();
      setUploading(true);
      setUploadProgress(5);
      setError(null);
      try {
        const contentBase64 = await encodeFileToBase64(file, (pct) => {
          if (
            roomRef.current === requestedRoom &&
            activeUploadTokenRef.current === uploadToken
          ) {
            setUploadProgress(pct);
          }
        });
        if (
          roomRef.current !== requestedRoom ||
          activeUploadTokenRef.current !== uploadToken
        ) {
          return { ok: false, error: "Room changed before upload completed." };
        }
        setUploadProgress(90);
        const doc = await client.upload(requestedRoom, {
          filename: file.name,
          mime_type: mimeType,
          scope,
          content_base64: contentBase64,
          idempotency_key: stableKey,
        });
        if (
          roomRef.current !== requestedRoom ||
          activeUploadTokenRef.current !== uploadToken
        ) {
          return { ok: false, error: "Room changed before upload completed." };
        }
        mutationEpochRef.current += 1;
        const postUploadEpoch = mutationEpochRef.current;
        setUploadProgress(100);
        setItems((prev) => [doc, ...prev.filter((d) => d.document_id !== doc.document_id)]);
        // Refresh vault usage verbatim from the server only if no newer mutation occurs in flight.
        void client
          .list(requestedRoom)
          .then((listResp) => {
            if (
              roomRef.current !== requestedRoom ||
              mutationEpochRef.current !== postUploadEpoch
            ) {
              return;
            }
            setItems(listResp.items);
            setVaultUsedBytes(listResp.vault_used_bytes);
            setVaultCapBytes(listResp.vault_cap_bytes);
          })
          .catch(() => {
            // Keep newly uploaded item visible if background usage refresh fails.
          });
        return { ok: true, document: doc };
      } catch (err) {
        const msg = extractErrorMessage(err);
        if (
          roomRef.current === requestedRoom &&
          activeUploadTokenRef.current === uploadToken
        ) {
          setError(msg);
          setUploadProgress(null);
        }
        return { ok: false, error: msg };
      } finally {
        if (
          roomRef.current === requestedRoom &&
          activeUploadTokenRef.current === uploadToken
        ) {
          setUploading(false);
        }
      }
    },
    [client, roomId],
  );

  const deleteDocument = useCallback(
    async (documentId: string): Promise<boolean> => {
      if (!roomId) return false;
      const requestedRoom = roomId;
      setDeletingIds((prev) => {
        const next = new Set(prev);
        next.add(documentId);
        return next;
      });
      setError(null);
      try {
        const result = await client.remove(requestedRoom, documentId);
        if (roomRef.current !== requestedRoom) return false;
        mutationEpochRef.current += 1;
        setItems((prev) => prev.filter((item) => item.document_id !== documentId));
        setVaultUsedBytes(result.vault_used_bytes);
        return result.deleted;
      } catch (err) {
        if (roomRef.current === requestedRoom) {
          setError(extractErrorMessage(err));
        }
        return false;
      } finally {
        if (roomRef.current === requestedRoom) {
          setDeletingIds((prev) => {
            const next = new Set(prev);
            next.delete(documentId);
            return next;
          });
        }
      }
    },
    [client, roomId],
  );

  const fetchExcerpts = useCallback(
    async (
      documentId: string,
      options?: { readonly pageOrRow?: number; readonly q?: string },
    ) => {
      if (!roomId) {
        throw new RoomDocumentApiError(400, "Select a room before loading document excerpts.");
      }
      return client.excerpts(roomId, documentId, options);
    },
    [client, roomId],
  );

  const clearError = useCallback(() => {
    setError(null);
  }, []);

  return {
    items,
    vaultUsedBytes,
    vaultCapBytes,
    loading,
    uploading,
    uploadProgress,
    deletingIds,
    error,
    clearError,
    refresh,
    uploadDocument,
    deleteDocument,
    fetchExcerpts,
  };
}

export interface UseComposerDocumentsOptions {
  readonly roomId: string;
  readonly roomTitle: string;
  readonly isSharedRoom: boolean;
  readonly canAttachDocuments: boolean;
  readonly disabled: boolean;
  readonly isReadOnlyRoom: boolean;
  readonly client?: RoomDocumentsApiClient;
}

/** Orchestrates composer attachment sheet state, explicit scope gating, drag-drop, and focus. */
export function useComposerDocuments({
  roomId,
  roomTitle,
  isSharedRoom,
  canAttachDocuments,
  disabled,
  isReadOnlyRoom,
  client,
}: UseComposerDocumentsOptions) {
  const headingId = useId();
  const scopeGroupName = useId();
  const fileInputId = useId();
  const [open, setOpen] = useState(false);
  const [pendingFile, setPendingFile] = useState<File | null>(null);
  const [selectedScope, setSelectedScope] = useState<DocumentScope | null>(null);
  const [successNote, setSuccessNote] = useState<string | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);
  const [dragActive, setDragActive] = useState(false);
  const [formEl, setFormEl] = useState<HTMLElement | null>(null);
  const dragDepthRef = useRef(0);
  const attachButtonRef = useRef<HTMLButtonElement | null>(null);
  const closeButtonRef = useRef<HTMLButtonElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const pendingIdempotencyKeyRef = useRef<string | null>(null);

  const docsEnabled = canAttachDocuments && !disabled;
  const documentsState = useRoomDocuments({
    roomId,
    enabled: open && docsEnabled,
    client,
  });
  const { clearError, uploadDocument, deleteDocument } = documentsState;

  const selectedScopeRef = useRef<DocumentScope | null>(null);
  selectedScopeRef.current = selectedScope;

  useEffect(() => {
    pendingIdempotencyKeyRef.current = null;
    setSelectedScope(null);
    setPendingFile(null);
    setLocalError(null);
    setSuccessNote(null);
    if (fileInputRef.current) {
      fileInputRef.current.value = "";
    }
  }, [roomId]);

  const acceptPendingFile = useCallback(
    (file: File | null) => {
      clearError();
      setLocalError(null);
      setSelectedScope(null);
      setSuccessNote(null);
      pendingIdempotencyKeyRef.current = null;
      if (!file) {
        setPendingFile(null);
        return;
      }
      if (!inferDocumentMimeType(file)) {
        setLocalError(
          "Unsupported file type. Choose a PDF, CSV, Markdown, or plain text file.",
        );
        setPendingFile(null);
        return;
      }
      if (file.size === 0) {
        setLocalError("Document must not be empty.");
        setPendingFile(null);
        return;
      }
      if (file.size > MAX_DOCUMENT_BYTES) {
        setLocalError("Document exceeds maximum 25 MiB per-file limit.");
        setPendingFile(null);
        return;
      }
      setPendingFile(file);
    },
    [clearError],
  );

  const handleClose = useCallback(() => {
    setOpen(false);
    setPendingFile(null);
    setSelectedScope(null);
    setLocalError(null);
    setSuccessNote(null);
    pendingIdempotencyKeyRef.current = null;
    if (fileInputRef.current) {
      fileInputRef.current.value = "";
    }
    requestAnimationFrame(() => {
      attachButtonRef.current?.focus();
    });
  }, []);

  useEffect(() => {
    if (!open) return;
    const rafId = requestAnimationFrame(() => {
      closeButtonRef.current?.focus();
    });
    const onGlobalKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        handleClose();
      }
    };
    document.addEventListener("keydown", onGlobalKeyDown);
    return () => {
      cancelAnimationFrame(rafId);
      document.removeEventListener("keydown", onGlobalKeyDown);
    };
  }, [handleClose, open]);

  useEffect(() => {
    if (!formEl || !docsEnabled || isReadOnlyRoom) return;
    const hasFiles = (event: Event): boolean => {
      const dt = (event as DragEvent).dataTransfer;
      return Boolean(dt && Array.from(dt.types ?? []).includes("Files"));
    };
    const onDragEnter = (event: Event) => {
      if (!hasFiles(event)) return;
      event.preventDefault();
      dragDepthRef.current += 1;
      setDragActive(true);
    };
    const onDragOver = (event: Event) => {
      if (!hasFiles(event)) return;
      event.preventDefault();
      const dt = (event as DragEvent).dataTransfer;
      if (dt) dt.dropEffect = "copy";
      setDragActive(true);
    };
    const onDragLeave = (event: Event) => {
      if (dragDepthRef.current <= 0) return;
      event.preventDefault();
      dragDepthRef.current -= 1;
      if (dragDepthRef.current === 0) {
        setDragActive(false);
      }
    };
    const onDrop = (event: Event) => {
      if (!hasFiles(event)) return;
      event.preventDefault();
      dragDepthRef.current = 0;
      setDragActive(false);
      const dt = (event as DragEvent).dataTransfer;
      const dropped = dt?.files?.[0] ?? null;
      if (dropped) {
        setOpen(true);
        acceptPendingFile(dropped);
      }
    };
    formEl.addEventListener("dragenter", onDragEnter);
    formEl.addEventListener("dragover", onDragOver);
    formEl.addEventListener("dragleave", onDragLeave);
    formEl.addEventListener("drop", onDrop);
    return () => {
      formEl.removeEventListener("dragenter", onDragEnter);
      formEl.removeEventListener("dragover", onDragOver);
      formEl.removeEventListener("dragleave", onDragLeave);
      formEl.removeEventListener("drop", onDrop);
    };
  }, [acceptPendingFile, docsEnabled, formEl, isReadOnlyRoom]);

  const handleOpen = useCallback(() => {
    setSelectedScope(null);
    setLocalError(null);
    setSuccessNote(null);
    pendingIdempotencyKeyRef.current = null;
    setOpen(true);
  }, []);

  const handleSelectScope = useCallback((nextScope: DocumentScope) => {
    if (selectedScopeRef.current !== nextScope) {
      pendingIdempotencyKeyRef.current = null;
    }
    setSelectedScope(nextScope);
  }, []);

  const handlePickFileInput = useCallback(
    (event: ChangeEvent<HTMLInputElement>) => {
      acceptPendingFile(event.target.files?.[0] ?? null);
    },
    [acceptPendingFile],
  );

  const handleClearPendingFile = useCallback(() => {
    setPendingFile(null);
    setSelectedScope(null);
    setLocalError(null);
    pendingIdempotencyKeyRef.current = null;
    if (fileInputRef.current) {
      fileInputRef.current.value = "";
    }
  }, []);

  const handleUpload = useCallback(async () => {
    if (!pendingFile || !selectedScope || documentsState.uploading || !canAttachDocuments) {
      return;
    }
    setLocalError(null);
    setSuccessNote(null);
    const key = pendingIdempotencyKeyRef.current ?? createUploadIdempotencyKey();
    pendingIdempotencyKeyRef.current = key;
    const outcome = await uploadDocument(pendingFile, selectedScope, key);
    if (outcome.ok) {
      setSuccessNote(
        `Attached ${outcome.document.filename} (${
          outcome.document.scope === "owner_private" ? "Owner private" : "Shared in room"
        }).`,
      );
      setPendingFile(null);
      setSelectedScope(null);
      pendingIdempotencyKeyRef.current = null;
      if (fileInputRef.current) {
        fileInputRef.current.value = "";
      }
    }
  }, [canAttachDocuments, documentsState.uploading, pendingFile, selectedScope, uploadDocument]);

  return {
    documentCount: documentsState.items.length,
    documentDragActive: dragActive,
    onAttachDocumentClick: handleOpen,
    onAttachButtonElement: (el: HTMLButtonElement | null) => {
      attachButtonRef.current = el;
    },
    onComposerFormElement: setFormEl,
    sheetProps: {
      open,
      headingId,
      scopeGroupName,
      fileInputId,
      acceptAttr: DOCUMENT_ACCEPT_ATTR,
      roomTitle,
      isSharedRoom,
      canUpload: canAttachDocuments && !isReadOnlyRoom,
      pendingFile: pendingFile ? { name: pendingFile.name, size: pendingFile.size } : null,
      selectedScope,
      onSelectScope: handleSelectScope,
      successNote,
      onPickFileInput: handlePickFileInput,
      onClearPendingFile: handleClearPendingFile,
      onCloseButtonElement: (el: HTMLButtonElement | null) => {
        closeButtonRef.current = el;
      },
      onFileInputElement: (el: HTMLInputElement | null) => {
        fileInputRef.current = el;
      },
      documents: documentsState.items,
      vaultUsedBytes: documentsState.vaultUsedBytes,
      vaultCapBytes: documentsState.vaultCapBytes,
      loading: documentsState.loading,
      uploading: documentsState.uploading,
      uploadProgress: documentsState.uploadProgress,
      deletingIds: documentsState.deletingIds,
      error: documentsState.error,
      localError,
      onUpload: handleUpload,
      onDelete: deleteDocument,
      onClose: handleClose,
    },
  };
}
