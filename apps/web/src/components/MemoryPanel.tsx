import { useCallback, useEffect, useId, useRef, useState } from "react";
import type {
  CSSProperties,
  FormEvent,
  FormEventHandler,
  KeyboardEvent,
  KeyboardEventHandler,
} from "react";

export type PanelMemoryScope = "user_private" | "user_bot" | "room_shared" | "room_bot";
export type PanelResourceVisibility = "owner_private" | "room_shared" | "restricted" | "deleted";
export type PanelMemoryCaptureMethod =
  | "explicit_user_save"
  | "accepted_bot_suggestion"
  | "user_correction"
  | "bot_inferred";
export type PanelMemoryConfirmationStatus = "confirmed" | "inferred";
export type PanelMemoryLifecycleStatus =
  | "active"
  | "superseded"
  | "excluded"
  | "forgetting"
  | "forgotten";
export type PanelMemorySuggestionStatus = "pending" | "accepted" | "dismissed" | "expired";
export type PanelMemorySuggestionDecisionKind = "accept" | "dismiss";
export type PanelMemoryCaptureMode = "disabled" | "explicit_only" | "suggest_only";
export type PanelPrivacyExportFormat = "json" | "json_with_markdown";
export type PanelRoomKind = "persistent" | "temporary";
export type PanelServiceProviderKind = "portfolio" | "watchlist" | "market_data";

export interface PanelMemoryCitation {
  readonly citation_id: string;
  readonly memory_id: string;
  readonly visibility: PanelResourceVisibility;
  readonly version: number;
  readonly scope?: PanelMemoryScope;
  readonly owner_principal_id?: string | null;
  readonly subject?: string | null;
  readonly excerpt?: string | null;
  readonly origin_evidence_ref?: string | null;
  readonly confirmation_status?: PanelMemoryConfirmationStatus;
  readonly display_label: string;
  readonly redacted_reason?: string | null;
  readonly recorded_at?: string | null;
  readonly recalled_at: string;
}

export interface PanelMemoryItem {
  readonly memory_id: string;
  readonly owner_principal_id: string;
  readonly subject: string;
  readonly content: string;
  readonly scope: PanelMemoryScope;
  readonly visibility: PanelResourceVisibility;
  readonly author_principal_id: string;
  readonly origin_evidence_ref: string | null;
  readonly capture_method: PanelMemoryCaptureMethod;
  readonly confidence: number;
  readonly confirmation_status: PanelMemoryConfirmationStatus;
  readonly status: PanelMemoryLifecycleStatus;
  readonly excluded_from_recall: boolean;
  readonly version: number;
  readonly revision: number;
  readonly policy_version: number;
  readonly supersedes_memory_id: string | null;
  readonly superseded_by_memory_id: string | null;
  readonly room_id: string | null;
  readonly bot_id: string | null;
  readonly recall_count?: number;
  readonly expires_at: string | null;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface PanelMemorySuggestion {
  readonly suggestion_id: string;
  readonly owner_principal_id: string;
  readonly proposing_bot_id: string;
  readonly proposing_bot_display_name: string;
  readonly room_id: string | null;
  readonly source_run_id: string;
  readonly origin_evidence_ref: string | null;
  readonly proposed_subject: string;
  readonly proposed_content: string;
  readonly proposed_scope: PanelMemoryScope;
  readonly confidence: number;
  readonly status: PanelMemorySuggestionStatus;
  readonly revision: number;
  readonly created_memory_id?: string | null;
  readonly expires_at?: string | null;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface PanelTemporaryRoomPrivacyRules {
  readonly default_ttl_hours: number;
  readonly renewable: boolean;
  readonly excluded_from_backups: true;
  readonly purge_target_minutes: number;
  readonly tombstone_retained: true;
  readonly survival_notice: string;
}

export interface PanelRoomPrivacyPolicy {
  readonly room_id: string;
  readonly room_kind: PanelRoomKind;
  readonly policy_version: number;
  readonly memory_capture_mode: PanelMemoryCaptureMode;
  readonly memory_recall_enabled: boolean;
  readonly allow_service_invocations: boolean;
  readonly allowed_service_providers: readonly PanelServiceProviderKind[];
  readonly default_disclosure_requires_approval: true;
  readonly local_only_processing: boolean;
  readonly paid_ai_disabled_in_v1: true;
  readonly temporary_room_rules?: PanelTemporaryRoomPrivacyRules;
  readonly updated_by_principal_id: string;
  readonly updated_at: string;
}

export interface PanelMemoryLineageEdge {
  readonly memory_id: string;
  readonly version: number;
  readonly supersedes_memory_id: string | null;
  readonly origin_evidence_ref: string | null;
  readonly recorded_at: string;
}

export interface PanelPrivacyExport {
  readonly export_id: string;
  readonly schema_version: "1.0";
  readonly owner_principal_id: string;
  readonly format: PanelPrivacyExportFormat;
  readonly exported_at: string;
  readonly memory_count: number;
  readonly items: readonly PanelMemoryItem[];
  readonly lineage: readonly PanelMemoryLineageEdge[];
  readonly markdown_companion: string | null;
  readonly excluded_forgotten_count: number;
  readonly vault_values_excluded: true;
}

export interface PanelMemoryCreateInput {
  readonly subject: string;
  readonly content: string;
  readonly scope: PanelMemoryScope;
  readonly room_id?: string | null;
  readonly bot_id?: string | null;
  readonly origin_evidence_ref?: string | null;
  readonly capture_method?: PanelMemoryCaptureMethod;
}

export interface PanelMemoryUpdateInput {
  readonly expected_revision: number;
  readonly excluded_from_recall?: boolean;
  readonly expires_at?: string | null;
  readonly scope?: PanelMemoryScope;
  readonly room_id?: string | null;
  readonly bot_id?: string | null;
  readonly visibility?: PanelResourceVisibility;
  readonly confirmation_status?: PanelMemoryConfirmationStatus;
}

export interface PanelMemoryCorrectInput {
  readonly expected_revision: number;
  readonly corrected_subject?: string;
  readonly corrected_content: string;
  readonly reason?: string | null;
}

export interface PanelMemorySuggestionDecisionInput {
  readonly decision: PanelMemorySuggestionDecisionKind;
  readonly expected_revision: number;
  readonly override_scope?: PanelMemoryScope;
  readonly override_subject?: string;
  readonly override_content?: string;
}

export interface PanelPrivacyExportInput {
  readonly format: PanelPrivacyExportFormat;
  readonly scopes?: PanelMemoryScope[];
  readonly include_superseded?: boolean;
  readonly include_excluded?: boolean;
}

export interface PanelRoomPrivacyPolicyUpdateInput {
  readonly expected_policy_version: number;
  readonly memory_capture_mode: PanelMemoryCaptureMode;
  readonly memory_recall_enabled: boolean;
  readonly allow_service_invocations: boolean;
  readonly allowed_service_providers: PanelServiceProviderKind[];
  readonly local_only_processing?: boolean;
}

export interface PanelMemoryNamedOption {
  readonly id: string;
  readonly label: string;
}

export interface PanelMemoryConflictNotice {
  readonly code: string;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export interface MemoryCitationChipProps {
  readonly citation: PanelMemoryCitation;
  readonly defaultExpanded?: boolean;
}

export interface MemoryPanelProps {
  readonly memories: readonly PanelMemoryItem[];
  readonly selectedMemoryId?: string | null;
  readonly suggestions?: readonly PanelMemorySuggestion[];
  readonly roomPrivacyPolicy?: PanelRoomPrivacyPolicy | null;
  readonly activeRoomId?: string | null;
  readonly availableBots?: readonly PanelMemoryNamedOption[];
  readonly availableRooms?: readonly PanelMemoryNamedOption[];
  readonly scopeFilter?: PanelMemoryScope | "all";
  readonly confirmationFilter?: PanelMemoryConfirmationStatus | "all";
  readonly includeSuperseded?: boolean;
  readonly includeExcluded?: boolean;
  readonly searchQuery?: string;
  readonly loading?: boolean;
  readonly creating?: boolean;
  readonly exporting?: boolean;
  readonly updatingPolicy?: boolean;
  readonly busyMemoryIds?: ReadonlySet<string>;
  readonly busySuggestionIds?: ReadonlySet<string>;
  readonly errorMessage?: string | null;
  readonly conflictByMemoryId?: Readonly<Record<string, PanelMemoryConflictNotice>>;
  readonly conflictBySuggestionId?: Readonly<Record<string, PanelMemoryConflictNotice>>;
  readonly policyConflict?: PanelMemoryConflictNotice | null;
  readonly lastExport?: PanelPrivacyExport | null;
  readonly announcement?: string | null;
  readonly onSelectMemory?: (memoryId: string) => void;
  readonly onInspectMemory?: (memoryId: string) => Promise<unknown> | void;
  readonly onScopeFilterChange?: (scope: PanelMemoryScope | "all") => void;
  readonly onConfirmationFilterChange?: (status: PanelMemoryConfirmationStatus | "all") => void;
  readonly onIncludeSupersededChange?: (value: boolean) => void;
  readonly onIncludeExcludedChange?: (value: boolean) => void;
  readonly onSearchQueryChange?: (query: string) => void;
  readonly onSaveMemory?: (request: PanelMemoryCreateInput) => Promise<unknown> | void;
  readonly onUpdateMemory?: (
    memoryId: string,
    request: PanelMemoryUpdateInput,
  ) => Promise<unknown> | void;
  readonly onCorrectMemory?: (
    memoryId: string,
    request: PanelMemoryCorrectInput,
  ) => Promise<unknown> | void;
  readonly onForgetMemory?: (
    memoryId: string,
    options?: { readonly expected_revision?: number },
  ) => Promise<unknown> | void;
  readonly onDecideSuggestion?: (
    suggestionId: string,
    request: PanelMemorySuggestionDecisionInput,
  ) => Promise<unknown> | void;
  readonly onExportMemories?: (request: PanelPrivacyExportInput) => Promise<unknown> | void;
  readonly onClearExport?: () => void;
  readonly onUpdateRoomPrivacyPolicy?: (
    request: PanelRoomPrivacyPolicyUpdateInput,
  ) => Promise<unknown> | void;
  readonly onRefreshMemory?: (memoryId: string) => Promise<unknown> | void;
  readonly onRefreshSuggestion?: (suggestionId: string) => Promise<unknown> | void;
  readonly onRefreshPolicy?: () => Promise<unknown> | void;
  readonly onRefreshAll?: () => Promise<unknown> | void;
}

const SCOPE_LABELS: Readonly<Record<PanelMemoryScope, string>> = {
  user_private: "User private",
  user_bot: "User + bot",
  room_shared: "Room shared",
  room_bot: "Room + bot",
};

const SCOPE_DESCRIPTIONS: Readonly<Record<PanelMemoryScope, string>> = {
  user_private: "Private to you across authorized contexts; never shared with other people.",
  user_bot: "Scoped to you and one specific bot.",
  room_shared: "Shared within one room with authorized room participants.",
  room_bot: "Scoped to one bot inside one specific room.",
};

const CAPTURE_MODE_LABELS: Readonly<Record<PanelMemoryCaptureMode, string>> = {
  disabled: "Capture: Disabled (no durable saves)",
  explicit_only: "Capture: Explicit save only",
  suggest_only: 'Capture: Bot "Remember this?" suggestions',
};

const CAPTURE_METHOD_LABELS: Readonly<Record<PanelMemoryCaptureMethod, string>> = {
  explicit_user_save: "Explicit user save",
  accepted_bot_suggestion: "Accepted bot suggestion",
  user_correction: "User correction",
  bot_inferred: "Bot inferred",
};

const CONFIRMATION_LABELS: Readonly<Record<PanelMemoryConfirmationStatus, string>> = {
  confirmed: "User-confirmed",
  inferred: "Bot-inferred",
};

const LIFECYCLE_LABELS: Readonly<Record<PanelMemoryLifecycleStatus, string>> = {
  active: "Active",
  superseded: "Superseded",
  excluded: "Excluded from recall",
  forgetting: "Forgetting",
  forgotten: "Forgotten",
};

const SUGGESTION_STATUS_LABELS: Readonly<Record<PanelMemorySuggestionStatus, string>> = {
  pending: "Inferred · Awaiting your confirmation",
  accepted: "Accepted into saved memory",
  dismissed: "Dismissed",
  expired: "Expired",
};

const IDENTIFIER_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;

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

const ACTION_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "var(--nw-space-sm)",
  alignItems: "center",
  minWidth: 0,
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

const POLICY_BANNER_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-rail-bg)",
  borderTop: "1px solid var(--nw-hairline-amber)",
  borderRight: "1px solid var(--nw-hairline-amber)",
  borderBottom: "1px solid var(--nw-hairline-amber)",
  borderLeft: "3px solid var(--nw-amber)",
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
  borderWidth: "1px",
  borderStyle: "solid",
  borderColor: "var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 12px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const DANGER_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-dissent-tint)",
  color: "var(--nw-dissent-red)",
  border: "1px solid var(--nw-dissent-red)",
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

const TEXTAREA_STYLE: CSSProperties = {
  ...INPUT_STYLE,
  minHeight: "76px",
  resize: "vertical",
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
  gap: "var(--nw-space-xs)",
  minWidth: 0,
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

const CODE_PREVIEW_STYLE: CSSProperties = {
  margin: 0,
  padding: "var(--nw-space-sm)",
  backgroundColor: "var(--nw-input-bg)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  color: "var(--nw-bone)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-data)",
  whiteSpace: "pre-wrap",
  overflowWrap: "anywhere",
  maxHeight: "220px",
  overflowY: "auto",
};

function confirmationBadgeStyle(status: PanelMemoryConfirmationStatus): CSSProperties {
  if (status === "confirmed") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-positive-green)",
      color: "var(--nw-positive-green)",
    };
  }
  return {
    ...BADGE_BASE_STYLE,
    borderColor: "var(--nw-amber)",
    color: "var(--nw-amber)",
  };
}

