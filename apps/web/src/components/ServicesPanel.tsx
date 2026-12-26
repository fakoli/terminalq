import { useCallback, useEffect, useId, useRef, useState } from "react";
import type {
  CSSProperties,
  FormEvent,
  FormEventHandler,
  KeyboardEvent,
  KeyboardEventHandler,
} from "react";

export type PanelServiceProviderKind = "portfolio" | "watchlist" | "market_data";

export type PanelServiceScope =
  | "portfolio:read"
  | "portfolio:positions:read"
  | "portfolio:balances:read"
  | "watchlist:read"
  | "market_data:read";

export type PanelServiceConnectionStatus =
  | "connected"
  | "expired"
  | "revoked"
  | "unavailable";

export type PanelVaultStatus = "available" | "unavailable" | "revoked";

export type PanelServiceActivityOutcome =
  | "allowed"
  | "denied"
  | "revoked"
  | "unavailable";

export interface PanelProcessingDestination {
  readonly kind: "local" | "external" | "paid_api";
  readonly endpoint_id?: string | null;
  readonly destination_id?: string | null;
  readonly provider_id?: string | null;
}

export interface PanelProcessingPolicy {
  readonly default_destination: PanelProcessingDestination;
  readonly allowed_local_endpoints: readonly string[];
  readonly selected_external_destinations: readonly string[];
  readonly paid_api_opt_in: boolean;
  readonly paid_api_disabled_in_v1: true;
}

export interface PanelServiceActivityEntry {
  readonly activity_id: string;
  readonly binding_id: string;
  readonly actor_principal_id?: string | null;
  readonly bot_id?: string | null;
  readonly room_id?: string | null;
  readonly run_id?: string | null;
  readonly outcome: PanelServiceActivityOutcome;
  readonly summary: string;
  readonly policy_version: number;
  readonly occurred_at: string;
}

export interface PanelServiceBinding {
  readonly binding_id: string;
  readonly owner_principal_id: string;
  readonly provider: PanelServiceProviderKind;
  readonly account_ref: string;
  readonly account_label: string;
  readonly granted_scopes: readonly PanelServiceScope[];
  readonly read_only: true;
  readonly status: PanelServiceConnectionStatus;
  readonly vault_ref: string;
  readonly vault_status: PanelVaultStatus;
  readonly permitted_bot_ids: readonly string[];
  readonly permitted_room_ids: readonly string[];
  readonly processing_policy: PanelProcessingPolicy;
  readonly expires_at?: string | null;
  readonly revoked_at?: string | null;
  readonly policy_version: number;
  readonly revision: number;
  readonly recent_activity?: readonly PanelServiceActivityEntry[];
  readonly created_at: string;
  readonly updated_at: string;
}

export interface PanelServiceConnectInput {
  readonly provider: PanelServiceProviderKind;
  readonly account_ref: string;
  readonly account_label: string;
  readonly granted_scopes: PanelServiceScope[];
  readonly vault_ref: string;
  readonly expires_at?: string | null;
}

export interface PanelServiceUpdateInput {
  readonly expected_revision: number;
  readonly account_label?: string;
  readonly granted_scopes?: PanelServiceScope[];
  readonly permitted_bot_ids?: string[];
  readonly permitted_room_ids?: string[];
  readonly expires_at?: string | null;
  readonly renew_binding?: boolean;
}

export interface PanelServiceRevokeInput {
  readonly expected_revision: number;
  readonly reason?: string | null;
}

export interface PanelNamedOption {
  readonly id: string;
  readonly label: string;
}

export interface PanelServiceConflictNotice {
  readonly code: string;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export interface ServicesPanelProps {
  readonly services: readonly PanelServiceBinding[];
  readonly selectedBindingId?: string | null;
  readonly availableBots?: readonly PanelNamedOption[];
  readonly availableRooms?: readonly PanelNamedOption[];
  readonly loading?: boolean;
  readonly connecting?: boolean;
  readonly busyBindingIds?: ReadonlySet<string>;
  readonly errorMessage?: string | null;
  readonly conflictByBindingId?: Readonly<Record<string, PanelServiceConflictNotice>>;
  readonly announcement?: string | null;
  readonly onSelectService?: (bindingId: string) => void;
  readonly onInspectService?: (bindingId: string) => Promise<unknown> | void;
  readonly onConnectService?: (request: PanelServiceConnectInput) => Promise<unknown> | void;
  readonly onUpdateService?: (
    bindingId: string,
    request: PanelServiceUpdateInput,
  ) => Promise<unknown> | void;
  readonly onRevokeService?: (
    bindingId: string,
    request: PanelServiceRevokeInput,
  ) => Promise<unknown> | void;
  readonly onRefreshService?: (bindingId: string) => Promise<unknown> | void;
  readonly onRefreshAll?: () => Promise<unknown> | void;
}

const ALL_READ_ONLY_SCOPES: ReadonlyArray<{
  readonly scope: PanelServiceScope;
  readonly label: string;
  readonly provider: PanelServiceProviderKind;
}> = [
  { scope: "portfolio:read", label: "Portfolio overview (read-only)", provider: "portfolio" },
  {
    scope: "portfolio:positions:read",
    label: "Portfolio positions (read-only)",
    provider: "portfolio",
  },
  {
    scope: "portfolio:balances:read",
    label: "Portfolio balances (read-only)",
    provider: "portfolio",
  },
  { scope: "watchlist:read", label: "Watchlist items (read-only)", provider: "watchlist" },
  { scope: "market_data:read", label: "Market data quotes (read-only)", provider: "market_data" },
];

const PROVIDER_LABELS: Readonly<Record<PanelServiceProviderKind, string>> = {
  portfolio: "Portfolio",
  watchlist: "Watchlist",
  market_data: "Market data",
};

const CONNECTION_STATUS_LABELS: Readonly<Record<PanelServiceConnectionStatus, string>> = {
  connected: "Status: Connected",
  expired: "Status: Expired",
  revoked: "Status: Revoked",
  unavailable: "Status: Unavailable",
};

const VAULT_STATUS_LABELS: Readonly<Record<PanelVaultStatus, string>> = {
  available: "Vault available",
  unavailable: "Vault unavailable",
  revoked: "Vault revoked",
};

const ACTIVITY_OUTCOME_LABELS: Readonly<Record<PanelServiceActivityOutcome, string>> = {
  allowed: "Allowed",
  denied: "Denied",
  revoked: "Revoked",
  unavailable: "Unavailable",
};

const VAULT_REF_PATTERN = /^vlt_[a-z0-9][a-z0-9_.-]*$/;

function formatProcessingDestination(policy: PanelProcessingPolicy): string {
  const dest = policy.default_destination;
  if (dest.kind === "local") {
    return dest.endpoint_id
      ? `Local Anvil router (${dest.endpoint_id})`
      : "Local Anvil router";
  }
  if (dest.kind === "external") {
    return dest.destination_id
      ? `External destination (${dest.destination_id})`
      : "External destination";
  }
  return "Paid API (disabled in v1)";
}

function defaultScopesForProvider(provider: PanelServiceProviderKind): PanelServiceScope[] {
  if (provider === "portfolio") {
    return ["portfolio:read", "portfolio:positions:read"];
  }
  if (provider === "watchlist") {
    return ["watchlist:read"];
  }
  return ["market_data:read"];
}

function scopesForProvider(provider: PanelServiceProviderKind) {
  return ALL_READ_ONLY_SCOPES.filter((item) => item.provider === provider);
}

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

const PRIMARY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-amber)",
  color: "var(--nw-masthead-ink)",
  border: "1px solid var(--nw-mast-rule)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 12px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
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

