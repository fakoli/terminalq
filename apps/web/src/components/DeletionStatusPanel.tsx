import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { CSSProperties, FormEvent, FormEventHandler } from "react";

export type PanelDeletionTargetKind =
  | "saved_memory"
  | "temporary_room"
  | "service_binding"
  | "derived_artifact";
export type PanelDeletionJobStatus = "queued" | "in_progress" | "completed" | "failed";
export type PanelDeletionSurfaceKind =
  | "primary_store"
  | "fts5_index"
  | "embeddings"
  | "summaries"
  | "caches"
  | "derived_artifacts"
  | "replay_payloads";
export type PanelDeletionSurfaceStatus = "pending" | "purged" | "not_applicable" | "failed";
export type PanelPromotionRetentionPolicy =
  | "room_lifetime"
  | "memory_until_forgotten"
  | "days_90"
  | "custom_expiry";
export type PanelPromotionMemoryScope = "user_private" | "user_bot" | "room_shared" | "room_bot";
export type PanelPromotionAudienceScope = "owner_only" | "room_members" | "room_all_participants";

export interface PanelDeletionSurfaceProgress {
  readonly surface: PanelDeletionSurfaceKind;
  readonly status: PanelDeletionSurfaceStatus;
  readonly updated_at: string;
}

export interface PanelDeletionStatusRecord {
  readonly deletion_id: string;
  readonly owner_principal_id: string;
  readonly target_kind: PanelDeletionTargetKind;
  readonly target_id_digest: string;
  readonly status: PanelDeletionJobStatus;
  readonly immediately_unavailable: true;
  readonly conversation_history_unaffected: boolean;
  readonly surfaces: readonly PanelDeletionSurfaceProgress[];
  readonly purge_target_seconds: number;
  readonly backup_retention_days: number;
  readonly backup_retention_notice: string;
  readonly revision: number;
  readonly requested_at: string;
  readonly completed_at: string | null;
}

export interface PanelMemoryForgetReceipt {
  readonly memory_id: string;
  readonly deletion_id: string;
  readonly status: PanelDeletionJobStatus;
  readonly immediately_unavailable: true;
  readonly conversation_history_unaffected: true;
  readonly backup_retention_days: number;
  readonly backup_retention_notice: string;
  readonly surfaces: readonly PanelDeletionSurfaceProgress[];
  readonly requested_at: string;
}

export interface PanelTemporaryRoomRules {
  readonly default_ttl_hours: number;
  readonly renewable: boolean;
  readonly excluded_from_backups: true;
  readonly purge_target_minutes: number;
  readonly tombstone_retained: true;
  readonly survival_notice: string;
}

export interface PanelRoomLifecyclePolicy {
  readonly room_id: string;
  readonly room_kind: "persistent" | "temporary";
  readonly policy_version: number;
  readonly temporary_room_rules?: PanelTemporaryRoomRules;
}

export interface PanelRoomPromoteInput {
  readonly confirm_promotion: true;
  readonly enable_durable_memory?: boolean;
  readonly expected_revision: number;
  readonly retained_memory_scope?: PanelPromotionMemoryScope;
  readonly audience_scope?: PanelPromotionAudienceScope;
  readonly retention_policy?: PanelPromotionRetentionPolicy;
}

export interface PanelRoomRenewInput {
  readonly extend_hours: number;
  readonly expected_revision: number;
}