function lifecycleBadgeStyle(
  status: PanelMemoryLifecycleStatus,
  excludedFromRecall: boolean,
): CSSProperties {
  if (excludedFromRecall || status === "excluded") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-amber)",
      color: "var(--nw-amber)",
    };
  }
  if (status === "active") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-positive-green)",
      color: "var(--nw-positive-green)",
    };
  }
  if (status === "forgetting" || status === "forgotten") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-dissent-red)",
      color: "var(--nw-dissent-red)",
    };
  }
  return {
    ...BADGE_BASE_STYLE,
    borderColor: "var(--nw-system-blue)",
    color: "var(--nw-system-blue)",
  };
}

function scopeBadgeStyle(scope: PanelMemoryScope): CSSProperties {
  if (scope === "user_private" || scope === "user_bot") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-system-blue)",
      color: "var(--nw-system-blue)",
    };
  }
  return {
    ...BADGE_BASE_STYLE,
    borderColor: "var(--nw-amber)",
    color: "var(--nw-amber)",
  };
}

function buildLineageTrail(
  selected: PanelMemoryItem,
  allMemories: readonly PanelMemoryItem[],
): readonly PanelMemoryItem[] {
  const byId = new Map(allMemories.map((item) => [item.memory_id, item]));
  const ancestors: PanelMemoryItem[] = [];
  const visited = new Set<string>([selected.memory_id]);

  let currentPredecessorId = selected.supersedes_memory_id;
  while (currentPredecessorId && !visited.has(currentPredecessorId)) {
    const found = byId.get(currentPredecessorId);
    if (!found) {
      break;
    }
    visited.add(found.memory_id);
    ancestors.unshift(found);
    currentPredecessorId = found.supersedes_memory_id;
  }

  const descendants: PanelMemoryItem[] = [];
  let currentSuccessorId = selected.superseded_by_memory_id;
  while (currentSuccessorId && !visited.has(currentSuccessorId)) {
    const found = byId.get(currentSuccessorId);
    if (!found) {
      break;
    }
    visited.add(found.memory_id);
    descendants.push(found);
    currentSuccessorId = found.superseded_by_memory_id;
  }

  return [...ancestors, selected, ...descendants];
}

export interface MemoryCitationChipViewProps {
  readonly panelId: string;
  readonly citation: PanelMemoryCitation;
  readonly expanded: boolean;
  readonly onButtonRef: (element: HTMLButtonElement | null) => void;
  readonly onToggle: () => void;
  readonly onKeyDown: KeyboardEventHandler<HTMLElement>;
}

export function MemoryCitationChipView({
  panelId,
  citation,
  expanded,
  onButtonRef,
  onToggle,
  onKeyDown,
}: MemoryCitationChipViewProps) {
  if (citation.visibility === "restricted" || citation.visibility === "deleted") {
    const opaqueLabel =
      citation.visibility === "restricted" ? "Restricted reference" : "Deleted reference";
    return (
      <span
        data-testid={`memory-citation-${citation.citation_id}`}
        data-visibility={citation.visibility}
        aria-label={opaqueLabel}
        style={{
          ...BADGE_BASE_STYLE,
          borderColor:
            citation.visibility === "deleted" ? "var(--nw-dissent-red)" : "var(--nw-dim)",
          color: citation.visibility === "deleted" ? "var(--nw-dissent-red)" : "var(--nw-dim)",
          maxWidth: "100%",
          overflowWrap: "anywhere",
        }}
      >
        {opaqueLabel}
      </span>
    );
  }

  const scopeLabel = citation.scope ? SCOPE_LABELS[citation.scope] : "Authorized memory";
  const confirmationLabel = citation.confirmation_status
    ? CONFIRMATION_LABELS[citation.confirmation_status]
    : null;

  return (
    <div
      data-testid={`memory-citation-${citation.citation_id}`}
      data-visibility={citation.visibility}
      style={{
        display: "inline-flex",
        flexDirection: "column",
        gap: "var(--nw-space-xs)",
        maxWidth: "100%",
        minWidth: 0,
        boxSizing: "border-box",
        overflowWrap: "anywhere",
      }}
      onKeyDown={onKeyDown}
    >
      <button
        ref={onButtonRef}
        type="button"
        aria-expanded={expanded}
        aria-controls={expanded ? panelId : undefined}
        onClick={onToggle}
        style={{
          display: "inline-flex",
          flexWrap: "wrap",
          alignItems: "center",
          gap: "6px",
          padding: "4px 8px",
          minHeight: "32px",
          backgroundColor: "var(--nw-rail-bg)",
          color: "var(--nw-bone)",
          border: expanded
            ? "1px solid var(--nw-amber)"
            : "1px solid var(--nw-hairline-amber)",
          borderRadius: "var(--nw-radius)",
          fontFamily: "var(--nw-font-mono)",
          fontSize: "var(--nw-size-note)",
          textAlign: "left",
          cursor: "pointer",
          maxWidth: "100%",
          overflowWrap: "anywhere",
        }}
      >
        <span style={{ color: "var(--nw-amber)" }}>Memory ·</span>
        <span>{citation.display_label}</span>
        <span style={{ color: "var(--nw-dim)" }}>v{citation.version}</span>
        {confirmationLabel ? (
          <span style={{ color: "var(--nw-dim)" }}>· {confirmationLabel}</span>
        ) : null}
      </button>

      {expanded ? (
        <div
          id={panelId}
          role="region"
          aria-label={`Memory citation details for ${citation.display_label}`}
          style={{
            ...CARD_STYLE,
            backgroundColor: "var(--nw-rail-bg)",
            borderColor: "var(--nw-hairline-amber)",
            padding: "var(--nw-space-sm) var(--nw-space-md)",
          }}
        >
          <dl style={DL_STYLE}>
            {citation.subject ? (
              <div>
                <dt style={DT_STYLE}>Subject</dt>
                <dd style={DD_STYLE}>{citation.subject}</dd>
              </div>
            ) : null}
            {citation.excerpt ? (
              <div>
                <dt style={DT_STYLE}>Excerpt</dt>
                <dd style={DD_STYLE}>{citation.excerpt}</dd>
              </div>
            ) : null}
            <div>
              <dt style={DT_STYLE}>Origin evidence</dt>
              <dd style={DD_STYLE}>{citation.origin_evidence_ref ?? "None recorded"}</dd>
            </div>
            <div>
              <dt style={DT_STYLE}>Owner</dt>
              <dd style={DD_STYLE}>{citation.owner_principal_id ?? "Authorized owner"}</dd>
            </div>
            <div>
              <dt style={DT_STYLE}>Scope</dt>
              <dd style={DD_STYLE}>{scopeLabel}</dd>
            </div>
            <div>
              <dt style={DT_STYLE}>Version</dt>
              <dd style={DD_STYLE}>
                v{citation.version}
                {confirmationLabel ? ` · ${confirmationLabel}` : ""}
              </dd>
            </div>
            <div>
              <dt style={DT_STYLE}>Date</dt>
              <dd style={DD_STYLE}>
                {citation.recorded_at
                  ? `Recorded ${citation.recorded_at} · Recalled ${citation.recalled_at}`
                  : `Recalled ${citation.recalled_at}`}
              </dd>
            </div>
          </dl>
        </div>
      ) : null}
    </div>
  );
}

export function MemoryCitationChip({
  citation,
  defaultExpanded = false,
}: MemoryCitationChipProps) {
  const panelId = useId();
  const [expanded, setExpanded] = useState(defaultExpanded);
  const buttonRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    setExpanded(defaultExpanded);
  }, [citation.citation_id, defaultExpanded]);

  const handleKeyDown: KeyboardEventHandler<HTMLElement> = (event) => {
    if (event.key === "Escape" && expanded) {
      event.preventDefault();
      event.stopPropagation();
      setExpanded(false);
      buttonRef.current?.focus();
    }
  };

  return (
    <MemoryCitationChipView
      panelId={panelId}
      citation={citation}
      expanded={expanded}
      onButtonRef={(node) => {
        buttonRef.current = node;
      }}
      onToggle={() => setExpanded((prev) => !prev)}
      onKeyDown={handleKeyDown}
    />
  );
}

interface DraftTarget {
  readonly memoryId: string;
  readonly revision: number;
}

