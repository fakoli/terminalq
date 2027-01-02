import type { ChangeEventHandler, FormEvent } from "react";

import { CloseIcon, LockIcon, PeopleIcon, TrashIcon } from "./Icons";
import { wrapDialogTab } from "./dialogFocus";

export type DocumentVaultScope = "owner_private" | "room_shared";

export interface DocumentVaultItem {
  readonly document_id: string;
  readonly filename: string;
  readonly scope: DocumentVaultScope;
  readonly byte_size: number;
  readonly chunk_count: number;
  readonly license_class: string;
}

export interface DocumentPendingFileSummary {
  readonly name: string;
  readonly size: number;
}

export interface DocumentUploadSheetProps {
  readonly open: boolean;
  readonly headingId: string;
  readonly scopeGroupName: string;
  readonly fileInputId: string;
  readonly acceptAttr: string;
  readonly roomTitle: string;
  readonly isSharedRoom: boolean;
  readonly canUpload: boolean;
  readonly pendingFile: DocumentPendingFileSummary | null;
  readonly selectedScope: DocumentVaultScope | null;
  readonly onSelectScope: (scope: DocumentVaultScope) => void;
  readonly successNote: string | null;
  readonly onPickFileInput: ChangeEventHandler<HTMLInputElement>;
  readonly onClearPendingFile: () => void;
  readonly onCloseButtonElement: (element: HTMLButtonElement | null) => void;
  readonly onFileInputElement: (element: HTMLInputElement | null) => void;
  readonly documents: readonly DocumentVaultItem[];
  readonly vaultUsedBytes: number | null;
  readonly vaultCapBytes: number | null;
  readonly loading: boolean;
  readonly uploading: boolean;
  readonly uploadProgress: number | null;
  readonly deletingIds: ReadonlySet<string>;
  readonly error: string | null;
  readonly localError: string | null;
  readonly onUpload: () => Promise<void>;
  readonly onDelete: (documentId: string) => Promise<boolean>;
  readonly onClose: () => void;
}