const CARD_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  border: "1px solid var(--nw-hairline)",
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

const LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  padding: 0,
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-xs)",
  minWidth: 0,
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

const FIELDSET_STYLE: CSSProperties = {
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-sm)",
  margin: 0,
  display: "flex",
  flexDirection: "column",
  gap: "6px",
  minWidth: 0,
};

const LEGEND_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  color: "var(--nw-amber)",
  padding: "0 4px",
};

const CHECKBOX_LABEL_STYLE: CSSProperties = {
  display: "flex",
  alignItems: "flex-start",
  gap: "8px",
  color: "var(--nw-bone)",
  fontSize: "var(--nw-size-compact)",
  cursor: "pointer",
};

const BADGE_BASE_STYLE: CSSProperties = {
  display: "inline-block",
  padding: "2px 6px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.06em",
  textTransform: "uppercase",
  borderRadius: "var(--nw-radius)",
  border: "1px solid var(--nw-hairline)",
  color: "var(--nw-bone)",
  backgroundColor: "var(--nw-rail-bg)",
};

function statusBadgeStyle(status: PanelServiceConnectionStatus): CSSProperties {
  if (status === "connected") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-positive-green)",
      color: "var(--nw-positive-green)",
    };
  }
  if (status === "revoked" || status === "unavailable") {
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

function vaultBadgeStyle(status: PanelVaultStatus): CSSProperties {
  if (status === "available") {
    return {
      ...BADGE_BASE_STYLE,
      borderColor: "var(--nw-system-blue)",
      color: "var(--nw-system-blue)",
    };
  }
  return {
    ...BADGE_BASE_STYLE,
    borderColor: "var(--nw-dissent-red)",
    color: "var(--nw-dissent-red)",
  };
}

export interface PanelDraftTarget {
  readonly bindingId: string;
  readonly revision: number;
}

export interface ServicesPanelViewProps {
  readonly headingId: string;
  readonly connectPanelId: string;
  readonly services: readonly PanelServiceBinding[];
  readonly selectedBindingId: string | null;
  readonly uncontrolledSelectedId: string | null;
  readonly availableBots: readonly PanelNamedOption[];
  readonly availableRooms: readonly PanelNamedOption[];
  readonly loading: boolean;
  readonly connecting: boolean;
  readonly busyBindingIds?: ReadonlySet<string>;
  readonly conflictByBindingId?: Readonly<Record<string, PanelServiceConflictNotice>>;
  readonly errorMessage: string | null;
  readonly announcement: string | null;
  readonly hasOnRefreshAll: boolean;
  readonly hasOnConnectService: boolean;
  readonly hasOnUpdateService: boolean;
  readonly hasOnRevokeService: boolean;
  readonly hasOnRefreshService: boolean;
  readonly connectOpen: boolean;
  readonly connectProvider: PanelServiceProviderKind;
  readonly connectLabel: string;
  readonly connectAccountRef: string;
  readonly connectVaultRef: string;
  readonly connectScopes: readonly PanelServiceScope[];
  readonly connectValidationError: string | null;
  readonly restrictTarget: PanelDraftTarget | null;
  readonly draftScopes: readonly PanelServiceScope[];
  readonly draftBots: readonly string[];
  readonly draftRooms: readonly string[];
  readonly restrictValidationError: string | null;
  readonly disconnectTarget: PanelDraftTarget | null;
  readonly disconnectReason: string;
  readonly disconnectValidationError: string | null;
  readonly onConnectToggleRef: (element: HTMLButtonElement | null) => void;
  readonly onConnectLabelInputRef: (element: HTMLInputElement | null) => void;
  readonly onRestrictToggleRef: (element: HTMLButtonElement | null) => void;
  readonly onRestrictFirstControlRef: (element: HTMLInputElement | null) => void;
  readonly onDisconnectToggleRef: (element: HTMLButtonElement | null) => void;
  readonly onDisconnectConfirmRef: (element: HTMLButtonElement | null) => void;
  readonly onServiceItemRef: (bindingId: string, element: HTMLButtonElement | null) => void;
  readonly onRefreshAll: () => void;
  readonly onToggleConnect: () => void;
  readonly onCloseConnect: () => void;
  readonly onConnectProviderChange: (provider: PanelServiceProviderKind) => void;
  readonly onConnectLabelChange: (value: string) => void;
  readonly onConnectAccountRefChange: (value: string) => void;
  readonly onConnectVaultRefChange: (value: string) => void;
  readonly onToggleConnectScope: (scope: PanelServiceScope) => void;
  readonly onConnectSubmit: FormEventHandler<HTMLElement>;
  readonly onSelectBinding: (bindingId: string) => void;
  readonly onServiceListKeyDown: (index: number) => KeyboardEventHandler<HTMLButtonElement>;
  readonly onRefreshSelectedService: (bindingId: string) => void;
  readonly onReauthorize: (service: PanelServiceBinding) => void;
  readonly onToggleRestrict: (service: PanelServiceBinding) => void;
  readonly onCloseRestrict: () => void;
  readonly onToggleDraftScope: (scope: PanelServiceScope) => void;
  readonly onToggleDraftBot: (botId: string) => void;
  readonly onToggleDraftRoom: (roomId: string) => void;
  readonly onRestrictSubmit: (service: PanelServiceBinding) => FormEventHandler<HTMLElement>;
  readonly onToggleDisconnect: (service: PanelServiceBinding) => void;
  readonly onCloseDisconnect: () => void;
  readonly onDisconnectReasonChange: (value: string) => void;
  readonly onDisconnectConfirm: (service: PanelServiceBinding) => void;
}

export function ServicesPanelView({
  headingId,
  connectPanelId,
  services,
  selectedBindingId,
  uncontrolledSelectedId,
  availableBots,
  availableRooms,
  loading,
  connecting,
  busyBindingIds,
  conflictByBindingId,
  errorMessage,
  announcement,
  hasOnRefreshAll,
  hasOnConnectService,
  hasOnUpdateService,
  hasOnRevokeService,
  hasOnRefreshService,
  connectOpen,
  connectProvider,
  connectLabel,
  connectAccountRef,
  connectVaultRef,
  connectScopes,
  connectValidationError,
  restrictTarget,
  draftScopes,
  draftBots,
  draftRooms,
  restrictValidationError,
  disconnectTarget,
  disconnectReason,
  disconnectValidationError,
  onConnectToggleRef,
  onConnectLabelInputRef,
  onRestrictToggleRef,
  onRestrictFirstControlRef,
  onDisconnectToggleRef,
  onDisconnectConfirmRef,
  onServiceItemRef,
  onRefreshAll,
  onToggleConnect,
  onCloseConnect,
  onConnectProviderChange,
  onConnectLabelChange,
  onConnectAccountRefChange,
  onConnectVaultRefChange,
  onToggleConnectScope,
  onConnectSubmit,
  onSelectBinding,
  onServiceListKeyDown,
  onRefreshSelectedService,
  onReauthorize,
  onToggleRestrict,
  onCloseRestrict,
  onToggleDraftScope,
  onToggleDraftBot,
  onToggleDraftRoom,
  onRestrictSubmit,
  onToggleDisconnect,
  onCloseDisconnect,
  onDisconnectReasonChange,
  onDisconnectConfirm,
}: ServicesPanelViewProps) {
  const resolvedSelectedId =
    selectedBindingId ?? uncontrolledSelectedId ?? services[0]?.binding_id ?? null;
  const selectedService =
    services.find((item) => item.binding_id === resolvedSelectedId) ?? services[0] ?? null;
  const selectedBusy = selectedService
    ? (busyBindingIds?.has(selectedService.binding_id) ?? false)
    : false;
  const selectedConflict = selectedService
    ? (conflictByBindingId?.[selectedService.binding_id] ?? null)
    : null;
  const restrictOpen = Boolean(
    selectedService &&
      restrictTarget &&
      restrictTarget.bindingId === selectedService.binding_id &&
      restrictTarget.revision === selectedService.revision &&
      selectedService.status !== "revoked" &&
      !selectedConflict,
  );
  const disconnectOpen = Boolean(
    selectedService &&
      disconnectTarget &&
      disconnectTarget.bindingId === selectedService.binding_id &&
      disconnectTarget.revision === selectedService.revision &&
      selectedService.status !== "revoked" &&
      !selectedConflict,
  );

  const botLabelMap = new Map<string, string>();
  for (const bot of availableBots) {
    botLabelMap.set(bot.id, bot.label);
  }
  const roomLabelMap = new Map<string, string>();
  for (const room of availableRooms) {
    roomLabelMap.set(room.id, room.label);
  }

  const mergedBotMap = new Map<string, string>(botLabelMap);
  const mergedRoomMap = new Map<string, string>(roomLabelMap);
  if (selectedService) {
    for (const botId of selectedService.permitted_bot_ids) {
      if (!mergedBotMap.has(botId)) {
        mergedBotMap.set(botId, botId);
      }
    }
    for (const roomId of selectedService.permitted_room_ids) {
      if (!mergedRoomMap.has(roomId)) {
        mergedRoomMap.set(roomId, roomId);
      }
    }
  }
  const mergedBotOptions = Array.from(mergedBotMap.entries()).map(([id, label]) => ({ id, label }));
  const mergedRoomOptions = Array.from(mergedRoomMap.entries()).map(([id, label]) => ({
    id,
    label,
  }));
  return (
    <section aria-labelledby={headingId} style={SECTION_STYLE} data-testid="services-panel">
      <div style={HEADER_STYLE}>
        <div style={{ minWidth: 0 }}>
          <h2 id={headingId} style={TITLE_STYLE}>
            Personal Services
          </h2>
          <p style={SUBTITLE_STYLE}>
            Read-only connections · Zero automatic bot or room grants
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
          {hasOnConnectService ? (
            <button
              ref={onConnectToggleRef}
              type="button"
              style={PRIMARY_BUTTON_STYLE}
              aria-expanded={connectOpen}
              aria-controls={connectPanelId}
              onClick={onToggleConnect}
            >
              {connectOpen ? "Close connect form" : "Connect service"}
            </button>
          ) : null}
        </div>
      </div>

      <div aria-live="polite" role="status" style={SUBTITLE_STYLE}>
        {announcement ?? ""}
      </div>

      {errorMessage ? (
        <div role="alert" style={ALERT_STYLE}>
          <strong>Service error:</strong> {errorMessage}
        </div>
      ) : null}

      {connectOpen ? (
        <form
          id={connectPanelId}
          aria-label="Connect read-only service"
          style={CARD_STYLE}
          onSubmit={onConnectSubmit}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              onCloseConnect();
            }
          }}
        >
          <h3 style={{ ...TITLE_STYLE, fontSize: "var(--nw-size-dispatch-head)" }}>
            Connect read-only service
          </h3>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
            New connections are strictly read-only and start with zero bot or room grants.
            Credentials stay inside the local credential vault and are never displayed here.
          </p>

          {connectValidationError ? (
            <div role="alert" style={ALERT_STYLE}>
              {connectValidationError}
            </div>
          ) : null}

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Provider category</span>
            <select
              style={INPUT_STYLE}
              value={connectProvider}
              onChange={(event) =>
                onConnectProviderChange(event.target.value as PanelServiceProviderKind)
              }
            >
              <option value="portfolio">Portfolio (read-only)</option>
              <option value="watchlist">Watchlist (read-only)</option>
              <option value="market_data">Market data (read-only)</option>
            </select>
          </label>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Safe account label</span>
            <input
              ref={onConnectLabelInputRef}
              type="text"
              style={INPUT_STYLE}
              value={connectLabel}
              placeholder="e.g. Retirement Brokerage (Read-only)"
              onChange={(event) => onConnectLabelChange(event.target.value)}
            />
          </label>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Safe account reference</span>
            <input
              type="text"
              style={INPUT_STYLE}
              value={connectAccountRef}
              placeholder="e.g. acct_demo_core_01"
              onChange={(event) => onConnectAccountRefChange(event.target.value)}
            />
          </label>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
            <span style={DT_STYLE}>Opaque vault handle (vlt_*)</span>
            <input
              type="text"
              style={INPUT_STYLE}
              value={connectVaultRef}
              placeholder="e.g. vlt_demo_portfolio_001"
              onChange={(event) => onConnectVaultRefChange(event.target.value)}
            />
          </label>

          <fieldset style={FIELDSET_STYLE}>
            <legend style={LEGEND_STYLE}>Read-only scopes</legend>
            {scopesForProvider(connectProvider).map((item) => (
              <label key={item.scope} style={CHECKBOX_LABEL_STYLE}>
                <input
                  type="checkbox"
                  checked={connectScopes.includes(item.scope)}
                  onChange={() => onToggleConnectScope(item.scope)}
                />
                <span>
                  {item.label} ({item.scope})
                </span>
              </label>
            ))}
          </fieldset>

          <div style={ACTION_ROW_STYLE}>
            <button type="submit" style={PRIMARY_BUTTON_STYLE} disabled={connecting}>
              {connecting ? "Connecting..." : "Save read-only connection"}
            </button>
            <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onCloseConnect}>
              Cancel
            </button>
          </div>
        </form>
      ) : null}

      {loading && services.length === 0 ? (
        <p style={{ margin: 0, color: "var(--nw-dim)" }}>Loading connected services...</p>
      ) : services.length === 0 ? (
        <div style={CARD_STYLE}>
          <p style={{ margin: 0, color: "var(--nw-bone)" }}>
            No personal services connected yet.
          </p>
          <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
            Connect a read-only portfolio, watchlist, or market data service to inspect it here.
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
          <div role="region" aria-label="Connected services list" style={{ minWidth: 0 }}>
            <ul style={LIST_STYLE}>
              {services.map((service, index) => {
                const isSelected = selectedService?.binding_id === service.binding_id;
                return (
                  <li key={service.binding_id} style={{ minWidth: 0 }}>
                    <button
                      ref={(node) => onServiceItemRef(service.binding_id, node)}
                      type="button"
                      aria-current={isSelected ? "true" : undefined}
                      onClick={() => onSelectBinding(service.binding_id)}
                      onKeyDown={onServiceListKeyDown(index)}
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
                        <strong style={{ color: "var(--nw-bone)" }}>
                          {service.account_label}
                        </strong>
                        <span style={statusBadgeStyle(service.status)}>
                          {CONNECTION_STATUS_LABELS[service.status]}
                        </span>
                      </div>
                      <div style={ACTION_ROW_STYLE}>
                        <span style={BADGE_BASE_STYLE}>{PROVIDER_LABELS[service.provider]}</span>
                        <span style={BADGE_BASE_STYLE}>Read-only</span>
                        <span style={vaultBadgeStyle(service.vault_status)}>
                          {VAULT_STATUS_LABELS[service.vault_status]}
                        </span>
                      </div>
                    </button>
                  </li>
                );
              })}
            </ul>
          </div>

          {selectedService ? (
            <article
              aria-label={`Service details for ${selectedService.account_label}`}
              style={CARD_STYLE}
              data-testid="service-detail-card"
            >
              <div style={HEADER_STYLE}>
                <div style={{ minWidth: 0 }}>
                  <h3 style={{ ...TITLE_STYLE, fontSize: "var(--nw-size-dispatch-head)" }}>
                    {selectedService.account_label}
                  </h3>
                  <p style={SUBTITLE_STYLE}>
                    {PROVIDER_LABELS[selectedService.provider]} · Account ref:{" "}
                    {selectedService.account_ref}
                  </p>
                </div>
                <div style={ACTION_ROW_STYLE}>
                  <span style={statusBadgeStyle(selectedService.status)}>
                    {CONNECTION_STATUS_LABELS[selectedService.status]}
                  </span>
                  <span style={vaultBadgeStyle(selectedService.vault_status)}>
                    {VAULT_STATUS_LABELS[selectedService.vault_status]}
                  </span>
                </div>
              </div>

              {selectedConflict ? (
                <div role="alert" style={ALERT_STYLE}>
                  <span>{selectedConflict.detail}</span>
                  {hasOnRefreshService ? (
                    <div>
                      <button
                        type="button"
                        style={PRIMARY_BUTTON_STYLE}
                        onClick={() => onRefreshSelectedService(selectedService.binding_id)}
                      >
                        Refresh service state
                      </button>
                    </div>
                  ) : null}
                </div>
              ) : null}

              <dl style={DL_STYLE}>
                <div>
                  <dt style={DT_STYLE}>Safe account identity</dt>
                  <dd style={DD_STYLE}>
                    {selectedService.account_label} ({selectedService.account_ref}) · Read-only
                  </dd>
                </div>

                <div>
                  <dt style={DT_STYLE}>Vault status</dt>
                  <dd style={DD_STYLE}>
                    {VAULT_STATUS_LABELS[selectedService.vault_status]} · Credential values are
                    never exposed to the browser
                  </dd>
                </div>

                <div>
                  <dt style={DT_STYLE}>Granted read-only scopes</dt>
                  <dd style={DD_STYLE}>
                    {selectedService.granted_scopes.length > 0
                      ? selectedService.granted_scopes.join(", ")
                      : "None"}
                  </dd>
                </div>

                <div>
                  <dt style={DT_STYLE}>Expiry</dt>
                  <dd style={DD_STYLE}>
                    {selectedService.expires_at ?? "No expiry set"}
                  </dd>
                </div>

                <div>
                  <dt style={DT_STYLE}>Permitted bots</dt>
                  <dd style={DD_STYLE}>
                    {selectedService.permitted_bot_ids.length > 0
                      ? selectedService.permitted_bot_ids
                          .map((id) => botLabelMap.get(id) ?? id)
                          .join(", ")
                      : "None (zero bots permitted)"}
                  </dd>
                </div>

                <div>
                  <dt style={DT_STYLE}>Permitted rooms</dt>
                  <dd style={DD_STYLE}>
                    {selectedService.permitted_room_ids.length > 0
                      ? selectedService.permitted_room_ids
                          .map((id) => roomLabelMap.get(id) ?? id)
                          .join(", ")
                      : "None (zero rooms permitted)"}
                  </dd>
                </div>

                <div>
                  <dt style={DT_STYLE}>Processing destination</dt>
                  <dd style={DD_STYLE}>
                    {formatProcessingDestination(selectedService.processing_policy)} · Paid APIs
                    disabled in v1
                  </dd>
                </div>
              </dl>

              <div style={ACTION_ROW_STYLE}>
                {hasOnUpdateService && selectedService.status !== "revoked" ? (
                  <>
                    <button
                      type="button"
                      style={SECONDARY_BUTTON_STYLE}
                      disabled={selectedBusy || Boolean(selectedConflict)}
                      onClick={() => onReauthorize(selectedService)}
                    >
                      Reauthorize
                    </button>
                    <button
                      ref={onRestrictToggleRef}
                      type="button"
                      data-binding-id={selectedService.binding_id}
                      style={SECONDARY_BUTTON_STYLE}
                      aria-expanded={restrictOpen}
                      disabled={selectedBusy || Boolean(selectedConflict)}
                      onClick={() => onToggleRestrict(selectedService)}
                    >
                      {restrictOpen ? "Close restrictions" : "Restrict access"}
                    </button>
                  </>
                ) : null}

                {hasOnRevokeService && selectedService.status !== "revoked" ? (
                  <button
                    ref={onDisconnectToggleRef}
                    type="button"
                    data-binding-id={selectedService.binding_id}
                    style={DANGER_BUTTON_STYLE}
                    aria-expanded={disconnectOpen}
                    disabled={selectedBusy || Boolean(selectedConflict)}
                    onClick={() => onToggleDisconnect(selectedService)}
                  >
                    Disconnect service
                  </button>
                ) : null}
              </div>

              {restrictOpen ? (
                <form
                  aria-label="Restrict service scopes, bots, and rooms"
                  style={{
                    ...CARD_STYLE,
                    backgroundColor: "var(--nw-rail-bg)",
                    borderColor: "var(--nw-hairline-amber)",
                  }}
                  onSubmit={onRestrictSubmit(selectedService)}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      event.preventDefault();
                      onCloseRestrict();
                    }
                  }}
                >
                  <h4 style={{ ...TITLE_STYLE, fontSize: "var(--nw-size-ui-base)" }}>
                    Restrict scopes, bots, and rooms
                  </h4>
                  {restrictValidationError ? (
                    <div role="alert" style={ALERT_STYLE}>
                      {restrictValidationError}
                    </div>
                  ) : null}

                  <fieldset style={FIELDSET_STYLE}>
                    <legend style={LEGEND_STYLE}>Read-only scopes</legend>
                    {scopesForProvider(selectedService.provider).map((item, idx) => (
                      <label key={item.scope} style={CHECKBOX_LABEL_STYLE}>
                        <input
                          ref={idx === 0 ? onRestrictFirstControlRef : undefined}
                          type="checkbox"
                          checked={draftScopes.includes(item.scope)}
                          onChange={() => onToggleDraftScope(item.scope)}
                        />
                        <span>
                          {item.label} ({item.scope})
                        </span>
                      </label>
                    ))}
                  </fieldset>

                  <fieldset style={FIELDSET_STYLE}>
                    <legend style={LEGEND_STYLE}>Permitted bots</legend>
                    {mergedBotOptions.length === 0 ? (
                      <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
                        No bots available to grant.
                      </p>
                    ) : (
                      mergedBotOptions.map((bot) => (
                        <label key={bot.id} style={CHECKBOX_LABEL_STYLE}>
                          <input
                            type="checkbox"
                            checked={draftBots.includes(bot.id)}
                            onChange={() => onToggleDraftBot(bot.id)}
                          />
                          <span>{bot.label}</span>
                        </label>
                      ))
                    )}
                  </fieldset>

                  <fieldset style={FIELDSET_STYLE}>
                    <legend style={LEGEND_STYLE}>Permitted rooms</legend>
                    {mergedRoomOptions.length === 0 ? (
                      <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
                        No rooms available to grant.
                      </p>
                    ) : (
                      mergedRoomOptions.map((room) => (
                        <label key={room.id} style={CHECKBOX_LABEL_STYLE}>
                          <input
                            type="checkbox"
                            checked={draftRooms.includes(room.id)}
                            onChange={() => onToggleDraftRoom(room.id)}
                          />
                          <span>{room.label}</span>
                        </label>
                      ))
                    )}
                  </fieldset>

                  <div style={ACTION_ROW_STYLE}>
                    <button type="submit" style={PRIMARY_BUTTON_STYLE} disabled={selectedBusy}>
                      Save restrictions
                    </button>
                    <button
                      type="button"
                      style={SECONDARY_BUTTON_STYLE}
                      onClick={onCloseRestrict}
                    >
                      Cancel
                    </button>
                  </div>
                </form>
              ) : null}

              {disconnectOpen ? (
                <div
                  role="region"
                  aria-label="Confirm service disconnect"
                  style={ALERT_STYLE}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      event.preventDefault();
                      onCloseDisconnect();
                    }
                  }}
                >
                  <strong>Disconnect {selectedService.account_label}?</strong>
                  <span>
                    Revocation takes effect immediately, blocks subsequent bot calls, and
                    invalidates pending disclosures sourced from this service.
                  </span>
                  {disconnectValidationError ? (
                    <div role="alert" style={ALERT_STYLE}>
                      {disconnectValidationError}
                    </div>
                  ) : null}
                  <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                    <span style={DT_STYLE}>Optional reason</span>
                    <input
                      type="text"
                      style={INPUT_STYLE}
                      value={disconnectReason}
                      placeholder="e.g. Rotating credentials"
                      onChange={(event) => onDisconnectReasonChange(event.target.value)}
                    />
                  </label>
                  <div style={ACTION_ROW_STYLE}>
                    <button
                      ref={onDisconnectConfirmRef}
                      type="button"
                      style={DANGER_BUTTON_STYLE}
                      disabled={selectedBusy}
                      onClick={() => onDisconnectConfirm(selectedService)}
                    >
                      Confirm disconnect
                    </button>
                    <button
                      type="button"
                      style={SECONDARY_BUTTON_STYLE}
                      onClick={onCloseDisconnect}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              ) : null}

              <div
                style={{
                  borderTop: "1px solid var(--nw-hairline)",
                  paddingTop: "var(--nw-space-sm)",
                  display: "flex",
                  flexDirection: "column",
                  gap: "var(--nw-space-xs)",
                  minWidth: 0,
                }}
              >
                <h4 style={{ ...DT_STYLE, margin: 0, color: "var(--nw-amber)" }}>
                  Recent sanitized activity
                </h4>
                {!selectedService.recent_activity || selectedService.recent_activity.length === 0 ? (
                  <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-compact)" }}>
                    No recent activity recorded.
                  </p>
                ) : (
                  <ul style={LIST_STYLE}>
                    {selectedService.recent_activity.map((entry) => (
                      <li
                        key={entry.activity_id}
                        style={{
                          padding: "8px",
                          backgroundColor: "var(--nw-rail-bg)",
                          border: "1px solid var(--nw-hairline)",
                          display: "flex",
                          flexDirection: "column",
                          gap: "4px",
                          minWidth: 0,
                          overflowWrap: "anywhere",
                        }}
                      >
                        <div style={ACTION_ROW_STYLE}>
                          <span style={BADGE_BASE_STYLE}>
                            {ACTIVITY_OUTCOME_LABELS[entry.outcome]}
                          </span>
                          <span style={SUBTITLE_STYLE}>{entry.occurred_at}</span>
                        </div>
                        <p style={{ margin: 0, color: "var(--nw-bone-2)", fontSize: "var(--nw-size-compact)" }}>
                          {entry.summary}
                        </p>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </article>
          ) : null}
        </div>
      )}
    </section>
  );
}