export interface MemoryPanelViewProps {
  readonly headingId: string;
  readonly saveFormId: string;
  readonly memories: readonly PanelMemoryItem[];
  readonly filteredMemories: readonly PanelMemoryItem[];
  readonly selectedMemory: PanelMemoryItem | null;
  readonly lineageTrail: readonly PanelMemoryItem[];
  readonly pendingSuggestions: readonly PanelMemorySuggestion[];
  readonly resolvedSuggestions: readonly PanelMemorySuggestion[];
  readonly roomPrivacyPolicy: PanelRoomPrivacyPolicy | null;
  readonly availableBots: readonly PanelMemoryNamedOption[];
  readonly availableRooms: readonly PanelMemoryNamedOption[];
  readonly scopeFilter: PanelMemoryScope | "all";
  readonly confirmationFilter: PanelMemoryConfirmationStatus | "all";
  readonly includeSuperseded: boolean;
  readonly includeExcluded: boolean;
  readonly searchQuery: string;
  readonly loading: boolean;
  readonly creating: boolean;
  readonly exporting: boolean;
  readonly updatingPolicy: boolean;
  readonly busyMemoryIds?: ReadonlySet<string>;
  readonly busySuggestionIds?: ReadonlySet<string>;
  readonly errorMessage: string | null;
  readonly conflictByMemoryId?: Readonly<Record<string, PanelMemoryConflictNotice>>;
  readonly conflictBySuggestionId?: Readonly<Record<string, PanelMemoryConflictNotice>>;
  readonly policyConflict: PanelMemoryConflictNotice | null;
  readonly lastExport: PanelPrivacyExport | null;
  readonly announcement: string | null;
  readonly hasOnRefreshAll: boolean;
  readonly hasOnSaveMemory: boolean;
  readonly hasOnUpdateMemory: boolean;
  readonly hasOnCorrectMemory: boolean;
  readonly hasOnForgetMemory: boolean;
  readonly hasOnDecideSuggestion: boolean;
  readonly hasOnExportMemories: boolean;
  readonly hasOnUpdateRoomPrivacyPolicy: boolean;
  readonly hasOnRefreshMemory: boolean;
  readonly hasOnRefreshSuggestion: boolean;
  readonly hasOnRefreshPolicy: boolean;
  readonly saveOpen: boolean;
  readonly saveSubject: string;
  readonly saveContent: string;
  readonly saveScope: PanelMemoryScope;
  readonly saveRoomId: string;
  readonly saveBotId: string;
  readonly saveOriginRef: string;
  readonly saveValidationError: string | null;
  readonly correctTarget: DraftTarget | null;
  readonly correctSubject: string;
  readonly correctContent: string;
  readonly correctReason: string;
  readonly correctValidationError: string | null;
  readonly forgetTarget: DraftTarget | null;
  readonly suggestionScopeOverrides: Readonly<Record<string, PanelMemoryScope>>;
  readonly exportIncludeSuperseded: boolean;
  readonly exportIncludeExcluded: boolean;
  readonly onSaveToggleRef: (element: HTMLButtonElement | null) => void;
  readonly onSaveSubjectRef: (element: HTMLInputElement | null) => void;
  readonly onCorrectToggleRef: (element: HTMLButtonElement | null) => void;
  readonly onCorrectContentRef: (element: HTMLTextAreaElement | null) => void;
  readonly onForgetToggleRef: (element: HTMLButtonElement | null) => void;
  readonly onForgetConfirmRef: (element: HTMLButtonElement | null) => void;
  readonly onMemoryConflictRefreshRef: (element: HTMLButtonElement | null) => void;
  readonly onPolicyConflictRefreshRef: (element: HTMLButtonElement | null) => void;
  readonly onMemoryItemRef: (memoryId: string, element: HTMLButtonElement | null) => void;
  readonly onRefreshAll: () => void;
  readonly onToggleSave: () => void;
  readonly onCloseSave: () => void;
  readonly onSaveSubjectChange: (value: string) => void;
  readonly onSaveContentChange: (value: string) => void;
  readonly onSaveScopeChange: (scope: PanelMemoryScope) => void;
  readonly onSaveRoomIdChange: (value: string) => void;
  readonly onSaveBotIdChange: (value: string) => void;
  readonly onSaveOriginRefChange: (value: string) => void;
  readonly onSaveSubmit: FormEventHandler<HTMLElement>;
  readonly onScopeFilterChange: (scope: PanelMemoryScope | "all") => void;
  readonly onConfirmationFilterChange: (status: PanelMemoryConfirmationStatus | "all") => void;
  readonly onIncludeSupersededChange: (value: boolean) => void;
  readonly onIncludeExcludedChange: (value: boolean) => void;
  readonly onSearchQueryChange: (value: string) => void;
  readonly onSelectMemoryItem: (memoryId: string) => void;
  readonly onMemoryListKeyDown: (index: number) => KeyboardEventHandler<HTMLButtonElement>;
  readonly onToggleExclude: (memory: PanelMemoryItem) => void;
  readonly onConfirmInferred: (memory: PanelMemoryItem) => void;
  readonly onToggleCorrect: (memory: PanelMemoryItem) => void;
  readonly onCloseCorrect: () => void;
  readonly onCorrectSubjectChange: (value: string) => void;
  readonly onCorrectContentChange: (value: string) => void;
  readonly onCorrectReasonChange: (value: string) => void;
  readonly onCorrectSubmit: (memory: PanelMemoryItem) => FormEventHandler<HTMLElement>;
  readonly onToggleForget: (memory: PanelMemoryItem) => void;
  readonly onCloseForget: () => void;
  readonly onForgetConfirm: (memory: PanelMemoryItem) => void;
  readonly onRefreshSelectedMemory: (memoryId: string) => void;
  readonly onSuggestionScopeOverrideChange: (
    suggestionId: string,
    scope: PanelMemoryScope,
  ) => void;
  readonly onAcceptSuggestion: (suggestion: PanelMemorySuggestion) => void;
  readonly onDismissSuggestion: (suggestion: PanelMemorySuggestion) => void;
  readonly onRefreshSuggestion: (suggestionId: string) => void;
  readonly onPolicyCaptureModeChange: (mode: PanelMemoryCaptureMode) => void;
  readonly onPolicyRecallToggle: () => void;
  readonly onRefreshPolicy: () => void;
  readonly onExportIncludeSupersededChange: (value: boolean) => void;
  readonly onExportIncludeExcludedChange: (value: boolean) => void;
  readonly onTriggerExport: (format: PanelPrivacyExportFormat) => void;
  readonly onClearExport?: () => void;
}