export interface PanelDeletionConflictNotice {
  readonly code: string;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export interface DeletionStatusPanelProps {
  readonly deletions: readonly PanelDeletionStatusRecord[];
  readonly outstandingCount?: number;
  readonly completedCount?: number;
  readonly backupRetentionDays?: number;
  readonly backupRetentionNotice?: string;
  readonly lastForgetResult?: PanelMemoryForgetReceipt | null;
  readonly roomPolicy?: PanelRoomLifecyclePolicy | null;
  readonly roomRevision?: number;
  readonly roomExpiresAt?: string | null;
  readonly loading?: boolean;
  readonly promotingRoom?: boolean;
  readonly renewingRoom?: boolean;
  readonly roomLifecycleConflict?: PanelDeletionConflictNotice | null;
  readonly errorMessage?: string | null;
  readonly announcement?: string | null;
  readonly onRefreshDeletions?: () => Promise<unknown> | void;
  readonly onPromoteTemporaryRoom?: (request: PanelRoomPromoteInput) => Promise<unknown> | void;
  readonly onRenewTemporaryRoom?: (request: PanelRoomRenewInput) => Promise<unknown> | void;
  readonly onRefreshRoomPolicy?: () => Promise<unknown> | void;
}

const TARGET_KIND_LABELS: Readonly<Record<PanelDeletionTargetKind, string>> = {
  saved_memory: "Saved memory",
  temporary_room: "Temporary room",
  service_binding: "Service binding",
  derived_artifact: "Derived artifact",
};

const JOB_STATUS_LABELS: Readonly<Record<PanelDeletionJobStatus, string>> = {
  queued: "Status: Queued",
  in_progress: "Status: In progress",
  completed: "Status: Completed",
  failed: "Status: Failed",
};

const SURFACE_LABELS: Readonly<Record<PanelDeletionSurfaceKind, string>> = {
  primary_store: "Primary store",
  fts5_index: "FTS5 search index",
  embeddings: "Embeddings",
  summaries: "Summaries",
  caches: "Caches",
  derived_artifacts: "Derived artifacts",
  replay_payloads: "Replay payloads",
};

const SURFACE_STATUS_LABELS: Readonly<Record<PanelDeletionSurfaceStatus, string>> = {
  pending: "Pending purge",
  purged: "Purged",
  not_applicable: "Not applicable",
  failed: "Purge failed",
};

const RETENTION_POLICY_LABELS: Readonly<Record<PanelPromotionRetentionPolicy, string>> = {
  room_lifetime: "Room lifetime (standard persistent room)",
  memory_until_forgotten: "Retain promoted memories until forgotten",
  days_90: "90-day retention window",
  custom_expiry: "Custom expiry policy",
};

const DEFAULT_BACKUP_NOTICE =
  "Encrypted local backups follow a 14-day rolling retention window and reconcile the content-free deletion journal before restored state becomes accessible.";

const SECTION_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-lg)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-md)",
  maxWidth: "100%",
  minWidth: 0,
  boxSizing: "border-box",
  overflowWrap: "anywhere",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

const HEADER_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  paddingBottom: "var(--nw-space-sm)",
  borderBottom: "1px solid var(--nw-hairline)",
  minWidth: 0,
};

const TITLE_STYLE: CSSProperties = {
  margin: 0,
  fontFamily: "var(--nw-font-editorial)",
  fontSize: "var(--nw-size-question)",
  fontWeight: 600,
  color: "var(--nw-bone)",
  lineHeight: 1.25,
};

const SUBHEAD_STYLE: CSSProperties = {
  margin: 0,
  fontFamily: "var(--nw-font-editorial)",
  fontSize: "var(--nw-size-dispatch-head)",
  fontWeight: 600,
  color: "var(--nw-bone)",
  lineHeight: 1.25,
};

const SUBTITLE_STYLE: CSSProperties = {
  margin: 0,
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  color: "var(--nw-dim)",
  letterSpacing: "0.06em",
  textTransform: "uppercase",
};

const CARD_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  borderWidth: "1px",
  borderStyle: "solid",
  borderColor: "var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
  maxWidth: "100%",
  boxSizing: "border-box",
  overflowWrap: "anywhere",
};

const NOTICE_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-rail-bg)",
  borderTop: "1px solid var(--nw-hairline-amber)",
  borderRight: "1px solid var(--nw-hairline-amber)",
  borderBottom: "1px solid var(--nw-hairline-amber)",
  borderLeft: "3px solid var(--nw-amber)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-xs)",
  minWidth: 0,
  overflowWrap: "anywhere",
};

const ALERT_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-dissent-tint)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  color: "var(--nw-dissent-ink)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  fontSize: "var(--nw-size-compact)",
  minWidth: 0,
  overflowWrap: "anywhere",
};

const ACTION_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "var(--nw-space-sm)",
  alignItems: "center",
  minWidth: 0,
};

const PRIMARY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-amber)",
  color: "var(--nw-masthead-ink)",
  border: "1px solid var(--nw-mast-rule)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 12px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 600,
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const POSITIVE_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-positive-green)",
  color: "var(--nw-action-ink)",
  border: "1px solid var(--nw-positive-border)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 12px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 600,
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const SECONDARY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 12px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const INPUT_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-input-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 10px",
  minHeight: "36px",
  width: "100%",
  maxWidth: "100%",
  boxSizing: "border-box",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

const BADGE_BASE_STYLE: CSSProperties = {
  display: "inline-block",
  padding: "2px 6px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.06em",
  textTransform: "uppercase",
  borderRadius: "var(--nw-radius)",
  borderWidth: "1px",
  borderStyle: "solid",
  borderColor: "var(--nw-hairline)",
  color: "var(--nw-bone)",
  backgroundColor: "var(--nw-rail-bg)",
};

const DL_STYLE: CSSProperties = {
  margin: 0,
  display: "grid",
  gridTemplateColumns: "minmax(0, 1fr)",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
};