export function ServicesPanel({
  services,
  selectedBindingId = null,
  availableBots = [],
  availableRooms = [],
  loading = false,
  connecting = false,
  busyBindingIds,
  errorMessage = null,
  conflictByBindingId,
  announcement = null,
  onSelectService,
  onInspectService,
  onConnectService,
  onUpdateService,
  onRevokeService,
  onRefreshService,
  onRefreshAll,
}: ServicesPanelProps) {
  const headingId = useId();
  const connectPanelId = useId();

  const [uncontrolledSelectedId, setUncontrolledSelectedId] = useState<string | null>(
    services[0]?.binding_id ?? null,
  );

  // Connect form state
  const [connectOpen, setConnectOpen] = useState(false);
  const [connectProvider, setConnectProvider] = useState<PanelServiceProviderKind>("portfolio");
  const [connectLabel, setConnectLabel] = useState("");
  const [connectAccountRef, setConnectAccountRef] = useState("");
  const [connectVaultRef, setConnectVaultRef] = useState("");
  const [connectScopes, setConnectScopes] = useState<PanelServiceScope[]>(() =>
    defaultScopesForProvider("portfolio"),
  );
  const [connectValidationError, setConnectValidationError] = useState<string | null>(null);

  // Restrict editor state (bound to captured binding ID + revision)
  const [restrictTarget, setRestrictTarget] = useState<PanelDraftTarget | null>(null);
  const [draftScopes, setDraftScopes] = useState<PanelServiceScope[]>([]);
  const [draftBots, setDraftBots] = useState<string[]>([]);
  const [draftRooms, setDraftRooms] = useState<string[]>([]);
  const [restrictValidationError, setRestrictValidationError] = useState<string | null>(null);

  // Disconnect confirmation state (bound to captured binding ID + revision)
  const [disconnectTarget, setDisconnectTarget] = useState<PanelDraftTarget | null>(null);
  const [disconnectReason, setDisconnectReason] = useState("");
  const [disconnectValidationError, setDisconnectValidationError] = useState<string | null>(null);

  // Active draft refs so late async completions never clear/focus an unrelated binding's editor (F18, F26, F31)
  const activeRestrictTargetRef = useRef<PanelDraftTarget | null>(null);
  const activeDisconnectTargetRef = useRef<PanelDraftTarget | null>(null);
  const uncontrolledSelectedIdRef = useRef<string | null>(services[0]?.binding_id ?? null);

  const setRestrictDraftTarget = (next: PanelDraftTarget | null) => {
    activeRestrictTargetRef.current = next;
    setRestrictTarget(next);
  };

  const setDisconnectDraftTarget = (next: PanelDraftTarget | null) => {
    activeDisconnectTargetRef.current = next;
    setDisconnectTarget(next);
  };

  // Focus management refs (stable callbacks so typing/rerenders never steal focus)
  const connectToggleRef = useRef<HTMLButtonElement | null>(null);
  const connectLabelInputRef = useRef<HTMLInputElement | null>(null);
  const restrictToggleRef = useRef<HTMLButtonElement | null>(null);
  const restrictFirstControlRef = useRef<HTMLInputElement | null>(null);
  const disconnectToggleRef = useRef<HTMLButtonElement | null>(null);
  const disconnectConfirmRef = useRef<HTMLButtonElement | null>(null);
  const serviceItemRefs = useRef<Record<string, HTMLButtonElement | null>>({});

  const handleConnectToggleRef = useCallback((node: HTMLButtonElement | null) => {
    connectToggleRef.current = node;
  }, []);

  const handleConnectLabelInputRef = useCallback((node: HTMLInputElement | null) => {
    if (node && node !== connectLabelInputRef.current) {
      node.focus();
    }
    connectLabelInputRef.current = node;
  }, []);

  const handleRestrictToggleRef = useCallback((node: HTMLButtonElement | null) => {
    restrictToggleRef.current = node;
  }, []);

  const handleRestrictFirstControlRef = useCallback((node: HTMLInputElement | null) => {
    if (node && node !== restrictFirstControlRef.current) {
      node.focus();
    }
    restrictFirstControlRef.current = node;
  }, []);

  const handleDisconnectToggleRef = useCallback((node: HTMLButtonElement | null) => {
    disconnectToggleRef.current = node;
  }, []);

  const handleDisconnectConfirmRef = useCallback((node: HTMLButtonElement | null) => {
    if (node && node !== disconnectConfirmRef.current) {
      node.focus();
    }
    disconnectConfirmRef.current = node;
  }, []);

  const handleServiceItemRef = useCallback(
    (bindingId: string, node: HTMLButtonElement | null) => {
      serviceItemRefs.current[bindingId] = node;
    },
    [],
  );

  useEffect(() => {
    activeRestrictTargetRef.current = null;
    activeDisconnectTargetRef.current = null;
    setRestrictTarget(null);
    setDisconnectTarget(null);
    setDisconnectReason("");
    setRestrictValidationError(null);
    setDisconnectValidationError(null);
  }, [selectedBindingId]);

  // Clear stale draft refs/state if effective selection, binding existence, or revision changes (F26, F31)
  useEffect(() => {
    const requestedId =
      selectedBindingId ?? uncontrolledSelectedIdRef.current ?? services[0]?.binding_id ?? null;
    const effectiveSelected =
      services.find((item) => item.binding_id === requestedId) ?? services[0] ?? null;

    const activeRestrict = activeRestrictTargetRef.current;
    if (
      activeRestrict &&
      (!effectiveSelected ||
        effectiveSelected.binding_id !== activeRestrict.bindingId ||
        effectiveSelected.revision !== activeRestrict.revision ||
        effectiveSelected.status === "revoked")
    ) {
      activeRestrictTargetRef.current = null;
      setRestrictTarget(null);
      setRestrictValidationError(null);
    }

    const activeDisconnect = activeDisconnectTargetRef.current;
    if (
      activeDisconnect &&
      (!effectiveSelected ||
        effectiveSelected.binding_id !== activeDisconnect.bindingId ||
        effectiveSelected.revision !== activeDisconnect.revision ||
        effectiveSelected.status === "revoked")
    ) {
      activeDisconnectTargetRef.current = null;
      setDisconnectTarget(null);
      setDisconnectReason("");
      setDisconnectValidationError(null);
    }
  }, [selectedBindingId, services]);

  const handleSelectBinding = (bindingId: string) => {
    uncontrolledSelectedIdRef.current = bindingId;
    setUncontrolledSelectedId(bindingId);
    setRestrictDraftTarget(null);
    setDisconnectDraftTarget(null);
    setDisconnectReason("");
    setRestrictValidationError(null);
    setDisconnectValidationError(null);
    onSelectService?.(bindingId);
    void onInspectService?.(bindingId);
  };

  const handleServiceListKeyDown =
    (index: number): KeyboardEventHandler<HTMLButtonElement> =>
    (event: KeyboardEvent<HTMLButtonElement>) => {
      if (services.length === 0) {
        return;
      }
      let targetIndex: number | null = null;
      if (event.key === "ArrowDown") {
        targetIndex = (index + 1) % services.length;
      } else if (event.key === "ArrowUp") {
        targetIndex = (index - 1 + services.length) % services.length;
      } else if (event.key === "Home") {
        targetIndex = 0;
      } else if (event.key === "End") {
        targetIndex = services.length - 1;
      }
      if (targetIndex !== null) {
        event.preventDefault();
        const target = services[targetIndex];
        if (target) {
          handleSelectBinding(target.binding_id);
          serviceItemRefs.current[target.binding_id]?.focus();
        }
      }
    };

  const handleProviderChange = (provider: PanelServiceProviderKind) => {
    setConnectProvider(provider);
    setConnectScopes(defaultScopesForProvider(provider));
    setConnectValidationError(null);
  };

  const toggleConnectScope = (scope: PanelServiceScope) => {
    setConnectScopes((prev) =>
      prev.includes(scope) ? prev.filter((item) => item !== scope) : [...prev, scope],
    );
    setConnectValidationError(null);
  };

  const closeConnectForm = () => {
    setConnectOpen(false);
    setConnectValidationError(null);
    connectToggleRef.current?.focus();
  };

  const handleConnectSubmit: FormEventHandler<HTMLElement> = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    const label = connectLabel.trim();
    const accountRef = connectAccountRef.trim();
    const vaultRef = connectVaultRef.trim();

    if (!label) {
      setConnectValidationError("Enter a safe display label for this account.");
      return;
    }
    if (!accountRef) {
      setConnectValidationError("Enter an opaque safe account reference.");
      return;
    }
    if (!VAULT_REF_PATTERN.test(vaultRef)) {
      setConnectValidationError(
        "Vault reference must be an opaque broker handle starting with vlt_ (never a raw credential).",
      );
      return;
    }
    if (connectScopes.length === 0) {
      setConnectValidationError("Select at least one read-only scope.");
      return;
    }

    setConnectValidationError(null);
    void (async () => {
      try {
        const result = await onConnectService?.({
          provider: connectProvider,
          account_label: label,
          account_ref: accountRef,
          vault_ref: vaultRef,
          granted_scopes: [...connectScopes],
        });
        if (result === null || result === false) {
          return;
        }
        setConnectLabel("");
        setConnectAccountRef("");
        setConnectVaultRef("");
        setConnectOpen(false);
        connectToggleRef.current?.focus();
      } catch {
        setConnectValidationError("Unable to connect service. Check your inputs and try again.");
      }
    })();
  };

  const openRestrictEditor = (service: PanelServiceBinding) => {
    if (
      service.status === "revoked" ||
      busyBindingIds?.has(service.binding_id) ||
      Boolean(conflictByBindingId?.[service.binding_id])
    ) {
      return;
    }
    setDraftScopes([...service.granted_scopes]);
    setDraftBots([...service.permitted_bot_ids]);
    setDraftRooms([...service.permitted_room_ids]);
    setRestrictValidationError(null);
    setDisconnectDraftTarget(null);
    setDisconnectReason("");
    setDisconnectValidationError(null);
    setRestrictDraftTarget({ bindingId: service.binding_id, revision: service.revision });
  };

  const closeRestrictEditor = () => {
    setRestrictDraftTarget(null);
    setRestrictValidationError(null);
    restrictToggleRef.current?.focus();
  };

  const handleRestrictSubmit =
    (service: PanelServiceBinding): FormEventHandler<HTMLElement> =>
    (event: FormEvent<HTMLElement>) => {
      event.preventDefault();
      if (
        !restrictTarget ||
        restrictTarget.bindingId !== service.binding_id ||
        restrictTarget.revision !== service.revision ||
        service.status === "revoked" ||
        busyBindingIds?.has(service.binding_id) ||
        Boolean(conflictByBindingId?.[service.binding_id])
      ) {
        setRestrictDraftTarget(null);
        return;
      }
      if (draftScopes.length === 0) {
        setRestrictValidationError("Keep at least one read-only scope, or disconnect the service.");
        return;
      }
      const capturedTarget = restrictTarget;
      setRestrictValidationError(null);
      void (async () => {
        try {
          const result = await onUpdateService?.(capturedTarget.bindingId, {
            expected_revision: capturedTarget.revision,
            granted_scopes: [...draftScopes],
            permitted_bot_ids: [...draftBots],
            permitted_room_ids: [...draftRooms],
          });
          if (result === null || result === false) {
            return;
          }
          if (activeRestrictTargetRef.current === capturedTarget) {
            setRestrictDraftTarget(null);
            if (restrictToggleRef.current?.dataset.bindingId === capturedTarget.bindingId) {
              restrictToggleRef.current.focus();
            }
          }
        } catch {
          if (activeRestrictTargetRef.current === capturedTarget) {
            setRestrictValidationError(
              "Unable to save restrictions. Your selections have been preserved.",
            );
          }
        }
      })();
    };

  const handleReauthorize = (service: PanelServiceBinding) => {
    if (
      service.status === "revoked" ||
      busyBindingIds?.has(service.binding_id) ||
      Boolean(conflictByBindingId?.[service.binding_id])
    ) {
      return;
    }
    void onUpdateService?.(service.binding_id, {
      expected_revision: service.revision,
      renew_binding: true,
    });
  };

  const closeDisconnectConfirm = () => {
    setDisconnectDraftTarget(null);
    setDisconnectReason("");
    setDisconnectValidationError(null);
    disconnectToggleRef.current?.focus();
  };

  const handleDisconnectConfirm = (service: PanelServiceBinding) => {
    if (
      !disconnectTarget ||
      disconnectTarget.bindingId !== service.binding_id ||
      disconnectTarget.revision !== service.revision ||
      service.status === "revoked" ||
      busyBindingIds?.has(service.binding_id) ||
      Boolean(conflictByBindingId?.[service.binding_id])
    ) {
      setDisconnectDraftTarget(null);
      return;
    }
    const capturedTarget = disconnectTarget;
    setDisconnectValidationError(null);
    void (async () => {
      try {
        const result = await onRevokeService?.(capturedTarget.bindingId, {
          expected_revision: capturedTarget.revision,
          reason: disconnectReason.trim() || null,
        });
        if (result === null || result === false) {
          return;
        }
        if (activeDisconnectTargetRef.current === capturedTarget) {
          setDisconnectDraftTarget(null);
          setDisconnectReason("");
          if (disconnectToggleRef.current?.dataset.bindingId === capturedTarget.bindingId) {
            disconnectToggleRef.current.focus();
          }
        }
      } catch {
        if (activeDisconnectTargetRef.current === capturedTarget) {
          setDisconnectValidationError(
            "Unable to disconnect service. Refresh state or try again.",
          );
        }
      }
    })();
  };

  return (
    <ServicesPanelView
      headingId={headingId}
      connectPanelId={connectPanelId}
      services={services}
      selectedBindingId={selectedBindingId}
      uncontrolledSelectedId={uncontrolledSelectedId}
      availableBots={availableBots}
      availableRooms={availableRooms}
      loading={loading}
      connecting={connecting}
      busyBindingIds={busyBindingIds}
      conflictByBindingId={conflictByBindingId}
      errorMessage={errorMessage}
      announcement={announcement}
      hasOnRefreshAll={Boolean(onRefreshAll)}
      hasOnConnectService={Boolean(onConnectService)}
      hasOnUpdateService={Boolean(onUpdateService)}
      hasOnRevokeService={Boolean(onRevokeService)}
      hasOnRefreshService={Boolean(onRefreshService)}
      connectOpen={connectOpen}
      connectProvider={connectProvider}
      connectLabel={connectLabel}
      connectAccountRef={connectAccountRef}
      connectVaultRef={connectVaultRef}
      connectScopes={connectScopes}
      connectValidationError={connectValidationError}
      restrictTarget={restrictTarget}
      draftScopes={draftScopes}
      draftBots={draftBots}
      draftRooms={draftRooms}
      restrictValidationError={restrictValidationError}
      disconnectTarget={disconnectTarget}
      disconnectReason={disconnectReason}
      disconnectValidationError={disconnectValidationError}
      onConnectToggleRef={handleConnectToggleRef}
      onConnectLabelInputRef={handleConnectLabelInputRef}
      onRestrictToggleRef={handleRestrictToggleRef}
      onRestrictFirstControlRef={handleRestrictFirstControlRef}
      onDisconnectToggleRef={handleDisconnectToggleRef}
      onDisconnectConfirmRef={handleDisconnectConfirmRef}
      onServiceItemRef={handleServiceItemRef}
      onRefreshAll={() => void onRefreshAll?.()}
      onToggleConnect={() => {
        if (connectOpen) {
          closeConnectForm();
        } else {
          setConnectOpen(true);
        }
      }}
      onCloseConnect={closeConnectForm}
      onConnectProviderChange={handleProviderChange}
      onConnectLabelChange={setConnectLabel}
      onConnectAccountRefChange={setConnectAccountRef}
      onConnectVaultRefChange={setConnectVaultRef}
      onToggleConnectScope={toggleConnectScope}
      onConnectSubmit={handleConnectSubmit}
      onSelectBinding={handleSelectBinding}
      onServiceListKeyDown={handleServiceListKeyDown}
      onRefreshSelectedService={(bindingId) => void onRefreshService?.(bindingId)}
      onReauthorize={handleReauthorize}
      onToggleRestrict={(service) => {
        if (
          restrictTarget &&
          restrictTarget.bindingId === service.binding_id &&
          restrictTarget.revision === service.revision
        ) {
          closeRestrictEditor();
        } else {
          openRestrictEditor(service);
        }
      }}
      onCloseRestrict={closeRestrictEditor}
      onToggleDraftScope={(scope) =>
        setDraftScopes((prev) =>
          prev.includes(scope) ? prev.filter((s) => s !== scope) : [...prev, scope],
        )
      }
      onToggleDraftBot={(botId) =>
        setDraftBots((prev) =>
          prev.includes(botId) ? prev.filter((id) => id !== botId) : [...prev, botId],
        )
      }
      onToggleDraftRoom={(roomId) =>
        setDraftRooms((prev) =>
          prev.includes(roomId) ? prev.filter((id) => id !== roomId) : [...prev, roomId],
        )
      }
      onRestrictSubmit={handleRestrictSubmit}
      onToggleDisconnect={(service) => {
        if (
          disconnectTarget &&
          disconnectTarget.bindingId === service.binding_id &&
          disconnectTarget.revision === service.revision
        ) {
          closeDisconnectConfirm();
        } else {
          setRestrictDraftTarget(null);
          setDisconnectReason("");
          setDisconnectValidationError(null);
          setDisconnectDraftTarget({ bindingId: service.binding_id, revision: service.revision });
        }
      }}
      onCloseDisconnect={closeDisconnectConfirm}
      onDisconnectReasonChange={setDisconnectReason}
      onDisconnectConfirm={handleDisconnectConfirm}
    />
  );
}