export function MemoryPanelView({
  headingId,
  saveFormId,
  memories,
  filteredMemories,
  selectedMemory,
  lineageTrail,
  pendingSuggestions,
  resolvedSuggestions,
  roomPrivacyPolicy,
  availableBots,
  availableRooms,
  scopeFilter,
  confirmationFilter,
  includeSuperseded,
  includeExcluded,
  searchQuery,
  loading,
  creating,
  exporting,
  updatingPolicy,
  busyMemoryIds,
  busySuggestionIds,
  errorMessage,
  conflictByMemoryId,
  conflictBySuggestionId,
  policyConflict,
  lastExport,
  announcement,
  hasOnRefreshAll,
  hasOnSaveMemory,
  hasOnUpdateMemory,
  hasOnCorrectMemory,
  hasOnForgetMemory,
  hasOnDecideSuggestion,
  hasOnExportMemories,
  hasOnUpdateRoomPrivacyPolicy,
  hasOnRefreshMemory,
  hasOnRefreshSuggestion,
  hasOnRefreshPolicy,
  saveOpen,
  saveSubject,
  saveContent,
  saveScope,
  saveRoomId,
  saveBotId,
  saveOriginRef,
  saveValidationError,
  correctTarget,
  correctSubject,
  correctContent,
  correctReason,
  correctValidationError,
  forgetTarget,
  suggestionScopeOverrides,
  exportIncludeSuperseded,
  exportIncludeExcluded,
  onSaveToggleRef,
  onSaveSubjectRef,
  onCorrectToggleRef,
  onCorrectContentRef,
  onForgetToggleRef,
  onForgetConfirmRef,
  onMemoryConflictRefreshRef,
  onPolicyConflictRefreshRef,
  onMemoryItemRef,
  onRefreshAll,
  onToggleSave,
  onCloseSave,
  onSaveSubjectChange,
  onSaveContentChange,
  onSaveScopeChange,
  onSaveRoomIdChange,
  onSaveBotIdChange,
  onSaveOriginRefChange,
  onSaveSubmit,
  onScopeFilterChange,
  onConfirmationFilterChange,
  onIncludeSupersededChange,
  onIncludeExcludedChange,
  onSearchQueryChange,
  onSelectMemoryItem,
  onMemoryListKeyDown,
  onToggleExclude,
  onConfirmInferred,
  onToggleCorrect,
  onCloseCorrect,
  onCorrectSubjectChange,
  onCorrectContentChange,
  onCorrectReasonChange,
  onCorrectSubmit,
  onToggleForget,
  onCloseForget,
  onForgetConfirm,
  onRefreshSelectedMemory,
  onSuggestionScopeOverrideChange,
  onAcceptSuggestion,
  onDismissSuggestion,
  onRefreshSuggestion,
  onPolicyCaptureModeChange,
  onPolicyRecallToggle,
  onRefreshPolicy,
  onExportIncludeSupersededChange,
  onExportIncludeExcludedChange,
  onTriggerExport,
  onClearExport,
}: MemoryPanelViewProps) {
  const selectedBusy = selectedMemory
    ? (busyMemoryIds?.has(selectedMemory.memory_id) ?? false)
    : false;
  const selectedConflict = selectedMemory
    ? (conflictByMemoryId?.[selectedMemory.memory_id] ?? null)
    : null;
  const isForgotten =
    selectedMemory?.status === "forgotten" || selectedMemory?.status === "forgetting";
  const correctOpen = Boolean(
    selectedMemory &&
      correctTarget &&
      correctTarget.memoryId === selectedMemory.memory_id &&
      correctTarget.revision === selectedMemory.revision &&
      selectedMemory.status !== "superseded" &&
      !isForgotten &&
      !selectedConflict,
  );
  const forgetOpen = Boolean(
    selectedMemory &&
      forgetTarget &&
      forgetTarget.memoryId === selectedMemory.memory_id &&
      forgetTarget.revision === selectedMemory.revision &&
      !isForgotten &&
      !selectedConflict,
  );

  const needsRoom = saveScope === "room_shared" || saveScope === "room_bot";
  const needsBot = saveScope === "user_bot" || saveScope === "room_bot";

  return (
    <section aria-labelledby={headingId} style={SECTION_STYLE} data-testid="memory-panel">
      <div style={HEADER_STYLE}>
        <div style={{ minWidth: 0 }}>
          <h2 id={headingId} style={TITLE_STYLE}>
            Memory Inspector &amp; Policy
          </h2>
          <p style={SUBTITLE_STYLE}>
            Explicit 4-scope memory · Authorized recall · Auditable provenance
          </p>
        </div>
        <div style={ACTION_ROW_STYLE}>
          {hasOnRefreshAll ? (
            <button
              type="button"
              style={SECONDARY_BUTTON_STYLE}
              onClick={onRefreshAll}
              disabled={loading}
            >
              Refresh
            </button>
          ) : null}
          {hasOnSaveMemory ? (
            <button
              ref={onSaveToggleRef}
              type="button"
              style={PRIMARY_BUTTON_STYLE}
              aria-expanded={saveOpen}
              aria-controls={saveFormId}
              onClick={onToggleSave}
            >
              {saveOpen ? "Close save form" : "Save memory"}
            </button>
          ) : null}
        </div>
      </div>

      <div aria-live="polite" role="status" style={SUBTITLE_STYLE}>
        {announcement ?? ""}
      </div>

      {errorMessage ? (
        <div role="alert" style={ALERT_STYLE}>
          <strong>Memory error:</strong> {errorMessage}
        </div>
      ) : null}

      {/* Active Capture & Recall Policy Banner */}
      <div
        role="region"
        aria-label="Active capture and recall policy"
        style={POLICY_BANNER_STYLE}
        data-testid="memory-policy-banner"
      >
        <div style={{ display: "flex", flexWrap: "wrap", justifyContent: "space-between", gap: "8px" }}>
          <strong style={{ color: "var(--nw-amber)" }}>Active capture &amp; recall policy</strong>
          <div style={ACTION_ROW_STYLE}>
            <span style={BADGE_BASE_STYLE}>
              {roomPrivacyPolicy
                ? CAPTURE_MODE_LABELS[roomPrivacyPolicy.memory_capture_mode]
                : "Capture: Explicit save only (default)"}
            </span>
            <span
              style={
                roomPrivacyPolicy?.memory_recall_enabled === false
                  ? { ...BADGE_BASE_STYLE, borderColor: "var(--nw-dissent-red)", color: "var(--nw-dissent-red)" }
                  : { ...BADGE_BASE_STYLE, borderColor: "var(--nw-positive-green)", color: "var(--nw-positive-green)" }
              }
            >
              {roomPrivacyPolicy?.memory_recall_enabled === false
                ? "Recall: Paused"
                : "Recall: Enabled"}
            </span>
            {roomPrivacyPolicy?.room_kind === "temporary" ? (
              <span
                style={{
                  ...BADGE_BASE_STYLE,
                  borderColor: "var(--nw-amber)",
                  color: "var(--nw-amber)",
                }}
              >
                Temporary room (24h default)
              </span>
            ) : null}
          </div>
        </div>

        <p style={{ margin: 0, color: "var(--nw-bone-2)", fontSize: "var(--nw-size-compact)" }}>
          {roomPrivacyPolicy
            ? roomPrivacyPolicy.room_kind === "temporary"
              ? "Temporary rooms default to disabled durable capture and are excluded from rolling backups unless explicitly promoted."
              : `Room ${roomPrivacyPolicy.room_id} policy v${roomPrivacyPolicy.policy_version} · Disclosure always requires owner approval · Paid AI disabled in v1.`
            : "No silent profile extraction: memories are only saved when you explicitly save them or accept a bot suggestion."}
        </p>

        {policyConflict ? (
          <div role="alert" style={ALERT_STYLE}>
            <strong>Policy conflict (HTTP 409 · {policyConflict.code}):</strong>{" "}
            <span>{policyConflict.detail}</span>
            {hasOnRefreshPolicy ? (
              <div>
                <button
                  ref={onPolicyConflictRefreshRef}
                  type="button"
                  style={PRIMARY_BUTTON_STYLE}
                  onClick={onRefreshPolicy}
                >
                  Refresh policy state
                </button>
              </div>
            ) : null}
          </div>
        ) : null}

        {roomPrivacyPolicy && hasOnUpdateRoomPrivacyPolicy ? (
          <div style={ACTION_ROW_STYLE}>
            <label style={{ display: "flex", alignItems: "center", gap: "6px" }}>
              <span style={DT_STYLE}>Capture mode</span>
              <select
                aria-label="Room memory capture mode"
                style={{ ...INPUT_STYLE, width: "auto" }}
                value={roomPrivacyPolicy.memory_capture_mode}
                disabled={updatingPolicy || Boolean(policyConflict)}
                onChange={(event) =>
                  onPolicyCaptureModeChange(event.target.value as PanelMemoryCaptureMode)
                }
              >
                <option value="disabled">Disabled</option>
                <option value="explicit_only">Explicit save only</option>
                <option value="suggest_only">Suggest only ("Remember this?")</option>
              </select>
            </label>
            <button
              type="button"
              style={SECONDARY_BUTTON_STYLE}
              disabled={updatingPolicy || Boolean(policyConflict)}
              onClick={onPolicyRecallToggle}
            >
              {roomPrivacyPolicy.memory_recall_enabled ? "Pause recall" : "Enable recall"}
            </button>
          </div>
        ) : null}
      </div>

      {/* Three-Layer Storage & Context Distinction */}
      <div
        role="region"
        aria-label="Storage and context boundaries"
        data-testid="memory-context-boundaries"
        style={{
          display: "grid",
          gridTemplateColumns: "repeat(auto-fit, minmax(min(100%, 200px), 1fr))",
          gap: "var(--nw-space-sm)",
          minWidth: 0,
        }}
      >
        <div style={CARD_STYLE}>
          <span style={BADGE_BASE_STYLE}>1 · Conversation history</span>
          <strong style={{ color: "var(--nw-bone)", fontSize: "var(--nw-size-compact)" }}>
            Room transcript &amp; dispatches
          </strong>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
            Retained independently per room. Forgetting a saved memory does not erase past
            conversation history.
          </p>
        </div>

        <div style={{ ...CARD_STYLE, borderColor: "var(--nw-hairline-amber)" }}>
          <span style={{ ...BADGE_BASE_STYLE, borderColor: "var(--nw-amber)", color: "var(--nw-amber)" }}>
            2 · Saved memory (4 scopes)
          </span>
          <strong style={{ color: "var(--nw-bone)", fontSize: "var(--nw-size-compact)" }}>
            User private · User + bot · Room shared · Room + bot
          </strong>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
            Durable facts you explicitly save or accept. Authorized before ranking, versioned on
            correction, and forgettable immediately.
          </p>
        </div>

        <div style={CARD_STYLE}>
          <span style={{ ...BADGE_BASE_STYLE, borderColor: "var(--nw-system-blue)", color: "var(--nw-system-blue)" }}>
            3 · run_local context
          </span>
          <strong style={{ color: "var(--nw-bone)", fontSize: "var(--nw-size-compact)" }}>
            Transient single-run scratchpad
          </strong>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
            Scoped strictly to one active run (<code>run_local</code>). Never persisted as durable
            memory and discarded when the run finishes.
          </p>
        </div>
      </div>

      {/* Explicit Save Memory Form */}
      {saveOpen ? (
        <form
          id={saveFormId}
          aria-label="Save explicit memory"
          style={CARD_STYLE}
          onSubmit={onSaveSubmit}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              onCloseSave();
            }
          }}
        >
          <h3 style={SUBHEAD_STYLE}>Save explicit memory</h3>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
            Saved facts are marked <strong>User-confirmed</strong> and bound to one of the four
            memory scopes.
          </p>

          {saveValidationError ? (
            <div role="alert" style={ALERT_STYLE}>
              {saveValidationError}
            </div>
          ) : null}

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Memory subject</span>
            <input
              ref={onSaveSubjectRef}
              type="text"
              style={INPUT_STYLE}
              value={saveSubject}
              placeholder="e.g. Single-name concentration cap preference"
              onChange={(event) => onSaveSubjectChange(event.target.value)}
            />
          </label>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Memory content</span>
            <textarea
              style={TEXTAREA_STYLE}
              value={saveContent}
              placeholder="Exact preference or fact to retain for authorized recall"
              onChange={(event) => onSaveContentChange(event.target.value)}
            />
          </label>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Memory scope</span>
            <select
              style={INPUT_STYLE}
              value={saveScope}
              onChange={(event) => onSaveScopeChange(event.target.value as PanelMemoryScope)}
            >
              <option value="user_private">User private (user_private)</option>
              <option value="user_bot">User + bot (user_bot)</option>
              <option value="room_shared">Room shared (room_shared)</option>
              <option value="room_bot">Room + bot (room_bot)</option>
            </select>
          </label>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
            {SCOPE_DESCRIPTIONS[saveScope]}
          </p>

          {needsRoom ? (
            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={DT_STYLE}>Room identifier</span>
              {availableRooms.length > 0 ? (
                <select
                  style={INPUT_STYLE}
                  value={saveRoomId}
                  onChange={(event) => onSaveRoomIdChange(event.target.value)}
                >
                  <option value="">Select room…</option>
                  {availableRooms.map((room) => (
                    <option key={room.id} value={room.id}>
                      {room.label} ({room.id})
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  type="text"
                  style={INPUT_STYLE}
                  value={saveRoomId}
                  placeholder="e.g. room_night_wire"
                  onChange={(event) => onSaveRoomIdChange(event.target.value)}
                />
              )}
            </label>
          ) : null}

          {needsBot ? (
            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={DT_STYLE}>Bot identifier</span>
              {availableBots.length > 0 ? (
                <select
                  style={INPUT_STYLE}
                  value={saveBotId}
                  onChange={(event) => onSaveBotIdChange(event.target.value)}
                >
                  <option value="">Select bot…</option>
                  {availableBots.map((bot) => (
                    <option key={bot.id} value={bot.id}>
                      {bot.label} ({bot.id})
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  type="text"
                  style={INPUT_STYLE}
                  value={saveBotId}
                  placeholder="e.g. bot_desk_wire"
                  onChange={(event) => onSaveBotIdChange(event.target.value)}
                />
              )}
            </label>
          ) : null}

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Optional origin evidence ref</span>
            <input
              type="text"
              style={INPUT_STYLE}
              value={saveOriginRef}
              placeholder="e.g. evd_filing_001 or ctb_0002"
              onChange={(event) => onSaveOriginRefChange(event.target.value)}
            />
          </label>

          <div style={ACTION_ROW_STYLE}>
            <button type="submit" style={PRIMARY_BUTTON_STYLE} disabled={creating}>
              {creating ? "Saving..." : "Save confirmed memory"}
            </button>
            <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onCloseSave}>
              Cancel
            </button>
          </div>
        </form>
      ) : null}

      {/* Bot "Remember this?" Suggestions */}
      <div
        role="region"
        aria-label='Bot "Remember this?" suggestions'
        style={CARD_STYLE}
        data-testid="memory-suggestions-section"
      >
        <div style={HEADER_STYLE}>
          <div style={{ minWidth: 0 }}>
            <h3 style={SUBHEAD_STYLE}>&ldquo;Remember this?&rdquo; Bot Suggestions</h3>
            <p style={SUBTITLE_STYLE}>
              Inferred proposals · Not saved or recalled until you accept
            </p>
          </div>
          <span
            style={
              pendingSuggestions.length > 0
                ? { ...BADGE_BASE_STYLE, borderColor: "var(--nw-amber)", color: "var(--nw-amber)" }
                : BADGE_BASE_STYLE
            }
          >
            {pendingSuggestions.length} pending
          </span>
        </div>

        {pendingSuggestions.length === 0 ? (
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
            No pending bot memory suggestions.
          </p>
        ) : (
          <ul style={LIST_STYLE}>
            {pendingSuggestions.map((suggestion) => {
              const busy = busySuggestionIds?.has(suggestion.suggestion_id) ?? false;
              const conflict = conflictBySuggestionId?.[suggestion.suggestion_id] ?? null;
              const selectedScope =
                suggestionScopeOverrides[suggestion.suggestion_id] ?? suggestion.proposed_scope;
              return (
                <li
                  key={suggestion.suggestion_id}
                  data-testid={`memory-suggestion-${suggestion.suggestion_id}`}
                  style={{
                    ...CARD_STYLE,
                    backgroundColor: "var(--nw-rail-bg)",
                    borderColor: "var(--nw-hairline-amber)",
                  }}
                >
                  <div style={ACTION_ROW_STYLE}>
                    <span style={confirmationBadgeStyle("inferred")}>
                      {SUGGESTION_STATUS_LABELS[suggestion.status]}
                    </span>
                    <span style={scopeBadgeStyle(suggestion.proposed_scope)}>
                      Proposed: {SCOPE_LABELS[suggestion.proposed_scope]}
                    </span>
                    <span style={BADGE_BASE_STYLE}>
                      Confidence {Math.round(suggestion.confidence * 100)}%
                    </span>
                  </div>

                  <strong style={{ color: "var(--nw-bone)" }}>
                    {suggestion.proposed_subject}
                  </strong>
                  <p style={{ margin: 0, color: "var(--nw-bone-2)", fontSize: "var(--nw-size-body)" }}>
                    {suggestion.proposed_content}
                  </p>
                  <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
                    Proposed by {suggestion.proposing_bot_display_name} ({suggestion.proposing_bot_id})
                    {suggestion.origin_evidence_ref
                      ? ` · Origin: ${suggestion.origin_evidence_ref}`
                      : ""}
                  </p>

                  {conflict ? (
                    <div role="alert" style={ALERT_STYLE}>
                      <strong>Suggestion conflict (HTTP 409 · {conflict.code}):</strong>{" "}
                      <span>{conflict.detail}</span>
                      {hasOnRefreshSuggestion ? (
                        <div>
                          <button
                            type="button"
                            style={PRIMARY_BUTTON_STYLE}
                            onClick={() => onRefreshSuggestion(suggestion.suggestion_id)}
                          >
                            Refresh suggestion
                          </button>
                        </div>
                      ) : null}
                    </div>
                  ) : null}

                  {hasOnDecideSuggestion ? (
                    <div style={ACTION_ROW_STYLE}>
                      <label style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                        <span style={DT_STYLE}>Save scope</span>
                        <select
                          aria-label={`Scope override for ${suggestion.proposed_subject}`}
                          style={{ ...INPUT_STYLE, width: "auto" }}
                          value={selectedScope}
                          disabled={busy || Boolean(conflict)}
                          onChange={(event) =>
                            onSuggestionScopeOverrideChange(
                              suggestion.suggestion_id,
                              event.target.value as PanelMemoryScope,
                            )
                          }
                        >
                          <option value="user_private">User private</option>
                          <option value="user_bot">User + bot</option>
                          <option value="room_shared">Room shared</option>
                          <option value="room_bot">Room + bot</option>
                        </select>
                      </label>
                      <button
                        type="button"
                        style={POSITIVE_BUTTON_STYLE}
                        disabled={busy || Boolean(conflict)}
                        onClick={() => onAcceptSuggestion(suggestion)}
                      >
                        Accept &amp; confirm
                      </button>
                      <button
                        type="button"
                        style={SECONDARY_BUTTON_STYLE}
                        disabled={busy || Boolean(conflict)}
                        onClick={() => onDismissSuggestion(suggestion)}
                      >
                        Dismiss
                      </button>
                    </div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}

        {resolvedSuggestions.length > 0 ? (
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
            Resolved suggestions: {resolvedSuggestions.length} (
            {resolvedSuggestions
              .map((item) => `${item.proposed_subject}: ${item.status}`)
              .join("; ")}
            )
          </p>
        ) : null}
      </div>

      {/* Filters & Search */}
      <div
        role="region"
        aria-label="Filter saved memories"
        style={{
          ...CARD_STYLE,
          backgroundColor: "var(--nw-rail-bg)",
        }}
      >
        <div
          style={{
            display: "grid",
            gridTemplateColumns: "repeat(auto-fit, minmax(min(100%, 160px), 1fr))",
            gap: "var(--nw-space-sm)",
            minWidth: 0,
          }}
        >
          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Scope filter</span>
            <select
              aria-label="Filter memories by scope"
              style={INPUT_STYLE}
              value={scopeFilter}
              onChange={(event) =>
                onScopeFilterChange(event.target.value as PanelMemoryScope | "all")
              }
            >
              <option value="all">All 4 scopes ({memories.length})</option>
              <option value="user_private">User private</option>
              <option value="user_bot">User + bot</option>
              <option value="room_shared">Room shared</option>
              <option value="room_bot">Room + bot</option>
            </select>
          </label>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Fact status</span>
            <select
              aria-label="Filter memories by confirmation status"
              style={INPUT_STYLE}
              value={confirmationFilter}
              onChange={(event) =>
                onConfirmationFilterChange(
                  event.target.value as PanelMemoryConfirmationStatus | "all",
                )
              }
            >
              <option value="all">Confirmed &amp; inferred</option>
              <option value="confirmed">User-confirmed only</option>
              <option value="inferred">Bot-inferred only</option>
            </select>
          </label>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Search memories</span>
            <input
              type="search"
              aria-label="Search saved memories"
              style={INPUT_STYLE}
              value={searchQuery}
              placeholder="Subject or content…"
              onChange={(event) => onSearchQueryChange(event.target.value)}
            />
          </label>
        </div>

        <div style={ACTION_ROW_STYLE}>
          <label style={{ display: "flex", alignItems: "center", gap: "6px", cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={includeSuperseded}
              onChange={(event) => onIncludeSupersededChange(event.target.checked)}
            />
            <span style={{ fontSize: "var(--nw-size-compact)" }}>
              Show superseded versions (lineage)
            </span>
          </label>
          <label style={{ display: "flex", alignItems: "center", gap: "6px", cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={includeExcluded}
              onChange={(event) => onIncludeExcludedChange(event.target.checked)}
            />
            <span style={{ fontSize: "var(--nw-size-compact)" }}>Show excluded from recall</span>
          </label>
        </div>
      </div>

      {/* Saved Memories List & Selected Inspector */}
      {loading && memories.length === 0 ? (
        <p style={{ margin: 0, color: "var(--nw-dim)" }}>Loading saved memories...</p>
      ) : filteredMemories.length === 0 ? (
        <div style={CARD_STYLE}>
          <p style={{ margin: 0, color: "var(--nw-bone)" }}>
            No saved memories match the current filter.
          </p>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
            Use &ldquo;Save memory&rdquo; to explicitly record a preference or adjust filters above.
          </p>
        </div>
      ) : (
        <div
          style={{
            display: "flex",
            flexDirection: "column",
            gap: "var(--nw-space-md)",
            minWidth: 0,
          }}
        >
          <div role="region" aria-label="Saved memories list" style={{ minWidth: 0 }}>
            <ul style={LIST_STYLE}>
              {filteredMemories.map((memory, index) => {
                const isSelected = selectedMemory?.memory_id === memory.memory_id;
                return (
                  <li key={memory.memory_id} style={{ minWidth: 0 }}>
                    <button
                      ref={(node) => onMemoryItemRef(memory.memory_id, node)}
                      type="button"
                      aria-current={isSelected ? "true" : undefined}
                      onClick={() => onSelectMemoryItem(memory.memory_id)}
                      onKeyDown={onMemoryListKeyDown(index)}
                      style={{
                        width: "100%",
                        textAlign: "left",
                        padding: "var(--nw-space-sm) var(--nw-space-md)",
                        backgroundColor: isSelected
                          ? "var(--nw-agent-selected-bg)"
                          : "var(--nw-card-bg)",
                        color: "var(--nw-bone)",
                        border: isSelected
                          ? "1px solid var(--nw-hairline-amber)"
                          : "1px solid var(--nw-hairline)",
                        borderRadius: "var(--nw-radius)",
                        display: "flex",
                        flexDirection: "column",
                        gap: "6px",
                        cursor: "pointer",
                        minWidth: 0,
                        overflowWrap: "anywhere",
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
                        <strong style={{ color: "var(--nw-bone)" }}>{memory.subject}</strong>
                        <span style={BADGE_BASE_STYLE}>v{memory.version}</span>
                      </div>
                      <div style={ACTION_ROW_STYLE}>
                        <span style={scopeBadgeStyle(memory.scope)}>
                          {SCOPE_LABELS[memory.scope]}
                        </span>
                        <span style={confirmationBadgeStyle(memory.confirmation_status)}>
                          {CONFIRMATION_LABELS[memory.confirmation_status]}
                        </span>
                        <span
                          style={lifecycleBadgeStyle(memory.status, memory.excluded_from_recall)}
                        >
                          {memory.excluded_from_recall
                            ? "Excluded from recall"
                            : LIFECYCLE_LABELS[memory.status]}
                        </span>
                      </div>
                    </button>
                  </li>
                );
              })}
            </ul>
          </div>

          {selectedMemory ? (
            <article
              aria-label={`Memory details for ${selectedMemory.subject}`}
              style={CARD_STYLE}
              data-testid="memory-detail-card"
            >
              <div style={HEADER_STYLE}>
                <div style={{ minWidth: 0 }}>
                  <h3 style={SUBHEAD_STYLE}>{selectedMemory.subject}</h3>
                  <p style={SUBTITLE_STYLE}>
                    {selectedMemory.memory_id} · Version v{selectedMemory.version} · Revision{" "}
                    {selectedMemory.revision}
                  </p>
                </div>
                <div style={ACTION_ROW_STYLE}>
                  <span style={scopeBadgeStyle(selectedMemory.scope)}>
                    {SCOPE_LABELS[selectedMemory.scope]}
                  </span>
                  <span style={confirmationBadgeStyle(selectedMemory.confirmation_status)}>
                    {CONFIRMATION_LABELS[selectedMemory.confirmation_status]}
                  </span>
                  <span
                    style={lifecycleBadgeStyle(
                      selectedMemory.status,
                      selectedMemory.excluded_from_recall,
                    )}
                  >
                    {selectedMemory.excluded_from_recall
                      ? "Excluded from recall"
                      : LIFECYCLE_LABELS[selectedMemory.status]}
                  </span>
                </div>
              </div>

              {selectedConflict ? (
                <div role="alert" style={ALERT_STYLE}>
                  <strong>Memory conflict (HTTP 409 · {selectedConflict.code}):</strong>{" "}
                  <span>{selectedConflict.detail}</span>
                  {hasOnRefreshMemory ? (
                    <div>
                      <button
                        ref={onMemoryConflictRefreshRef}
                        type="button"
                        style={PRIMARY_BUTTON_STYLE}
                        onClick={() => onRefreshSelectedMemory(selectedMemory.memory_id)}
                      >
                        Refresh memory state
                      </button>
                    </div>
                  ) : null}
                </div>
              ) : null}

              <blockquote
                style={{
                  margin: 0,
                  padding: "var(--nw-space-md)",
                  backgroundColor: "var(--nw-rail-bg)",
                  borderLeft: "3px solid var(--nw-amber)",
                  borderTop: "1px solid var(--nw-hairline)",
                  borderRight: "1px solid var(--nw-hairline)",
                  borderBottom: "1px solid var(--nw-hairline)",
                  color: "var(--nw-bone)",
                  fontFamily: "var(--nw-font-editorial)",
                  lineHeight: 1.55,
                  whiteSpace: "pre-wrap",
                  overflowWrap: "anywhere",
                }}
              >
                {selectedMemory.content}
              </blockquote>

              <dl style={DL_STYLE}>
                <div>
                  <dt style={DT_STYLE}>Scope &amp; boundary</dt>
                  <dd style={DD_STYLE}>
                    {SCOPE_LABELS[selectedMemory.scope]}
                    {selectedMemory.room_id ? ` · Room: ${selectedMemory.room_id}` : ""}
                    {selectedMemory.bot_id ? ` · Bot: ${selectedMemory.bot_id}` : ""}
                  </dd>
                </div>
                <div>
                  <dt style={DT_STYLE}>Provenance &amp; capture</dt>
                  <dd style={DD_STYLE}>
                    {CAPTURE_METHOD_LABELS[selectedMemory.capture_method]} ·{" "}
                    {CONFIRMATION_LABELS[selectedMemory.confirmation_status]} (confidence{" "}
                    {Math.round(selectedMemory.confidence * 100)}%)
                  </dd>
                </div>
                <div>
                  <dt style={DT_STYLE}>Origin evidence</dt>
                  <dd style={DD_STYLE}>
                    {selectedMemory.origin_evidence_ref ?? "None recorded"} · Owner:{" "}
                    {selectedMemory.owner_principal_id} · Author:{" "}
                    {selectedMemory.author_principal_id}
                  </dd>
                </div>
                <div>
                  <dt style={DT_STYLE}>Timestamps &amp; recall</dt>
                  <dd style={DD_STYLE}>
                    Recorded {selectedMemory.created_at} · Updated {selectedMemory.updated_at}
                    {selectedMemory.expires_at ? ` · Expires ${selectedMemory.expires_at}` : ""}
                    {selectedMemory.recall_count !== undefined
                      ? ` · Recalled ${selectedMemory.recall_count} times`
                      : ""}
                  </dd>
                </div>
              </dl>

              {/* Supersession Lineage Inspector */}
              <div
                role="region"
                aria-label="Supersession lineage"
                data-testid="memory-lineage-section"
                style={{
                  ...CARD_STYLE,
                  backgroundColor: "var(--nw-rail-bg)",
                }}
              >
                <span style={DT_STYLE}>Supersession lineage</span>
                {lineageTrail.length > 1 ||
                selectedMemory.supersedes_memory_id ||
                selectedMemory.superseded_by_memory_id ? (
                  <ol
                    style={{
                      margin: 0,
                      paddingLeft: "18px",
                      display: "flex",
                      flexDirection: "column",
                      gap: "6px",
                    }}
                  >
                    {selectedMemory.supersedes_memory_id &&
                    !lineageTrail.some(
                      (item) => item.memory_id === selectedMemory.supersedes_memory_id,
                    ) ? (
                      <li style={{ color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
                        Prior version: {selectedMemory.supersedes_memory_id} (superseded)
                      </li>
                    ) : null}
                    {lineageTrail.map((versionItem) => {
                      const isCurrentSelected = versionItem.memory_id === selectedMemory.memory_id;
                      return (
                        <li
                          key={versionItem.memory_id}
                          style={{ fontSize: "var(--nw-size-compact)" }}
                        >
                          <button
                            type="button"
                            onClick={() => onSelectMemoryItem(versionItem.memory_id)}
                            aria-current={isCurrentSelected ? "step" : undefined}
                            style={{
                              ...SECONDARY_BUTTON_STYLE,
                              minHeight: "28px",
                              padding: "4px 8px",
                              borderColor: isCurrentSelected
                                ? "var(--nw-amber)"
                                : "var(--nw-hairline)",
                              color: isCurrentSelected ? "var(--nw-amber)" : "var(--nw-bone)",
                              textTransform: "none",
                            }}
                          >
                            v{versionItem.version} · {versionItem.memory_id} ·{" "}
                            {LIFECYCLE_LABELS[versionItem.status]}
                            {isCurrentSelected ? " (inspecting)" : ""}
                          </button>
                        </li>
                      );
                    })}
                    {selectedMemory.superseded_by_memory_id &&
                    !lineageTrail.some(
                      (item) => item.memory_id === selectedMemory.superseded_by_memory_id,
                    ) ? (
                      <li style={{ color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
                        Superseded by: {selectedMemory.superseded_by_memory_id}
                      </li>
                    ) : null}
                  </ol>
                ) : (
                  <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
                    Original version (v{selectedMemory.version}) · No superseding corrections yet.
                  </p>
                )}
              </div>

              {/* Memory Action Buttons */}
              <div style={ACTION_ROW_STYLE}>
                {hasOnUpdateMemory && !isForgotten && selectedMemory.status !== "superseded" ? (
                  <>
                    <button
                      type="button"
                      style={SECONDARY_BUTTON_STYLE}
                      disabled={selectedBusy || Boolean(selectedConflict)}
                      onClick={() => onToggleExclude(selectedMemory)}
                    >
                      {selectedMemory.excluded_from_recall
                        ? "Re-include in recall"
                        : "Exclude from recall"}
                    </button>
                    {selectedMemory.confirmation_status === "inferred" ? (
                      <button
                        type="button"
                        style={POSITIVE_BUTTON_STYLE}
                        disabled={selectedBusy || Boolean(selectedConflict)}
                        onClick={() => onConfirmInferred(selectedMemory)}
                      >
                        Confirm fact
                      </button>
                    ) : null}
                  </>
                ) : null}

                {hasOnCorrectMemory && !isForgotten && selectedMemory.status !== "superseded" ? (
                  <button
                    ref={onCorrectToggleRef}
                    type="button"
                    data-memory-id={selectedMemory.memory_id}
                    style={SECONDARY_BUTTON_STYLE}
                    aria-expanded={correctOpen}
                    disabled={selectedBusy || Boolean(selectedConflict)}
                    onClick={() => onToggleCorrect(selectedMemory)}
                  >
                    {correctOpen ? "Close correction" : "Correct memory"}
                  </button>
                ) : null}

                {hasOnForgetMemory && !isForgotten ? (
                  <button
                    ref={onForgetToggleRef}
                    type="button"
                    data-memory-id={selectedMemory.memory_id}
                    style={DANGER_BUTTON_STYLE}
                    aria-expanded={forgetOpen}
                    disabled={selectedBusy || Boolean(selectedConflict)}
                    onClick={() => onToggleForget(selectedMemory)}
                  >
                    Forget memory
                  </button>
                ) : null}
              </div>

              {/* Non-Destructive Correction Form */}
              {correctOpen ? (
                <form
                  aria-label="Correct saved memory"
                  style={{
                    ...CARD_STYLE,
                    backgroundColor: "var(--nw-rail-bg)",
                    borderColor: "var(--nw-hairline-amber)",
                  }}
                  onSubmit={onCorrectSubmit(selectedMemory)}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      event.preventDefault();
                      event.stopPropagation();
                      onCloseCorrect();
                    }
                  }}
                >
                  <h4 style={{ ...SUBHEAD_STYLE, fontSize: "var(--nw-size-ui-base)" }}>
                    Create corrected version (preserves v{selectedMemory.version} lineage)
                  </h4>
                  {correctValidationError ? (
                    <div role="alert" style={ALERT_STYLE}>
                      {correctValidationError}
                    </div>
                  ) : null}
                  <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                    <span style={DT_STYLE}>Corrected subject</span>
                    <input
                      type="text"
                      style={INPUT_STYLE}
                      value={correctSubject}
                      onChange={(event) => onCorrectSubjectChange(event.target.value)}
                    />
                  </label>
                  <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                    <span style={DT_STYLE}>Corrected content</span>
                    <textarea
                      ref={onCorrectContentRef}
                      style={TEXTAREA_STYLE}
                      value={correctContent}
                      onChange={(event) => onCorrectContentChange(event.target.value)}
                    />
                  </label>
                  <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                    <span style={DT_STYLE}>Optional correction reason</span>
                    <input
                      type="text"
                      style={INPUT_STYLE}
                      value={correctReason}
                      placeholder="e.g. Updated concentration threshold after review"
                      onChange={(event) => onCorrectReasonChange(event.target.value)}
                    />
                  </label>
                  <div style={ACTION_ROW_STYLE}>
                    <button type="submit" style={PRIMARY_BUTTON_STYLE} disabled={selectedBusy}>
                      Save correction
                    </button>
                    <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onCloseCorrect}>
                      Cancel
                    </button>
                  </div>
                </form>
              ) : null}

              {/* Two-Step Forget Confirmation */}
              {forgetOpen ? (
                <div
                  role="region"
                  aria-label="Confirm forgetting memory"
                  style={ALERT_STYLE}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      event.preventDefault();
                      event.stopPropagation();
                      onCloseForget();
                    }
                  }}
                >
                  <strong>Forget &ldquo;{selectedMemory.subject}&rdquo;?</strong>
                  <span>
                    This memory becomes immediately unavailable for recall and enters tracked
                    cross-surface purge (&le;1 hour). Past conversation history remains retained
                    independently.
                  </span>
                  <div style={ACTION_ROW_STYLE}>
                    <button
                      ref={onForgetConfirmRef}
                      type="button"
                      style={DANGER_BUTTON_STYLE}
                      disabled={selectedBusy}
                      onClick={() => onForgetConfirm(selectedMemory)}
                    >
                      Confirm forget
                    </button>
                    <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onCloseForget}>
                      Cancel
                    </button>
                  </div>
                </div>
              ) : null}
            </article>
          ) : null}
        </div>
      )}

      {/* Portable Export Section (JSON / Markdown) */}
      {hasOnExportMemories ? (
        <div
          role="region"
          aria-label="Export saved memories"
          style={CARD_STYLE}
          data-testid="memory-export-section"
        >
          <div style={HEADER_STYLE}>
            <div style={{ minWidth: 0 }}>
              <h3 style={SUBHEAD_STYLE}>Portable Memory Export</h3>
              <p style={SUBTITLE_STYLE}>
                Schema v1.0 JSON &amp; Markdown · Excludes forgotten items &amp; vault credentials
              </p>
            </div>
          </div>

          <div style={ACTION_ROW_STYLE}>
            <label style={{ display: "flex", alignItems: "center", gap: "6px", cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={exportIncludeSuperseded}
                onChange={(event) => onExportIncludeSupersededChange(event.target.checked)}
              />
              <span style={{ fontSize: "var(--nw-size-compact)" }}>
                Include superseded lineage
              </span>
            </label>
            <label style={{ display: "flex", alignItems: "center", gap: "6px", cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={exportIncludeExcluded}
                onChange={(event) => onExportIncludeExcludedChange(event.target.checked)}
              />
              <span style={{ fontSize: "var(--nw-size-compact)" }}>Include excluded items</span>
            </label>
          </div>

          <div style={ACTION_ROW_STYLE}>
            <button
              type="button"
              style={SECONDARY_BUTTON_STYLE}
              disabled={exporting}
              onClick={() => onTriggerExport("json")}
            >
              {exporting ? "Exporting..." : "Export JSON"}
            </button>
            <button
              type="button"
              style={PRIMARY_BUTTON_STYLE}
              disabled={exporting}
              onClick={() => onTriggerExport("json_with_markdown")}
            >
              {exporting ? "Exporting..." : "Export JSON + Markdown"}
            </button>
          </div>

          {lastExport ? (
            <div
              role="region"
              aria-label="Export bundle receipt"
              data-testid="memory-export-receipt"
              style={{
                ...CARD_STYLE,
                backgroundColor: "var(--nw-rail-bg)",
                borderColor: "var(--nw-positive-green)",
              }}
            >
              <div style={ACTION_ROW_STYLE}>
                <span
                  style={{
                    ...BADGE_BASE_STYLE,
                    borderColor: "var(--nw-positive-green)",
                    color: "var(--nw-positive-green)",
                  }}
                >
                  Export ready ({lastExport.export_id})
                </span>
                <span style={BADGE_BASE_STYLE}>Schema v{lastExport.schema_version}</span>
                <span style={BADGE_BASE_STYLE}>Vault values excluded: Yes</span>
                {onClearExport ? (
                  <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onClearExport}>
                    Dismiss export
                  </button>
                ) : null}
              </div>
              <p style={{ margin: 0, color: "var(--nw-bone-2)", fontSize: "var(--nw-size-compact)" }}>
                Exported {lastExport.memory_count} memories · {lastExport.lineage.length} lineage
                edges · {lastExport.excluded_forgotten_count} forgotten items excluded ·{" "}
                {lastExport.exported_at}
              </p>
              {lastExport.markdown_companion ? (
                <div style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                  <span style={DT_STYLE}>Markdown companion preview</span>
                  <pre style={CODE_PREVIEW_STYLE}>{lastExport.markdown_companion}</pre>
                </div>
              ) : null}
              <div style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                <span style={DT_STYLE}>JSON bundle preview</span>
                <pre style={CODE_PREVIEW_STYLE}>
                  {JSON.stringify(
                    lastExport,
                    [
                      "export_id",
                      "schema_version",
                      "format",
                      "memory_count",
                      "excluded_forgotten_count",
                      "vault_values_excluded",
                    ],
                    2,
                  )}
                </pre>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}

function buildMemoryCreatePayload(
  subject: string,
  content: string,
  scope: PanelMemoryScope,
  room: string,
  bot: string,
  originRef: string,
): PanelMemoryCreateInput {
  return {
    subject,
    content,
    scope,
    room_id: scope === "room_shared" || scope === "room_bot" ? room : null,
    bot_id: scope === "user_bot" || scope === "room_bot" ? bot : null,
    origin_evidence_ref: originRef || null,
    capture_method: "explicit_user_save",
  };
}

export function MemoryPanel({
  memories,
  selectedMemoryId = null,
  suggestions = [],
  roomPrivacyPolicy = null,
  activeRoomId = null,
  availableBots = [],
  availableRooms = [],
  scopeFilter: controlledScopeFilter,
  confirmationFilter: controlledConfirmationFilter,
  includeSuperseded: controlledIncludeSuperseded,
  includeExcluded: controlledIncludeExcluded,
  searchQuery: controlledSearchQuery,
  loading = false,
  creating = false,
  exporting = false,
  updatingPolicy = false,
  busyMemoryIds,
  busySuggestionIds,
  errorMessage = null,
  conflictByMemoryId,
  conflictBySuggestionId,
  policyConflict = null,
  lastExport = null,
  announcement = null,
  onSelectMemory,
  onInspectMemory,
  onScopeFilterChange,
  onConfirmationFilterChange,
  onIncludeSupersededChange,
  onIncludeExcludedChange,
  onSearchQueryChange,
  onSaveMemory,
  onUpdateMemory,
  onCorrectMemory,
  onForgetMemory,
  onDecideSuggestion,
  onExportMemories,
  onClearExport,
  onUpdateRoomPrivacyPolicy,
  onRefreshMemory,
  onRefreshSuggestion,
  onRefreshPolicy,
  onRefreshAll,
}: MemoryPanelProps) {
  const headingId = useId();
  const saveFormId = useId();

  const [uncontrolledSelectedId, setUncontrolledSelectedId] = useState<string | null>(
    memories[0]?.memory_id ?? null,
  );
  const [uncontrolledScopeFilter, setUncontrolledScopeFilter] = useState<PanelMemoryScope | "all">(
    "all",
  );
  const [uncontrolledConfirmationFilter, setUncontrolledConfirmationFilter] = useState<
    PanelMemoryConfirmationStatus | "all"
  >("all");
  const [uncontrolledIncludeSuperseded, setUncontrolledIncludeSuperseded] = useState(true);
  const [uncontrolledIncludeExcluded, setUncontrolledIncludeExcluded] = useState(true);
  const [uncontrolledSearchQuery, setUncontrolledSearchQuery] = useState("");

  const [saveOpen, setSaveOpen] = useState(false);
  const [saveSubject, setSaveSubject] = useState("");
  const [saveContent, setSaveContent] = useState("");
  const [saveScope, setSaveScope] = useState<PanelMemoryScope>("user_private");
  const [saveRoomId, setSaveRoomId] = useState(activeRoomId ?? availableRooms[0]?.id ?? "");
  const [saveBotId, setSaveBotId] = useState(availableBots[0]?.id ?? "");
  const [saveOriginRef, setSaveOriginRef] = useState("");
  const [saveValidationError, setSaveValidationError] = useState<string | null>(null);

  const [correctTarget, setCorrectTarget] = useState<DraftTarget | null>(null);
  const [correctSubject, setCorrectSubject] = useState("");
  const [correctContent, setCorrectContent] = useState("");
  const [correctReason, setCorrectReason] = useState("");
  const [correctValidationError, setCorrectValidationError] = useState<string | null>(null);

  const [forgetTarget, setForgetTarget] = useState<DraftTarget | null>(null);
  const [suggestionScopeOverrides, setSuggestionScopeOverrides] = useState<
    Readonly<Record<string, PanelMemoryScope>>
  >({});
  const [exportIncludeSuperseded, setExportIncludeSuperseded] = useState(true);
  const [exportIncludeExcluded, setExportIncludeExcluded] = useState(false);

  const saveToggleRef = useRef<HTMLButtonElement | null>(null);
  const saveSubjectRef = useRef<HTMLInputElement | null>(null);
  const correctToggleRef = useRef<HTMLButtonElement | null>(null);
  const correctContentRef = useRef<HTMLTextAreaElement | null>(null);
  const forgetToggleRef = useRef<HTMLButtonElement | null>(null);
  const forgetConfirmRef = useRef<HTMLButtonElement | null>(null);
  const memoryConflictRefreshRef = useRef<HTMLButtonElement | null>(null);
  const policyConflictRefreshRef = useRef<HTMLButtonElement | null>(null);
  const memoryItemRefs = useRef<Record<string, HTMLButtonElement | null>>({});
  const uncontrolledSelectedIdRef = useRef<string | null>(memories[0]?.memory_id ?? null);
  const activeCorrectTargetRef = useRef<DraftTarget | null>(null);
  const activeForgetTargetRef = useRef<DraftTarget | null>(null);

  const setCorrectDraftTarget = (next: DraftTarget | null) => {
    activeCorrectTargetRef.current = next;
    setCorrectTarget(next);
  };

  const setForgetDraftTarget = (next: DraftTarget | null) => {
    activeForgetTargetRef.current = next;
    setForgetTarget(next);
  };

  const handleSaveToggleRef = useCallback((node: HTMLButtonElement | null) => {
    saveToggleRef.current = node;
  }, []);

  const handleSaveSubjectRef = useCallback((node: HTMLInputElement | null) => {
    if (node && node !== saveSubjectRef.current) {
      node.focus();
    }
    saveSubjectRef.current = node;
  }, []);

  const handleCorrectToggleRef = useCallback((node: HTMLButtonElement | null) => {
    correctToggleRef.current = node;
  }, []);

  const handleCorrectContentRef = useCallback((node: HTMLTextAreaElement | null) => {
    if (node && node !== correctContentRef.current) {
      node.focus();
    }
    correctContentRef.current = node;
  }, []);

  const handleForgetToggleRef = useCallback((node: HTMLButtonElement | null) => {
    forgetToggleRef.current = node;
  }, []);

  const handleForgetConfirmRef = useCallback((node: HTMLButtonElement | null) => {
    if (node && node !== forgetConfirmRef.current) {
      node.focus();
    }
    forgetConfirmRef.current = node;
  }, []);

  const handleMemoryConflictRefreshRef = useCallback((node: HTMLButtonElement | null) => {
    if (node && node !== memoryConflictRefreshRef.current) {
      node.focus();
    }
    memoryConflictRefreshRef.current = node;
  }, []);

  const handlePolicyConflictRefreshRef = useCallback((node: HTMLButtonElement | null) => {
    if (node && node !== policyConflictRefreshRef.current) {
      node.focus();
    }
    policyConflictRefreshRef.current = node;
  }, []);

  const handleMemoryItemRef = useCallback((id: string, node: HTMLButtonElement | null) => {
    memoryItemRefs.current[id] = node;
  }, []);

  // Clear stale correction/forget drafts if selection, existence, or revision changes
  useEffect(() => {
    const requestedId =
      selectedMemoryId ?? uncontrolledSelectedIdRef.current ?? memories[0]?.memory_id ?? null;
    const effectiveSelected =
      memories.find((item) => item.memory_id === requestedId) ?? memories[0] ?? null;

    const activeCorrect = activeCorrectTargetRef.current;
    if (
      activeCorrect &&
      (!effectiveSelected ||
        effectiveSelected.memory_id !== activeCorrect.memoryId ||
        effectiveSelected.revision !== activeCorrect.revision)
    ) {
      activeCorrectTargetRef.current = null;
      setCorrectTarget(null);
      setCorrectValidationError(null);
    }

    const activeForget = activeForgetTargetRef.current;
    if (
      activeForget &&
      (!effectiveSelected ||
        effectiveSelected.memory_id !== activeForget.memoryId ||
        effectiveSelected.revision !== activeForget.revision)
    ) {
      activeForgetTargetRef.current = null;
      setForgetTarget(null);
    }
  }, [selectedMemoryId, memories]);

  const filterMemoryItems = (
    items: readonly PanelMemoryItem[],
    activeScope: PanelMemoryScope | "all",
    activeConfirmation: PanelMemoryConfirmationStatus | "all",
    showSuperseded: boolean,
    showExcluded: boolean,
    query: string,
  ): readonly PanelMemoryItem[] => {
    const trimmed = query.trim().toLowerCase();
    return items.filter((item) => {
      if (activeScope !== "all" && item.scope !== activeScope) {
        return false;
      }
      if (activeConfirmation !== "all" && item.confirmation_status !== activeConfirmation) {
        return false;
      }
      if (!showSuperseded && item.status === "superseded") {
        return false;
      }
      if (!showExcluded && (item.excluded_from_recall || item.status === "excluded")) {
        return false;
      }
      if (
        trimmed.length > 0 &&
        !item.subject.toLowerCase().includes(trimmed) &&
        !item.content.toLowerCase().includes(trimmed)
      ) {
        return false;
      }
      return true;
    });
  };

  const resolveSelectedMemory = (
    items: readonly PanelMemoryItem[],
    filtered: readonly PanelMemoryItem[],
    preferredId: string | null,
    fallbackId: string | null,
  ): PanelMemoryItem | null => {
    const resolvedId = preferredId ?? fallbackId ?? filtered[0]?.memory_id ?? null;
    return (
      filtered.find((item) => item.memory_id === resolvedId) ??
      items.find((item) => item.memory_id === resolvedId) ??
      filtered[0] ??
      null
    );
  };

  const handleSelectMemoryItem = (memoryId: string) => {
    uncontrolledSelectedIdRef.current = memoryId;
    setUncontrolledSelectedId(memoryId);
    onSelectMemory?.(memoryId);
    void onInspectMemory?.(memoryId);
  };

  const handleMemoryListKeyDown =
    (index: number): KeyboardEventHandler<HTMLButtonElement> =>
    (event: KeyboardEvent<HTMLButtonElement>) => {
      const visible = filterMemoryItems(
        memories,
        controlledScopeFilter ?? uncontrolledScopeFilter,
        controlledConfirmationFilter ?? uncontrolledConfirmationFilter,
        controlledIncludeSuperseded ?? uncontrolledIncludeSuperseded,
        controlledIncludeExcluded ?? uncontrolledIncludeExcluded,
        controlledSearchQuery ?? uncontrolledSearchQuery,
      );
      if (visible.length === 0) {
        return;
      }
      let nextIndex = index;
      if (event.key === "ArrowDown" || event.key === "ArrowRight") {
        nextIndex = (index + 1) % visible.length;
      } else if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
        nextIndex = (index - 1 + visible.length) % visible.length;
      } else if (event.key === "Home") {
        nextIndex = 0;
      } else if (event.key === "End") {
        nextIndex = visible.length - 1;
      } else {
        return;
      }
      event.preventDefault();
      const target = visible[nextIndex];
      if (!target) {
        return;
      }
      handleSelectMemoryItem(target.memory_id);
      memoryItemRefs.current[target.memory_id]?.focus();
    };

  const closeSaveForm = () => {
    setSaveOpen(false);
    setSaveValidationError(null);
    saveToggleRef.current?.focus();
  };

  const handleSaveSubmit: FormEventHandler<HTMLElement> = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    const subject = saveSubject.trim();
    const content = saveContent.trim();
    const room = saveRoomId.trim();
    const bot = saveBotId.trim();
    const originRef = saveOriginRef.trim();

    if (!subject) {
      setSaveValidationError("Enter a concise subject for this memory.");
      return;
    }
    if (!content) {
      setSaveValidationError("Enter the exact memory content to save.");
      return;
    }
    if (
      (saveScope === "room_shared" || saveScope === "room_bot") &&
      !IDENTIFIER_PATTERN.test(room)
    ) {
      setSaveValidationError(
        "A valid room identifier (e.g. room_night_wire) is required for room-scoped memories.",
      );
      return;
    }
    if ((saveScope === "user_bot" || saveScope === "room_bot") && !IDENTIFIER_PATTERN.test(bot)) {
      setSaveValidationError(
        "A valid bot identifier (e.g. bot_desk_wire) is required for bot-scoped memories.",
      );
      return;
    }
    if (originRef && !IDENTIFIER_PATTERN.test(originRef)) {
      setSaveValidationError(
        "Origin evidence reference must be a valid identifier (e.g. evd_filing_001).",
      );
      return;
    }

    setSaveValidationError(null);
    const payload = buildMemoryCreatePayload(
      subject,
      content,
      saveScope,
      room,
      bot,
      originRef,
    );
    void (async () => {
      const result = await onSaveMemory?.(payload);
      if (result !== null) {
        setSaveSubject("");
        setSaveContent("");
        setSaveOriginRef("");
        setSaveOpen(false);
        saveToggleRef.current?.focus();
      }
    })();
  };

  const handleCorrectSubmit =
    (memory: PanelMemoryItem): FormEventHandler<HTMLElement> =>
    (event: FormEvent<HTMLElement>) => {
      event.preventDefault();
      const correctedContent = correctContent.trim();
      const correctedSubject = correctSubject.trim();
      if (!correctedContent) {
        setCorrectValidationError("Enter corrected memory content before saving.");
        return;
      }
      setCorrectValidationError(null);
      void (async () => {
        const result = await onCorrectMemory?.(memory.memory_id, {
          expected_revision: memory.revision,
          corrected_subject: correctedSubject || undefined,
          corrected_content: correctedContent,
          reason: correctReason.trim() || null,
        });
        if (result !== null) {
          setCorrectDraftTarget(null);
          setCorrectReason("");
          correctToggleRef.current?.focus();
        }
      })();
    };

  return (
    <MemoryPanelView
      headingId={headingId}
      saveFormId={saveFormId}
      memories={memories}
      filteredMemories={filterMemoryItems(
        memories,
        controlledScopeFilter ?? uncontrolledScopeFilter,
        controlledConfirmationFilter ?? uncontrolledConfirmationFilter,
        controlledIncludeSuperseded ?? uncontrolledIncludeSuperseded,
        controlledIncludeExcluded ?? uncontrolledIncludeExcluded,
        controlledSearchQuery ?? uncontrolledSearchQuery,
      )}
      selectedMemory={resolveSelectedMemory(
        memories,
        filterMemoryItems(
          memories,
          controlledScopeFilter ?? uncontrolledScopeFilter,
          controlledConfirmationFilter ?? uncontrolledConfirmationFilter,
          controlledIncludeSuperseded ?? uncontrolledIncludeSuperseded,
          controlledIncludeExcluded ?? uncontrolledIncludeExcluded,
          controlledSearchQuery ?? uncontrolledSearchQuery,
        ),
        selectedMemoryId,
        uncontrolledSelectedId,
      )}
      lineageTrail={(() => {
        const filtered = filterMemoryItems(
          memories,
          controlledScopeFilter ?? uncontrolledScopeFilter,
          controlledConfirmationFilter ?? uncontrolledConfirmationFilter,
          controlledIncludeSuperseded ?? uncontrolledIncludeSuperseded,
          controlledIncludeExcluded ?? uncontrolledIncludeExcluded,
          controlledSearchQuery ?? uncontrolledSearchQuery,
        );
        const current = resolveSelectedMemory(
          memories,
          filtered,
          selectedMemoryId,
          uncontrolledSelectedId,
        );
        return current ? buildLineageTrail(current, memories) : [];
      })()}
      pendingSuggestions={suggestions.filter((item) => item.status === "pending")}
      resolvedSuggestions={suggestions.filter((item) => item.status !== "pending")}
      roomPrivacyPolicy={roomPrivacyPolicy}
      availableBots={availableBots}
      availableRooms={availableRooms}
      scopeFilter={controlledScopeFilter ?? uncontrolledScopeFilter}
      confirmationFilter={controlledConfirmationFilter ?? uncontrolledConfirmationFilter}
      includeSuperseded={controlledIncludeSuperseded ?? uncontrolledIncludeSuperseded}
      includeExcluded={controlledIncludeExcluded ?? uncontrolledIncludeExcluded}
      searchQuery={controlledSearchQuery ?? uncontrolledSearchQuery}
      loading={loading}
      creating={creating}
      exporting={exporting}
      updatingPolicy={updatingPolicy}
      busyMemoryIds={busyMemoryIds}
      busySuggestionIds={busySuggestionIds}
      errorMessage={errorMessage}
      conflictByMemoryId={conflictByMemoryId}
      conflictBySuggestionId={conflictBySuggestionId}
      policyConflict={policyConflict}
      lastExport={lastExport}
      announcement={announcement}
      hasOnRefreshAll={Boolean(onRefreshAll)}
      hasOnSaveMemory={Boolean(onSaveMemory)}
      hasOnUpdateMemory={Boolean(onUpdateMemory)}
      hasOnCorrectMemory={Boolean(onCorrectMemory)}
      hasOnForgetMemory={Boolean(onForgetMemory)}
      hasOnDecideSuggestion={Boolean(onDecideSuggestion)}
      hasOnExportMemories={Boolean(onExportMemories)}
      hasOnUpdateRoomPrivacyPolicy={Boolean(onUpdateRoomPrivacyPolicy)}
      hasOnRefreshMemory={Boolean(onRefreshMemory)}
      hasOnRefreshSuggestion={Boolean(onRefreshSuggestion)}
      hasOnRefreshPolicy={Boolean(onRefreshPolicy)}
      saveOpen={saveOpen}
      saveSubject={saveSubject}
      saveContent={saveContent}
      saveScope={saveScope}
      saveRoomId={saveRoomId}
      saveBotId={saveBotId}
      saveOriginRef={saveOriginRef}
      saveValidationError={saveValidationError}
      correctTarget={correctTarget}
      correctSubject={correctSubject}
      correctContent={correctContent}
      correctReason={correctReason}
      correctValidationError={correctValidationError}
      forgetTarget={forgetTarget}
      suggestionScopeOverrides={suggestionScopeOverrides}
      exportIncludeSuperseded={exportIncludeSuperseded}
      exportIncludeExcluded={exportIncludeExcluded}
      onSaveToggleRef={handleSaveToggleRef}
      onSaveSubjectRef={handleSaveSubjectRef}
      onCorrectToggleRef={handleCorrectToggleRef}
      onCorrectContentRef={handleCorrectContentRef}
      onForgetToggleRef={handleForgetToggleRef}
      onForgetConfirmRef={handleForgetConfirmRef}
      onMemoryConflictRefreshRef={handleMemoryConflictRefreshRef}
      onPolicyConflictRefreshRef={handlePolicyConflictRefreshRef}
      onMemoryItemRef={handleMemoryItemRef}
      onRefreshAll={() => void onRefreshAll?.()}
      onToggleSave={() => {
        if (saveOpen) {
          closeSaveForm();
        } else {
          if (!saveRoomId && activeRoomId) {
            setSaveRoomId(activeRoomId);
          }
          setSaveValidationError(null);
          setSaveOpen(true);
        }
      }}
      onCloseSave={closeSaveForm}
      onSaveSubjectChange={setSaveSubject}
      onSaveContentChange={setSaveContent}
      onSaveScopeChange={setSaveScope}
      onSaveRoomIdChange={setSaveRoomId}
      onSaveBotIdChange={setSaveBotId}
      onSaveOriginRefChange={setSaveOriginRef}
      onSaveSubmit={handleSaveSubmit}
      onScopeFilterChange={(scope) => {
        setUncontrolledScopeFilter(scope);
        onScopeFilterChange?.(scope);
      }}
      onConfirmationFilterChange={(status) => {
        setUncontrolledConfirmationFilter(status);
        onConfirmationFilterChange?.(status);
      }}
      onIncludeSupersededChange={(value) => {
        setUncontrolledIncludeSuperseded(value);
        onIncludeSupersededChange?.(value);
      }}
      onIncludeExcludedChange={(value) => {
        setUncontrolledIncludeExcluded(value);
        onIncludeExcludedChange?.(value);
      }}
      onSearchQueryChange={(value) => {
        setUncontrolledSearchQuery(value);
        onSearchQueryChange?.(value);
      }}
      onSelectMemoryItem={handleSelectMemoryItem}
      onMemoryListKeyDown={handleMemoryListKeyDown}
      onToggleExclude={(memory) =>
        void onUpdateMemory?.(memory.memory_id, {
          expected_revision: memory.revision,
          excluded_from_recall: !memory.excluded_from_recall,
        })
      }
      onConfirmInferred={(memory) =>
        void onUpdateMemory?.(memory.memory_id, {
          expected_revision: memory.revision,
          confirmation_status: "confirmed",
        })
      }
      onToggleCorrect={(memory) => {
        if (
          correctTarget &&
          correctTarget.memoryId === memory.memory_id &&
          correctTarget.revision === memory.revision
        ) {
          setCorrectDraftTarget(null);
          setCorrectValidationError(null);
          correctToggleRef.current?.focus();
        } else {
          setForgetDraftTarget(null);
          setCorrectSubject(memory.subject);
          setCorrectContent(memory.content);
          setCorrectReason("");
          setCorrectValidationError(null);
          setCorrectDraftTarget({ memoryId: memory.memory_id, revision: memory.revision });
        }
      }}
      onCloseCorrect={() => {
        setCorrectDraftTarget(null);
        setCorrectValidationError(null);
        correctToggleRef.current?.focus();
      }}
      onCorrectSubjectChange={setCorrectSubject}
      onCorrectContentChange={setCorrectContent}
      onCorrectReasonChange={setCorrectReason}
      onCorrectSubmit={handleCorrectSubmit}
      onToggleForget={(memory) => {
        if (
          forgetTarget &&
          forgetTarget.memoryId === memory.memory_id &&
          forgetTarget.revision === memory.revision
        ) {
          setForgetDraftTarget(null);
          forgetToggleRef.current?.focus();
        } else {
          setCorrectDraftTarget(null);
          setForgetDraftTarget({ memoryId: memory.memory_id, revision: memory.revision });
        }
      }}
      onCloseForget={() => {
        setForgetDraftTarget(null);
        forgetToggleRef.current?.focus();
      }}
      onForgetConfirm={(memory) => {
        void (async () => {
          const result = await onForgetMemory?.(memory.memory_id, {
            expected_revision: memory.revision,
          });
          if (result !== null) {
            setForgetDraftTarget(null);
          }
        })();
      }}
      onRefreshSelectedMemory={(memoryId) => void onRefreshMemory?.(memoryId)}
      onSuggestionScopeOverrideChange={(suggestionId, scope) =>
        setSuggestionScopeOverrides((prev) => ({ ...prev, [suggestionId]: scope }))
      }
      onAcceptSuggestion={(suggestion) => {
        const overrideScope = suggestionScopeOverrides[suggestion.suggestion_id];
        void onDecideSuggestion?.(suggestion.suggestion_id, {
          decision: "accept",
          expected_revision: suggestion.revision,
          override_scope:
            overrideScope && overrideScope !== suggestion.proposed_scope
              ? overrideScope
              : undefined,
        });
      }}
      onDismissSuggestion={(suggestion) =>
        void onDecideSuggestion?.(suggestion.suggestion_id, {
          decision: "dismiss",
          expected_revision: suggestion.revision,
        })
      }
      onRefreshSuggestion={(suggestionId) => void onRefreshSuggestion?.(suggestionId)}
      onPolicyCaptureModeChange={(mode) => {
        if (!roomPrivacyPolicy) {
          return;
        }
        void onUpdateRoomPrivacyPolicy?.({
          expected_policy_version: roomPrivacyPolicy.policy_version,
          memory_capture_mode: mode,
          memory_recall_enabled: roomPrivacyPolicy.memory_recall_enabled,
          allow_service_invocations: roomPrivacyPolicy.allow_service_invocations,
          allowed_service_providers: [...roomPrivacyPolicy.allowed_service_providers],
          local_only_processing: roomPrivacyPolicy.local_only_processing,
        });
      }}
      onPolicyRecallToggle={() => {
        if (!roomPrivacyPolicy) {
          return;
        }
        void onUpdateRoomPrivacyPolicy?.({
          expected_policy_version: roomPrivacyPolicy.policy_version,
          memory_capture_mode: roomPrivacyPolicy.memory_capture_mode,
          memory_recall_enabled: !roomPrivacyPolicy.memory_recall_enabled,
          allow_service_invocations: roomPrivacyPolicy.allow_service_invocations,
          allowed_service_providers: [...roomPrivacyPolicy.allowed_service_providers],
          local_only_processing: roomPrivacyPolicy.local_only_processing,
        });
      }}
      onRefreshPolicy={() => void onRefreshPolicy?.()}
      onExportIncludeSupersededChange={setExportIncludeSuperseded}
      onExportIncludeExcludedChange={setExportIncludeExcluded}
      onTriggerExport={(format) =>
        void onExportMemories?.({
          format,
          include_superseded: exportIncludeSuperseded,
          include_excluded: exportIncludeExcluded,
        })
      }
      onClearExport={onClearExport}
    />
  );
}