const DT_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  color: "var(--nw-dim)",
  marginBottom: "2px",
};

const DD_STYLE: CSSProperties = {
  margin: 0,
  color: "var(--nw-bone)",
  fontSize: "var(--nw-size-body)",
  overflowWrap: "anywhere",
};

const LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  padding: 0,
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
};

function jobStatusBadgeStyle(status: PanelDeletionJobStatus): CSSProperties {
  if (status === "completed") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-positive-green)",
      color: "var(--nw-positive-green)",
    };
  }
  if (status === "failed") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-dissent-red)",
      color: "var(--nw-dissent-red)",
    };
  }
  return {
    ...BADGE_BASE_STYLE,
    borderColor: "var(--nw-amber)",
    color: "var(--nw-amber)",
  };
}

function surfaceStatusBadgeStyle(status: PanelDeletionSurfaceStatus): CSSProperties {
  if (status === "purged") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-positive-green)",
      color: "var(--nw-positive-green)",
    };
  }
  if (status === "failed") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-dissent-red)",
      color: "var(--nw-dissent-red)",
    };
  }
  if (status === "pending") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-amber)",
      color: "var(--nw-amber)",
    };
  }
  return {
    ...BADGE_BASE_STYLE,
    borderColor: "var(--nw-dim)",
    color: "var(--nw-dim)",
  };
}

export interface DeletionStatusPanelViewProps {
  readonly headingId: string;
  readonly promoteFormId: string;
  readonly promoteAckId: string;
  readonly deletions: readonly PanelDeletionStatusRecord[];
  readonly outstandingCount: number;
  readonly completedCount: number;
  readonly backupRetentionDays: number;
  readonly backupRetentionNotice: string;
  readonly lastForgetResult: PanelMemoryForgetReceipt | null;
  readonly roomPolicy: PanelRoomLifecyclePolicy | null;
  readonly roomExpiresAt: string | null;
  readonly loading: boolean;
  readonly promotingRoom: boolean;
  readonly renewingRoom: boolean;
  readonly roomLifecycleConflict: PanelDeletionConflictNotice | null;
  readonly errorMessage: string | null;
  readonly announcement: string | null;
  readonly hasOnRefreshDeletions: boolean;
  readonly hasOnPromoteTemporaryRoom: boolean;
  readonly hasOnRenewTemporaryRoom: boolean;
  readonly hasOnRefreshRoomPolicy: boolean;
  readonly promoteOpen: boolean;
  readonly confirmPromotionChecked: boolean;
  readonly enableDurableMemory: boolean;
  readonly retainedMemoryScope: PanelPromotionMemoryScope;
  readonly audienceScope: PanelPromotionAudienceScope;
  readonly retentionPolicy: PanelPromotionRetentionPolicy;
  readonly promoteValidationError: string | null;
  readonly onPromoteToggleRef: (element: HTMLButtonElement | null) => void;
  readonly onPromoteAckRef: (element: HTMLInputElement | null) => void;
  readonly onConflictRefreshRef: (element: HTMLButtonElement | null) => void;
  readonly onRefreshDeletions: () => void;
  readonly onTogglePromote: () => void;
  readonly onClosePromote: () => void;
  readonly onConfirmPromotionChange: (checked: boolean) => void;
  readonly onEnableDurableMemoryChange: (checked: boolean) => void;
  readonly onRetainedMemoryScopeChange: (scope: PanelPromotionMemoryScope) => void;
  readonly onAudienceScopeChange: (scope: PanelPromotionAudienceScope) => void;
  readonly onRetentionPolicyChange: (policy: PanelPromotionRetentionPolicy) => void;
  readonly onPromoteSubmit: FormEventHandler<HTMLElement>;
  readonly onRenew24h: () => void;
  readonly onRefreshRoomPolicy: () => void;
}