function formatByteCount(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

/** Pure presentational dialog for uploading & managing local room documents. */
export function DocumentUploadSheet({
  open,
  headingId,
  scopeGroupName,
  fileInputId,
  acceptAttr,
  roomTitle,
  isSharedRoom,
  canUpload,
  pendingFile,
  selectedScope,
  onSelectScope,
  successNote,
  onPickFileInput,
  onClearPendingFile,
  onCloseButtonElement,
  onFileInputElement,
  documents,
  vaultUsedBytes,
  vaultCapBytes,
  loading,
  uploading,
  uploadProgress,
  deletingIds,
  error,
  localError,
  onUpload,
  onDelete,
  onClose,
}: DocumentUploadSheetProps) {
  if (!open) return null;

  const canSubmit = canUpload && pendingFile !== null && selectedScope !== null && !uploading;
  const activeError = localError ?? error;

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (!canSubmit) return;
    void onUpload();
  };

  return (
    <div
      className="tq-doc-sheet-backdrop"
      data-testid="document-upload-sheet-backdrop"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.stopPropagation();
          onClose();
        }
      }}
    >
      <button
        type="button"
        className="tq-backdrop-dismiss"
        aria-label="Close document vault"
        tabIndex={-1}
        onClick={onClose}
      />
      <div
        className="tq-doc-sheet"
        role="dialog"
        aria-modal="true"
        aria-labelledby={headingId}
        data-testid="document-upload-sheet"
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.stopPropagation();
            onClose();
            return;
          }
          wrapDialogTab(event, event.currentTarget);
        }}
      >
        <div className="tq-doc-sheet-header">
          <div>
            <h2 id={headingId} className="tq-doc-sheet-title">
              Room documents
            </h2>
            <p className="tq-doc-sheet-subtitle">
              {roomTitle ? `${roomTitle} · ` : ""}Local vault (PDF, CSV, Markdown, TXT · max 25 MiB)
            </p>
          </div>
          <button
            ref={onCloseButtonElement}
            type="button"
            className="tq-icon-btn"
            aria-label="Close document vault"
            data-tooltip="Close"
            onClick={onClose}
          >
            <CloseIcon size={16} />
          </button>
        </div>

        {vaultUsedBytes !== null && vaultCapBytes !== null ? (
          <div className="tq-doc-vault-usage" data-testid="document-vault-usage">
            <span>
              Vault usage: <strong>{formatByteCount(vaultUsedBytes)}</strong> of{" "}
              {formatByteCount(vaultCapBytes)}
            </span>
          </div>
        ) : null}

        {activeError ? (
          <div role="alert" className="tq-doc-sheet-alert" data-testid="document-upload-error">
            {activeError}
          </div>
        ) : null}

        {successNote ? (
          <div role="status" className="tq-doc-sheet-status" data-testid="document-upload-status">
            {successNote}
          </div>
        ) : null}

        {canUpload ? (
          <form className="tq-doc-upload-form" onSubmit={handleSubmit}>
            <div className="tq-doc-file-row">
              <label htmlFor={fileInputId} className="tq-doc-file-label">
                Document file
              </label>
              <input
                ref={onFileInputElement}
                id={fileInputId}
                type="file"
                accept={acceptAttr}
                disabled={uploading}
                onChange={onPickFileInput}
              />
              {pendingFile ? (
                <div className="tq-doc-pending-file" data-testid="document-pending-file">
                  <span className="tq-doc-pending-name">{pendingFile.name}</span>
                  <span className="tq-doc-pending-size">{formatByteCount(pendingFile.size)}</span>
                  <button
                    type="button"
                    className="tq-doc-clear-file-btn"
                    disabled={uploading}
                    onClick={onClearPendingFile}
                  >
                    Clear
                  </button>
                </div>
              ) : null}
            </div>

            <fieldset className="tq-doc-scope-fieldset" disabled={uploading}>
              <legend className="tq-doc-scope-legend">
                Visibility scope (required before upload)
              </legend>
              <div className="tq-doc-scope-options">
                <label
                  className={`tq-doc-scope-option${
                    selectedScope === "owner_private" ? " is-selected" : ""
                  }`}
                >
                  <input
                    type="radio"
                    name={scopeGroupName}
                    value="owner_private"
                    checked={selectedScope === "owner_private"}
                    onChange={() => onSelectScope("owner_private")}
                    data-testid="document-scope-owner-private"
                  />
                  <LockIcon size={14} />
                  <span className="tq-doc-scope-copy">
                    <strong>Owner private</strong>
                    <span className="tq-doc-scope-desc">
                      {isSharedRoom
                        ? "Visible only to you; blocked from shared-room bots."
                        : "Stored privately in this room under your account."}
                    </span>
                  </span>
                </label>

                <label
                  className={`tq-doc-scope-option${
                    selectedScope === "room_shared" ? " is-selected" : ""
                  }`}
                >
                  <input
                    type="radio"
                    name={scopeGroupName}
                    value="room_shared"
                    checked={selectedScope === "room_shared"}
                    onChange={() => onSelectScope("room_shared")}
                    data-testid="document-scope-room-shared"
                  />
                  <PeopleIcon size={14} />
                  <span className="tq-doc-scope-copy">
                    <strong>Shared in room</strong>
                    <span className="tq-doc-scope-desc">
                      Visible to room members (join-forward) and authorized bots.
                    </span>
                  </span>
                </label>
              </div>
            </fieldset>

            {uploading && uploadProgress !== null ? (
              <div className="tq-doc-progress-wrap" data-testid="document-upload-progress">
                <div
                  role="progressbar"
                  aria-label="Uploading document"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={uploadProgress}
                  className="tq-doc-progress-track"
                >
                  <div
                    className="tq-doc-progress-fill"
                    style={{ width: `${uploadProgress}%` }}
                  />
                </div>
                <span className="tq-doc-progress-label">{uploadProgress}%</span>
              </div>
            ) : null}

            <div className="tq-doc-upload-actions">
              <button
                type="submit"
                className="tq-button tq-button--primary"
                data-testid="document-upload-submit"
                disabled={!canSubmit}
              >
                {uploading ? "Uploading…" : "Upload document"}
              </button>
              <button
                type="button"
                className="tq-button"
                disabled={uploading}
                onClick={onClose}
              >
                Done
              </button>
            </div>
          </form>
        ) : null}

        <section className="tq-doc-list-section" aria-label="Attached room documents">
          <h3 className="tq-doc-list-heading">Attached ({documents.length})</h3>
          {loading ? (
            <p className="tq-doc-empty">Loading documents…</p>
          ) : documents.length === 0 ? (
            <p className="tq-doc-empty">No documents attached in this room yet.</p>
          ) : (
            <ul className="tq-doc-list" data-testid="document-list">
              {documents.map((doc) => {
                const deleting = deletingIds.has(doc.document_id);
                return (
                  <li key={doc.document_id} className="tq-doc-list-item">
                    <div className="tq-doc-list-main">
                      <span className="tq-doc-item-name">{doc.filename}</span>
                      <div className="tq-doc-item-meta">
                        <span className="tq-doc-badge">
                          {doc.scope === "owner_private" ? "Owner private" : "Shared in room"}
                        </span>
                        <span className="tq-doc-badge tq-doc-badge--muted">
                          {doc.license_class}
                        </span>
                        <span>{formatByteCount(doc.byte_size)}</span>
                        <span>
                          {doc.chunk_count} chunk{doc.chunk_count === 1 ? "" : "s"}
                        </span>
                      </div>
                    </div>
                    {canUpload ? (
                      <button
                        type="button"
                        className="tq-icon-btn tq-doc-delete-btn"
                        aria-label={`Delete ${doc.filename}`}
                        data-tooltip="Delete document"
                        data-testid={`document-delete-${doc.document_id}`}
                        disabled={deleting}
                        onClick={() => void onDelete(doc.document_id)}
                      >
                        <TrashIcon size={15} />
                      </button>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          )}
        </section>
      </div>
    </div>
  );
}