export function DeletionStatusPanelView({
  headingId,
  promoteFormId,
  promoteAckId,
  deletions,
  outstandingCount,
  completedCount,
  backupRetentionDays,
  backupRetentionNotice,
  lastForgetResult,
  roomPolicy,
  roomExpiresAt,
  loading,
  promotingRoom,
  renewingRoom,
  roomLifecycleConflict,
  errorMessage,
  announcement,
  hasOnRefreshDeletions,
  hasOnPromoteTemporaryRoom,
  hasOnRenewTemporaryRoom,
  hasOnRefreshRoomPolicy,
  promoteOpen,
  confirmPromotionChecked,
  enableDurableMemory,
  retainedMemoryScope,
  audienceScope,
  retentionPolicy,
  promoteValidationError,
  onPromoteToggleRef,
  onPromoteAckRef,
  onConflictRefreshRef,
  onRefreshDeletions,
  onTogglePromote,
  onClosePromote,
  onConfirmPromotionChange,
  onEnableDurableMemoryChange,
  onRetainedMemoryScopeChange,
  onAudienceScopeChange,
  onRetentionPolicyChange,
  onPromoteSubmit,
  onRenew24h,
  onRefreshRoomPolicy,
}: DeletionStatusPanelViewProps) {
  const isTemporaryRoom = roomPolicy?.room_kind === "temporary";
  const tempRules = roomPolicy?.temporary_room_rules;

  return (
    <section
      aria-labelledby={headingId}
      style={SECTION_STYLE}
      data-testid="deletion-status-panel"
    >
      <div style={HEADER_STYLE}>
        <div style={{ minWidth: 0 }}>
          <h2 id={headingId} style={TITLE_STYLE}>
            Deletion Status &amp; Temporary Room Rules
          </h2>
          <p style={SUBTITLE_STYLE}>
            Content-free deletion journal · Tracked &le;1h cross-surface purge
          </p>
        </div>
        <div style={ACTION_ROW_STYLE}>
          {hasOnRefreshDeletions ? (
            <button
              type="button"
              style={SECONDARY_BUTTON_STYLE}
              onClick={onRefreshDeletions}
              disabled={loading}
            >
              Refresh status
            </button>
          ) : null}
        </div>
      </div>

      <div aria-live="polite" role="status" style={SUBTITLE_STYLE}>
        {announcement ?? ""}
      </div>

      {errorMessage ? (
        <div role="alert" style={ALERT_STYLE}>
          <strong>Deletion status error:</strong> {errorMessage}
        </div>
      ) : null}

      {/* Saved Memory Deletion vs. Independently Retained Conversation History */}
      <div
        role="note"
        aria-label="Saved memory deletion versus conversation history boundary"
        style={NOTICE_STYLE}
        data-testid="deletion-history-distinction"
      >
        <strong style={{ color: "var(--nw-amber)" }}>
          Saved memory deletion is separate from conversation history
        </strong>
        <p style={{ margin: 0, color: "var(--nw-bone-2)", fontSize: "var(--nw-size-compact)" }}>
          Forgetting a saved memory immediately stops all recall and purges primary memory rows,
          FTS5 search indexes, embeddings, summaries, caches, derived artifacts, and replay
          payloads within 1 hour. <strong>Conversation history is retained independently</strong>{" "}
          and is not erased when you forget a saved memory.
        </p>
      </div>

      {/* 14-Day Encrypted Backup Exception */}
      <div
        role="note"
        aria-label="Rolling backup retention exception"
        style={CARD_STYLE}
        data-testid="backup-exception-notice"
      >
        <div style={ACTION_ROW_STYLE}>
          <span style={{ ...BADGE_BASE_STYLE, borderColor: "var(--nw-system-blue)", color: "var(--nw-system-blue)" }}>
            {backupRetentionDays}-day backup exception
          </span>
          <span style={BADGE_BASE_STYLE}>Restore reconciles deletion journal</span>
        </div>
        <p style={{ margin: 0, color: "var(--nw-bone-2)", fontSize: "var(--nw-size-compact)" }}>
          {backupRetentionNotice}
        </p>
      </div>

      {/* Immediate Forget Receipt Banner */}
      {lastForgetResult ? (
        <div
          role="status"
          data-testid="latest-forget-receipt"
          style={{
            ...CARD_STYLE,
            borderColor: "var(--nw-positive-green)",
            backgroundColor: "var(--nw-rail-bg)",
          }}
        >
          <div style={ACTION_ROW_STYLE}>
            <span style={jobStatusBadgeStyle(lastForgetResult.status)}>
              {JOB_STATUS_LABELS[lastForgetResult.status]}
            </span>
            <span style={BADGE_BASE_STYLE}>Immediately unavailable: Yes</span>
            <span style={BADGE_BASE_STYLE}>Conversation history unaffected: Yes</span>
          </div>
          <p style={{ margin: 0, color: "var(--nw-bone-2)", fontSize: "var(--nw-size-compact)" }}>
            Memory {lastForgetResult.memory_id} forgotten (deletion {lastForgetResult.deletion_id})
            at {lastForgetResult.requested_at}. Backup window:{" "}
            {lastForgetResult.backup_retention_days} days.
          </p>
        </div>
      ) : null}

      {/* Tracked Per-Surface Deletion Progress */}
      <div role="region" aria-label="Tracked deletion progress" style={CARD_STYLE}>
        <div style={HEADER_STYLE}>
          <div style={{ minWidth: 0 }}>
            <h3 style={SUBHEAD_STYLE}>Tracked Cross-Surface Deletions</h3>
            <p style={SUBTITLE_STYLE}>
              Content-free SHA-256 digests · Zero forgotten text stored
            </p>
          </div>
          <div style={ACTION_ROW_STYLE}>
            <span style={BADGE_BASE_STYLE}>Outstanding: {outstandingCount}</span>
            <span
              style={{
                ...BADGE_BASE_STYLE,
                borderColor: "var(--nw-positive-green)",
                color: "var(--nw-positive-green)",
              }}
            >
              Completed: {completedCount}
            </span>
          </div>
        </div>

        {loading && deletions.length === 0 ? (
          <p style={{ margin: 0, color: "var(--nw-dim)" }}>Loading tracked deletion records...</p>
        ) : deletions.length === 0 ? (
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
            No tracked deletion jobs recorded yet.
          </p>
        ) : (
          <ul style={LIST_STYLE}>
            {deletions.map((record) => (
              <li
                key={record.deletion_id}
                data-testid={`deletion-record-${record.deletion_id}`}
                style={{
                  ...CARD_STYLE,
                  backgroundColor: "var(--nw-rail-bg)",
                }}
              >
                <div
                  style={{
                    display: "flex",
                    flexWrap: "wrap",
                    justifyContent: "space-between",
                    alignItems: "center",
                    gap: "6px",
                  }}
                >
                  <strong style={{ color: "var(--nw-bone)" }}>
                    {TARGET_KIND_LABELS[record.target_kind]} ({record.deletion_id})
                  </strong>
                  <span style={jobStatusBadgeStyle(record.status)}>
                    {JOB_STATUS_LABELS[record.status]}
                  </span>
                </div>

                <div style={ACTION_ROW_STYLE}>
                  <span style={BADGE_BASE_STYLE}>Immediately unavailable</span>
                  <span style={BADGE_BASE_STYLE}>
                    {record.conversation_history_unaffected
                      ? "Conversation history retained independently"
                      : "Temporary room content purged on expiry"}
                  </span>
                  <span style={BADGE_BASE_STYLE}>
                    Target SLA: &le;{Math.ceil(record.purge_target_seconds / 60)}m
                  </span>
                </div>

                <dl style={DL_STYLE}>
                  <div>
                    <dt style={DT_STYLE}>Content-free target digest</dt>
                    <dd style={{ ...DD_STYLE, fontFamily: "var(--nw-font-mono)", fontSize: "var(--nw-size-data)" }}>
                      sha256:{record.target_id_digest.slice(0, 16)}…
                    </dd>
                  </div>
                  <div>
                    <dt style={DT_STYLE}>Timestamps &amp; backup window</dt>
                    <dd style={DD_STYLE}>
                      Requested {record.requested_at}
                      {record.completed_at ? ` · Completed ${record.completed_at}` : " · In progress"}
                      {` · ${record.backup_retention_days}-day rolling backup exception`}
                    </dd>
                  </div>
                </dl>

                <div style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
                  <span style={DT_STYLE}>Per-surface purge status</span>
                  <ul style={LIST_STYLE}>
                    {record.surfaces.map((surfaceItem) => (
                      <li
                        key={`${record.deletion_id}-${surfaceItem.surface}`}
                        style={{
                          display: "flex",
                          flexWrap: "wrap",
                          justifyContent: "space-between",
                          alignItems: "center",
                          gap: "6px",
                          padding: "6px 8px",
                          backgroundColor: "var(--nw-card-bg)",
                          border: "1px solid var(--nw-hairline)",
                        }}
                      >
                        <span style={{ color: "var(--nw-bone)", fontSize: "var(--nw-size-compact)" }}>
                          {SURFACE_LABELS[surfaceItem.surface]}
                        </span>
                        <div style={ACTION_ROW_STYLE}>
                          <span style={surfaceStatusBadgeStyle(surfaceItem.status)}>
                            {SURFACE_STATUS_LABELS[surfaceItem.status]}
                          </span>
                          <span style={{ color: "var(--nw-dim)", fontSize: "var(--nw-size-label)" }}>
                            {surfaceItem.updated_at}
                          </span>
                        </div>
                      </li>
                    ))}
                  </ul>
                </div>
              </li>
            ))}
          </ul>
        )}
      </div>

      {/* Temporary-Room 24h Expiry, Survival Rules & Promotion Confirmation */}
      <div
        role="region"
        aria-label="Temporary room expiry and promotion rules"
        style={{
          ...CARD_STYLE,
          borderColor: isTemporaryRoom ? "var(--nw-hairline-amber)" : "var(--nw-hairline)",
        }}
        data-testid="temporary-room-rules-section"
      >
        <div style={HEADER_STYLE}>
          <div style={{ minWidth: 0 }}>
            <h3 style={SUBHEAD_STYLE}>Temporary Room 24h Expiry &amp; Promotion Rules</h3>
            <p style={SUBTITLE_STYLE}>
              {isTemporaryRoom
                ? `Active temporary room (${roomPolicy?.room_id})`
                : "Default temporary room privacy guarantees"}
            </p>
          </div>
          <span
            style={
              isTemporaryRoom
                ? { ...BADGE_BASE_STYLE, borderColor: "var(--nw-amber)", color: "var(--nw-amber)" }
                : BADGE_BASE_STYLE
            }
          >
            {isTemporaryRoom
              ? `${tempRules?.default_ttl_hours ?? 24}h temporary room`
              : "24h default TTL"}
          </span>
        </div>

        <dl style={DL_STYLE}>
          <div>
            <dt style={DT_STYLE}>Expiry &amp; renewal</dt>
            <dd style={DD_STYLE}>
              Default expiry: {tempRules?.default_ttl_hours ?? 24} hours (24h).
              {roomExpiresAt ? ` Current expiry: ${roomExpiresAt}.` : ""}{" "}
              {tempRules ? (tempRules.renewable ? "Renewable before expiry." : "Non-renewable.") : "Renewable before expiry while active."}
            </dd>
          </div>
          <div>
            <dt style={DT_STYLE}>Backup exclusion &amp; purge SLA</dt>
            <dd style={DD_STYLE}>
              Excluded from encrypted backups: Yes · Purge target: &le;
              {tempRules?.purge_target_minutes ?? 60} minutes after expiry · Content-free tombstone
              retained: Yes.
            </dd>
          </div>
          <div>
            <dt style={DT_STYLE}>Survival rules</dt>
            <dd style={DD_STYLE}>
              {tempRules?.survival_notice ??
                "Messages, dispatches, and temporary artifacts expire automatically after 24h and are excluded from backups. Nothing survives into persistent storage unless you explicitly save a memory or confirm room promotion."}
            </dd>
          </div>
        </dl>

        {roomLifecycleConflict ? (
          <div role="alert" style={ALERT_STYLE}>
            <strong>Room lifecycle conflict (HTTP 409 · {roomLifecycleConflict.code}):</strong>{" "}
            <span>{roomLifecycleConflict.detail}</span>
            {hasOnRefreshRoomPolicy ? (
              <div>
                <button
                  ref={onConflictRefreshRef}
                  type="button"
                  style={PRIMARY_BUTTON_STYLE}
                  onClick={onRefreshRoomPolicy}
                >
                  Refresh room policy
                </button>
              </div>
            ) : null}
          </div>
        ) : null}

        {isTemporaryRoom ? (
          <div style={ACTION_ROW_STYLE}>
            {hasOnRenewTemporaryRoom && tempRules?.renewable !== false ? (
              <button
                type="button"
                style={SECONDARY_BUTTON_STYLE}
                disabled={renewingRoom || Boolean(roomLifecycleConflict)}
                onClick={onRenew24h}
              >
                {renewingRoom ? "Renewing..." : "Extend 24h"}
              </button>
            ) : null}
            {hasOnPromoteTemporaryRoom ? (
              <button
                ref={onPromoteToggleRef}
                type="button"
                style={PRIMARY_BUTTON_STYLE}
                aria-expanded={promoteOpen}
                aria-controls={promoteFormId}
                disabled={promotingRoom || Boolean(roomLifecycleConflict)}
                onClick={onTogglePromote}
              >
                {promoteOpen ? "Close promotion confirmation" : "Promote to persistent room"}
              </button>
            ) : null}
          </div>
        ) : null}

        {isTemporaryRoom && promoteOpen ? (
          <form
            id={promoteFormId}
            aria-label="Confirm temporary room promotion"
            style={{
              ...CARD_STYLE,
              backgroundColor: "var(--nw-rail-bg)",
              borderColor: "var(--nw-hairline-amber)",
            }}
            onSubmit={onPromoteSubmit}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                onClosePromote();
              }
            }}
          >
            <h4 style={{ ...SUBHEAD_STYLE, fontSize: "var(--nw-size-ui-base)" }}>
              Confirm promotion to persistent storage
            </h4>
            <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
              Promoting converts this temporary room into persistent storage and includes future
              state in 14-day rolling encrypted backups. Confirm the retention scope and audience
              below.
            </p>

            {promoteValidationError ? (
              <div role="alert" style={ALERT_STYLE}>
                {promoteValidationError}
              </div>
            ) : null}

            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={DT_STYLE}>Retention policy</span>
              <select
                aria-label="Promoted retention policy"
                style={INPUT_STYLE}
                value={retentionPolicy}
                onChange={(event) =>
                  onRetentionPolicyChange(event.target.value as PanelPromotionRetentionPolicy)
                }
              >
                {Object.entries(RETENTION_POLICY_LABELS).map(([key, label]) => (
                  <option key={key} value={key}>
                    {label}
                  </option>
                ))}
              </select>
            </label>

            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={DT_STYLE}>Retained memory scope</span>
              <select
                aria-label="Retained memory scope"
                style={INPUT_STYLE}
                value={retainedMemoryScope}
                onChange={(event) =>
                  onRetainedMemoryScopeChange(event.target.value as PanelPromotionMemoryScope)
                }
              >
                <option value="room_shared">Room shared</option>
                <option value="user_private">User private</option>
                <option value="user_bot">User + bot</option>
                <option value="room_bot">Room + bot</option>
              </select>
            </label>

            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={DT_STYLE}>Audience boundary</span>
              <select
                aria-label="Promoted audience boundary"
                style={INPUT_STYLE}
                value={audienceScope}
                onChange={(event) =>
                  onAudienceScopeChange(event.target.value as PanelPromotionAudienceScope)
                }
              >
                <option value="owner_only">Owner only</option>
                <option value="room_members">Room members</option>
                <option value="room_all_participants">All room participants</option>
              </select>
            </label>

            <label style={{ display: "flex", alignItems: "center", gap: "8px", cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={enableDurableMemory}
                onChange={(event) => onEnableDurableMemoryChange(event.target.checked)}
              />
              <span style={{ fontSize: "var(--nw-size-compact)" }}>
                Enable explicit durable memory capture after promotion
              </span>
            </label>

            <label
              htmlFor={promoteAckId}
              style={{ display: "flex", alignItems: "flex-start", gap: "8px", cursor: "pointer" }}
            >
              <input
                ref={onPromoteAckRef}
                id={promoteAckId}
                type="checkbox"
                checked={confirmPromotionChecked}
                onChange={(event) => onConfirmPromotionChange(event.target.checked)}
              />
              <span style={{ fontSize: "var(--nw-size-compact)" }}>
                I confirm promoting this temporary room into persistent storage under the selected
                retention policy and audience boundary.
              </span>
            </label>

            <div style={ACTION_ROW_STYLE}>
              <button
                type="submit"
                style={{
                  ...POSITIVE_BUTTON_STYLE,
                  opacity: promotingRoom || !confirmPromotionChecked ? 0.65 : 1,
                }}
                disabled={promotingRoom}
                aria-disabled={promotingRoom || !confirmPromotionChecked}
              >
                {promotingRoom ? "Promoting..." : "Confirm promotion"}
              </button>
              <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onClosePromote}>
                Cancel
              </button>
            </div>
          </form>
        ) : null}
      </div>
    </section>
  );
}

export function DeletionStatusPanel({
  deletions,
  outstandingCount,
  completedCount,
  backupRetentionDays = 14,
  backupRetentionNotice = DEFAULT_BACKUP_NOTICE,
  lastForgetResult = null,
  roomPolicy = null,
  roomRevision = 1,
  roomExpiresAt = null,
  loading = false,
  promotingRoom = false,
  renewingRoom = false,
  roomLifecycleConflict = null,
  errorMessage = null,
  announcement = null,
  onRefreshDeletions,
  onPromoteTemporaryRoom,
  onRenewTemporaryRoom,
  onRefreshRoomPolicy,
}: DeletionStatusPanelProps) {
  const headingId = useId();
  const promoteFormId = useId();
  const promoteAckId = useId();

  const [promoteOpen, setPromoteOpen] = useState(false);
  const [confirmPromotionChecked, setConfirmPromotionChecked] = useState(false);
  const [enableDurableMemory, setEnableDurableMemory] = useState(true);
  const [retainedMemoryScope, setRetainedMemoryScope] =
    useState<PanelPromotionMemoryScope>("room_shared");
  const [audienceScope, setAudienceScope] =
    useState<PanelPromotionAudienceScope>("room_members");
  const [retentionPolicy, setRetentionPolicy] =
    useState<PanelPromotionRetentionPolicy>("room_lifetime");
  const [promoteValidationError, setPromoteValidationError] = useState<string | null>(null);

  const promoteToggleRef = useRef<HTMLButtonElement | null>(null);
  const promoteAckRef = useRef<HTMLInputElement | null>(null);
  const conflictRefreshRef = useRef<HTMLButtonElement | null>(null);

  const computedOutstanding =
    outstandingCount ??
    deletions.filter((item) => item.status === "queued" || item.status === "in_progress").length;
  const computedCompleted =
    completedCount ?? deletions.filter((item) => item.status === "completed").length;

  const handlePromoteToggleRef = useCallback((node: HTMLButtonElement | null) => {
    promoteToggleRef.current = node;
  }, []);

  const handlePromoteAckRef = useCallback((node: HTMLInputElement | null) => {
    if (node && node !== promoteAckRef.current) {
      node.focus();
    }
    promoteAckRef.current = node;
  }, []);

  const handleConflictRefreshRef = useCallback((node: HTMLButtonElement | null) => {
    if (node && node !== conflictRefreshRef.current) {
      node.focus();
    }
    conflictRefreshRef.current = node;
  }, []);

  useEffect(() => {
    if (roomPolicy?.room_kind !== "temporary") {
      setPromoteOpen(false);
      setConfirmPromotionChecked(false);
      setPromoteValidationError(null);
    }
  }, [roomPolicy?.room_id, roomPolicy?.room_kind]);

  const closePromoteForm = () => {
    setPromoteOpen(false);
    setConfirmPromotionChecked(false);
    setPromoteValidationError(null);
    promoteToggleRef.current?.focus();
  };

  const handlePromoteSubmit: FormEventHandler<HTMLElement> = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    if (!confirmPromotionChecked) {
      setPromoteValidationError(
        "Confirm that you want to promote this temporary room to persistent storage before proceeding.",
      );
      return;
    }
    setPromoteValidationError(null);
    void (async () => {
      const result = await onPromoteTemporaryRoom?.({
        confirm_promotion: true,
        enable_durable_memory: enableDurableMemory,
        expected_revision: roomRevision,
        retained_memory_scope: retainedMemoryScope,
        audience_scope: audienceScope,
        retention_policy: retentionPolicy,
      });
      if (result !== null) {
        setPromoteOpen(false);
        setConfirmPromotionChecked(false);
        promoteToggleRef.current?.focus();
      }
    })();
  };

  return (
    <DeletionStatusPanelView
      headingId={headingId}
      promoteFormId={promoteFormId}
      promoteAckId={promoteAckId}
      deletions={deletions}
      outstandingCount={computedOutstanding}
      completedCount={computedCompleted}
      backupRetentionDays={backupRetentionDays}
      backupRetentionNotice={backupRetentionNotice}
      lastForgetResult={lastForgetResult}
      roomPolicy={roomPolicy}
      roomExpiresAt={roomExpiresAt}
      loading={loading}
      promotingRoom={promotingRoom}
      renewingRoom={renewingRoom}
      roomLifecycleConflict={roomLifecycleConflict}
      errorMessage={errorMessage}
      announcement={announcement}
      hasOnRefreshDeletions={Boolean(onRefreshDeletions)}
      hasOnPromoteTemporaryRoom={Boolean(onPromoteTemporaryRoom)}
      hasOnRenewTemporaryRoom={Boolean(onRenewTemporaryRoom)}
      hasOnRefreshRoomPolicy={Boolean(onRefreshRoomPolicy)}
      promoteOpen={promoteOpen}
      confirmPromotionChecked={confirmPromotionChecked}
      enableDurableMemory={enableDurableMemory}
      retainedMemoryScope={retainedMemoryScope}
      audienceScope={audienceScope}
      retentionPolicy={retentionPolicy}
      promoteValidationError={promoteValidationError}
      onPromoteToggleRef={handlePromoteToggleRef}
      onPromoteAckRef={handlePromoteAckRef}
      onConflictRefreshRef={handleConflictRefreshRef}
      onRefreshDeletions={() => void onRefreshDeletions?.()}
      onTogglePromote={() => {
        if (promoteOpen) {
          closePromoteForm();
        } else {
          setConfirmPromotionChecked(false);
          setPromoteValidationError(null);
          setPromoteOpen(true);
        }
      }}
      onClosePromote={closePromoteForm}
      onConfirmPromotionChange={(checked) => {
        setConfirmPromotionChecked(checked);
        setPromoteValidationError(null);
      }}
      onEnableDurableMemoryChange={setEnableDurableMemory}
      onRetainedMemoryScopeChange={setRetainedMemoryScope}
      onAudienceScopeChange={setAudienceScope}
      onRetentionPolicyChange={setRetentionPolicy}
      onPromoteSubmit={handlePromoteSubmit}
      onRenew24h={() =>
        void onRenewTemporaryRoom?.({
          extend_hours: 24,
          expected_revision: roomRevision,
        })
      }
      onRefreshRoomPolicy={() => void onRefreshRoomPolicy?.()}
    />
  );
}
