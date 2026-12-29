import { useCallback, useEffect, useId, useRef } from "react";
import type { CSSProperties, KeyboardEvent } from "react";
import { CloseIcon, RebriefIcon } from "./components/Icons";
import "./nightwire/privacy.css";

import {
  DeletionStatusPanel,
  type PanelDeletionConflictNotice,
  type PanelDeletionStatusRecord,
  type PanelMemoryForgetReceipt,
  type PanelRoomPromoteInput,
  type PanelRoomRenewInput,
} from "./components/DeletionStatusPanel";
import {
  DisclosureApprovalCard,
  type CardDisclosureConflictNotice,
  type CardDisclosureDecisionInput,
  type CardDisclosureProposal,
} from "./components/DisclosureApprovalCard";
import {
  MemoryCitationChip,
  MemoryPanel,
  RoomMemorySettings,
  type PanelMemoryCitation,
  type PanelMemoryConfirmationStatus,
  type PanelMemoryConflictNotice,
  type PanelMemoryCorrectInput,
  type PanelMemoryCreateInput,
  type PanelMemoryItem,
  type PanelMemoryScope,
  type PanelMemorySuggestion,
  type PanelMemorySuggestionDecisionInput,
  type PanelMemoryUpdateInput,
  type PanelPrivacyExport,
  type PanelPrivacyExportInput,
  type PanelRoomPrivacyPolicy,
  type PanelRoomPrivacyPolicyUpdateInput,
} from "./components/MemoryPanel";
import {
  ServicesPanel,
  type PanelServiceBinding,
  type PanelServiceConflictNotice,
  type PanelServiceConnectInput,
  type PanelServiceRevokeInput,
  type PanelServiceUpdateInput,
} from "./components/ServicesPanel";
import {
  useMemoryControls,
  type MemoryAuthorizationLossReason,
} from "./hooks/useMemoryControls";
import {
  usePrivacyServices,
  type PrivacyAuthorizationLossReason,
} from "./hooks/usePrivacyServices";

export type PrivacyDrawerTab = "services" | "memory" | "room_privacy" | "deletions";
export type InitialPrivacyDrawerTab = PrivacyDrawerTab | "disclosures";
export type PrivacyControllerAuthLossReason =
  | PrivacyAuthorizationLossReason
  | MemoryAuthorizationLossReason;

export interface MastheadPrivacyTriggerProps {
  readonly open: boolean;
  readonly pendingCount: number;
  readonly controlsId: string;
  readonly onToggle: () => void;
  readonly buttonRef: (element: HTMLButtonElement | null) => void;
}

export interface AppPrivacyDrawerViewProps {
  readonly drawerOpen: boolean;
  readonly drawerPanelId: string;
  readonly activeTab: PrivacyDrawerTab;
  readonly activeRoomId: string | null;
  readonly activeRoomTitle: string | null;
  readonly roomRevision: number;
  readonly roomExpiresAt: string | null;
  readonly activeCitations: readonly PanelMemoryCitation[];
  readonly services: readonly PanelServiceBinding[];
  readonly selectedBindingId: string | null;
  readonly disclosures: readonly CardDisclosureProposal[];
  readonly pendingDisclosureCount: number;
  readonly servicesLoading: boolean;
  readonly servicesConnecting: boolean;
  readonly busyBindingIds: ReadonlySet<string>;
  readonly busyDisclosureIds: ReadonlySet<string>;
  readonly servicesErrorDetail: string | null;
  readonly conflictByBindingId: Readonly<Record<string, PanelServiceConflictNotice>>;
  readonly conflictByDisclosureId: Readonly<Record<string, CardDisclosureConflictNotice>>;
  readonly servicesAnnouncement: string | null;
  readonly onSelectService: (bindingId: string) => void;
  readonly onInspectService: (bindingId: string) => Promise<unknown> | void;
  readonly onConnectService: (request: PanelServiceConnectInput) => Promise<unknown> | void;
  readonly onUpdateService: (
    bindingId: string,
    request: PanelServiceUpdateInput,
  ) => Promise<unknown> | void;
  readonly onRevokeService: (
    bindingId: string,
    request: PanelServiceRevokeInput,
  ) => Promise<unknown> | void;
  readonly onRefreshService: (bindingId: string) => Promise<unknown> | void;
  readonly onDecideDisclosure: (
    disclosureId: string,
    request: CardDisclosureDecisionInput,
  ) => Promise<unknown> | void;
  readonly onRefreshDisclosure: (disclosureId: string) => Promise<unknown> | void;
  readonly onRefreshServicesAll: () => Promise<unknown> | void;
  readonly memories: readonly PanelMemoryItem[];
  readonly selectedMemoryId: string | null;
  readonly selectedMemory: PanelMemoryItem | null;
  readonly suggestions: readonly PanelMemorySuggestion[];
  readonly pendingSuggestionCount: number;
  readonly deletions: readonly PanelDeletionStatusRecord[];
  readonly outstandingDeletionCount: number;
  readonly completedDeletionCount: number;
  readonly backupRetentionDays: number;
  readonly backupRetentionNotice: string;
  readonly roomPrivacyPolicy: PanelRoomPrivacyPolicy | null;
  readonly promotedRoomRevision: number | null;
  readonly promotedRoomExpiresAt: string | null;
  readonly lastForgetResult: PanelMemoryForgetReceipt | null;
  readonly lastExport: PanelPrivacyExport | null;
  readonly scopeFilter: PanelMemoryScope | "all";
  readonly confirmationFilter: PanelMemoryConfirmationStatus | "all";
  readonly includeSuperseded: boolean;
  readonly includeExcluded: boolean;
  readonly searchQuery: string;
  readonly memoryLoading: boolean;
  readonly memoryCreating: boolean;
  readonly memoryExporting: boolean;
  readonly updatingPolicy: boolean;
  readonly promotingRoom: boolean;
  readonly renewingRoom: boolean;
  readonly busyMemoryIds: ReadonlySet<string>;
  readonly busySuggestionIds: ReadonlySet<string>;
  readonly memoryErrorDetail: string | null;
  readonly conflictByMemoryId: Readonly<Record<string, PanelMemoryConflictNotice>>;
  readonly conflictBySuggestionId: Readonly<Record<string, PanelMemoryConflictNotice>>;
  readonly policyConflict: PanelMemoryConflictNotice | null;
  readonly roomLifecycleConflict: PanelDeletionConflictNotice | null;
  readonly memoryAnnouncement: string | null;
  readonly onSelectMemory: (memoryId: string) => void;
  readonly onInspectMemory: (memoryId: string) => Promise<unknown> | void;
  readonly onScopeFilterChange: (scope: PanelMemoryScope | "all") => void;
  readonly onConfirmationFilterChange: (status: PanelMemoryConfirmationStatus | "all") => void;
  readonly onIncludeSupersededChange: (value: boolean) => void;
  readonly onIncludeExcludedChange: (value: boolean) => void;
  readonly onSearchQueryChange: (query: string) => void;
  readonly onSaveMemory: (request: PanelMemoryCreateInput) => Promise<unknown> | void;
  readonly onUpdateMemory: (
    memoryId: string,
    request: PanelMemoryUpdateInput,
  ) => Promise<unknown> | void;
  readonly onCorrectMemory: (
    memoryId: string,
    request: PanelMemoryCorrectInput,
  ) => Promise<unknown> | void;
  readonly onForgetMemory: (
    memoryId: string,
    options?: { readonly expected_revision?: number },
  ) => Promise<unknown> | void;
  readonly onDecideSuggestion: (
    suggestionId: string,
    request: PanelMemorySuggestionDecisionInput,
  ) => Promise<unknown> | void;
  readonly onExportMemories: (request: PanelPrivacyExportInput) => Promise<unknown> | void;
  readonly onClearExport: () => void;
  readonly onUpdateRoomPrivacyPolicy: (
    request: PanelRoomPrivacyPolicyUpdateInput,
  ) => Promise<unknown> | void;
  readonly onPromoteTemporaryRoom: (request: PanelRoomPromoteInput) => Promise<unknown> | void;
  readonly onRenewTemporaryRoom: (request: PanelRoomRenewInput) => Promise<unknown> | void;
  readonly onRefreshMemory: (memoryId: string) => Promise<unknown> | void;
  readonly onRefreshSuggestion: (suggestionId: string) => Promise<unknown> | void;
  readonly onRefreshPolicy: () => Promise<unknown> | void;
  readonly onRefreshDeletions: () => Promise<unknown> | void;
  readonly onRefreshMemoryAll: () => Promise<unknown> | void;
  readonly onPendingDisclosureCountChange?: (count: number) => void;
  readonly onCloseDrawer: () => void;
  readonly onSelectTab: (tab: PrivacyDrawerTab) => void;
  readonly onCloseButtonRef: (element: HTMLButtonElement | null) => void;
}

const PRIVACY_TABS: ReadonlyArray<{
  readonly id: PrivacyDrawerTab;
  readonly label: string;
}> = [
  { id: "services", label: "Services" },
  { id: "memory", label: "Memory" },
  { id: "room_privacy", label: "Room privacy" },
  { id: "deletions", label: "Exports & deletion" },
];

const SECONDARY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-ink)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 12px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-note)",
  cursor: "pointer",
};

const PRIMARY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-accent)",
  color: "var(--nw-action-ink)",
  border: "1px solid var(--nw-mast-rule)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 12px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 600,
  cursor: "pointer",
};

const SECTION_BOX_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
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

const LABEL_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  color: "var(--nw-dim)",
};

function buildCitationFromMemory(memory: PanelMemoryItem): PanelMemoryCitation {
  return {
    citation_id: `cit_${memory.memory_id}`,
    memory_id: memory.memory_id,
    visibility: memory.visibility,
    version: memory.version,
    scope: memory.scope,
    owner_principal_id: memory.owner_principal_id,
    subject: memory.subject,
    excerpt: memory.content.slice(0, 240),
    origin_evidence_ref: memory.origin_evidence_ref,
    confirmation_status: memory.confirmation_status,
    display_label: memory.subject.slice(0, 160),
    recorded_at: memory.created_at,
    recalled_at: memory.updated_at,
  };
}

const FOCUSABLE_SELECTOR =
  'a[href], summary, button:not([disabled]):not([tabindex="-1"]), input:not([disabled]):not([tabindex="-1"]), select:not([disabled]):not([tabindex="-1"]), textarea:not([disabled]):not([tabindex="-1"]), [tabindex]:not([tabindex="-1"])';

function isVisibleFocusable(element: HTMLElement): boolean {
  if (element.hasAttribute("disabled")) {
    return false;
  }
  if (element.getAttribute("aria-hidden") === "true") {
    return false;
  }
  if (element.closest("[hidden]")) {
    return false;
  }
  return true;
}

interface AppPrivacyDrawerInnerProps extends AppPrivacyDrawerViewProps {
  readonly baseId: string;
  readonly drawerHeadingId: string;
  readonly onDrawerContainerRef: (element: HTMLElement | null) => void;
  readonly onDrawerKeyDown: (event: KeyboardEvent<HTMLElement>) => void;
  readonly onTabButtonRef: (tab: PrivacyDrawerTab, element: HTMLButtonElement | null) => void;
  readonly onTabKeyDown: (index: number) => (event: KeyboardEvent<HTMLButtonElement>) => void;
}

function AppPrivacyDrawerInner({
  baseId,
  drawerHeadingId,
  drawerPanelId,
  drawerOpen,
  activeTab,
  activeRoomId,
  activeRoomTitle,
  roomRevision,
  roomExpiresAt,
  activeCitations,
  services,
  selectedBindingId,
  disclosures,
  pendingDisclosureCount,
  servicesLoading,
  servicesConnecting,
  busyBindingIds,
  busyDisclosureIds,
  servicesErrorDetail,
  conflictByBindingId,
  conflictByDisclosureId,
  servicesAnnouncement,
  onSelectService,
  onInspectService,
  onConnectService,
  onUpdateService,
  onRevokeService,
  onRefreshService,
  onDecideDisclosure,
  onRefreshDisclosure,
  onRefreshServicesAll,
  memories,
  selectedMemoryId,
  selectedMemory,
  suggestions,
  pendingSuggestionCount,
  deletions,
  outstandingDeletionCount,
  completedDeletionCount,
  backupRetentionDays,
  backupRetentionNotice,
  roomPrivacyPolicy,
  promotedRoomRevision,
  promotedRoomExpiresAt,
  lastForgetResult,
  lastExport,
  scopeFilter,
  confirmationFilter,
  includeSuperseded,
  includeExcluded,
  searchQuery,
  memoryLoading,
  memoryCreating,
  memoryExporting,
  updatingPolicy,
  promotingRoom,
  renewingRoom,
  busyMemoryIds,
  busySuggestionIds,
  memoryErrorDetail,
  conflictByMemoryId,
  conflictBySuggestionId,
  policyConflict,
  roomLifecycleConflict,
  memoryAnnouncement,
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
  onPromoteTemporaryRoom,
  onRenewTemporaryRoom,
  onRefreshMemory,
  onRefreshSuggestion,
  onRefreshPolicy,
  onRefreshDeletions,
  onRefreshMemoryAll,
  onCloseDrawer,
  onSelectTab,
  onCloseButtonRef,
  onDrawerContainerRef,
  onDrawerKeyDown,
  onTabButtonRef,
  onTabKeyDown,
}: AppPrivacyDrawerInnerProps) {
  if (!drawerOpen) {
    return null;
  }

  const citationsToRender: readonly PanelMemoryCitation[] =
    activeCitations.length > 0
      ? activeCitations
      : selectedMemory
        ? [buildCitationFromMemory(selectedMemory)]
        : [];

  const effectiveRevision = promotedRoomRevision ?? roomRevision;
  const effectiveExpiresAt = promotedRoomExpiresAt ?? roomExpiresAt;
  const scopeLabel = activeRoomId ? activeRoomTitle?.trim() || activeRoomId : "No active room";

  return (
    <aside
      aria-label="Privacy and memory controls"
      className="tq-privacy-backdrop"
      data-testid="privacy-drawer-backdrop"
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          onCloseDrawer();
        }
      }}
    >
      <div
        ref={onDrawerContainerRef}
        id={drawerPanelId}
        role="dialog"
        aria-modal="true"
        aria-labelledby={drawerHeadingId}
        data-testid="privacy-drawer"
        data-scoped-room-id={activeRoomId ?? ""}
        data-scoped-room-revision={String(effectiveRevision)}
        className="tq-privacy"
        onKeyDown={onDrawerKeyDown}
      >
        <div className="tq-privacy-heading">
          <h2 id={drawerHeadingId}>Privacy</h2>
          <span data-testid="privacy-scope-banner" title={activeRoomId ?? undefined}>
            {scopeLabel}
            {activeRoomId && <span className="nw-sr-only"> · {activeRoomId} · Revision {effectiveRevision}</span>}
          </span>
          <button
            ref={onCloseButtonRef}
            type="button"
            data-testid="privacy-drawer-close"
            aria-label="Close privacy"
            title="Close privacy (Esc)"
            onClick={onCloseDrawer}
          >
            <CloseIcon size={21} />
          </button>
        </div>

        <div role="tablist" aria-label="Privacy control sections" className="tq-privacy-tabs">
          {PRIVACY_TABS.map((tab, index) => {
            const selected = activeTab === tab.id;
            const tabId = `${baseId}-tab-${tab.id}`;
            const panelId = `${baseId}-panel-${tab.id}`;
            return (
              <button
                key={tab.id}
                id={tabId}
                ref={(node) => onTabButtonRef(tab.id, node)}
                type="button"
                role="tab"
                data-privacy-tab={tab.id}
                aria-selected={selected}
                aria-controls={panelId}
                tabIndex={selected ? 0 : -1}
                onClick={() => onSelectTab(tab.id)}
                onKeyDown={onTabKeyDown(index)}
              >
                {tab.label}
                {tab.id === "room_privacy" && pendingDisclosureCount > 0
                  ? ` (${pendingDisclosureCount})`
                  : ""}
                {tab.id === "memory" && pendingSuggestionCount > 0
                  ? ` (${pendingSuggestionCount})`
                  : ""}
              </button>
            );
          })}
        </div>

        <div className="tq-privacy-body" key={activeTab}>
          <div
            id={`${baseId}-panel-services`}
            role="tabpanel"
            aria-labelledby={`${baseId}-tab-services`}
            hidden={activeTab !== "services"}
          >
            {activeTab === "services" ? (
              <ServicesPanel
                services={services}
                selectedBindingId={selectedBindingId}
                loading={servicesLoading}
                connecting={servicesConnecting}
                busyBindingIds={busyBindingIds}
                errorMessage={servicesErrorDetail}
                conflictByBindingId={conflictByBindingId}
                announcement={servicesAnnouncement}
                onSelectService={onSelectService}
                onInspectService={onInspectService}
                onConnectService={onConnectService}
                onUpdateService={onUpdateService}
                onRevokeService={onRevokeService}
                onRefreshService={onRefreshService}
                onRefreshAll={onRefreshServicesAll}
              />
            ) : null}
          </div>

          <div
            id={`${baseId}-panel-memory`}
            role="tabpanel"
            aria-labelledby={`${baseId}-tab-memory`}
            hidden={activeTab !== "memory"}
          >
            {activeTab === "memory" ? (
              <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-md)" }}>
                {citationsToRender.length > 0 ? (
                  <div
                    role="region"
                    aria-label="Active memory citations"
                    style={SECTION_BOX_STYLE}
                    data-testid="active-memory-citations"
                  >
                    <strong style={LABEL_STYLE}>Memory sources</strong>
                    <div style={{ display: "flex", flexWrap: "wrap", gap: "8px", minWidth: 0 }}>
                      {citationsToRender.map((citation) => (
                        <MemoryCitationChip key={citation.citation_id} citation={citation} />
                      ))}
                    </div>
                  </div>
                ) : null}

                <MemoryPanel
                  memories={memories}
                  selectedMemoryId={selectedMemoryId}
                  suggestions={suggestions}
                  roomPrivacyPolicy={roomPrivacyPolicy}
                  activeRoomId={activeRoomId}
                  scopeFilter={scopeFilter}
                  confirmationFilter={confirmationFilter}
                  includeSuperseded={includeSuperseded}
                  includeExcluded={includeExcluded}
                  searchQuery={searchQuery}
                  loading={memoryLoading}
                  creating={memoryCreating}
                  exporting={memoryExporting}
                  updatingPolicy={updatingPolicy}
                  busyMemoryIds={busyMemoryIds}
                  busySuggestionIds={busySuggestionIds}
                  errorMessage={memoryErrorDetail}
                  conflictByMemoryId={conflictByMemoryId}
                  conflictBySuggestionId={conflictBySuggestionId}
                  policyConflict={policyConflict}
                  lastExport={lastExport}
                  announcement={memoryAnnouncement}
                  onSelectMemory={onSelectMemory}
                  onInspectMemory={onInspectMemory}
                  onScopeFilterChange={onScopeFilterChange}
                  onConfirmationFilterChange={onConfirmationFilterChange}
                  onIncludeSupersededChange={onIncludeSupersededChange}
                  onIncludeExcludedChange={onIncludeExcludedChange}
                  onSearchQueryChange={onSearchQueryChange}
                  onSaveMemory={onSaveMemory}
                  onUpdateMemory={onUpdateMemory}
                  onCorrectMemory={onCorrectMemory}
                  onForgetMemory={onForgetMemory}
                  onDecideSuggestion={onDecideSuggestion}
                  onExportMemories={onExportMemories}
                  onClearExport={onClearExport}
                  onUpdateRoomPrivacyPolicy={onUpdateRoomPrivacyPolicy}
                  onRefreshMemory={onRefreshMemory}
                  onRefreshSuggestion={onRefreshSuggestion}
                  onRefreshPolicy={onRefreshPolicy}
                  onRefreshAll={onRefreshMemoryAll}
                />
              </div>
            ) : null}
          </div>

          <div
            id={`${baseId}-panel-room_privacy`}
            role="tabpanel"
            aria-labelledby={`${baseId}-tab-room_privacy`}
            hidden={activeTab !== "room_privacy"}
          >
            {activeTab === "room_privacy" ? (
              <div className="tq-room-privacy">
                <section aria-label="Room privacy policy" data-testid="room-privacy-section">
                  <div className="tq-privacy-row">
                    <h3>Room policy</h3>
                    <button
                      type="button"
                      aria-label="Refresh policy"
                      disabled={!activeRoomId || memoryLoading}
                      onClick={() => void onRefreshPolicy()}
                    >
                      <RebriefIcon size={16} /> Refresh
                    </button>
                  </div>
                  {activeRoomId ? (
                    <div className="tq-privacy-version">
                      {roomPrivacyPolicy && (
                        <>
                          <span>{roomPrivacyPolicy.room_kind === "temporary" ? "Temporary" : "Persistent"} room</span>
                          <span>Policy v{roomPrivacyPolicy.policy_version}</span>
                        </>
                      )}
                      <span>Revision {effectiveRevision}</span>
                    </div>
                  ) : <p>Select a room to check its privacy settings.</p>}
                  {policyConflict ? (
                    <div
                      role="alert"
                      style={{
                        padding: "8px 10px",
                        border: "1px solid var(--nw-dissent-red)",
                        backgroundColor: "var(--nw-dissent-tint)",
                        color: "var(--nw-dissent-ink)",
                        fontSize: "var(--nw-size-note)",
                      }}
                    >
                      Conflict ({policyConflict.code}): {policyConflict.detail}
                    </div>
                  ) : null}

                  {roomPrivacyPolicy ? (
                    <>
                      <dl>
                        <dt>Processing</dt>
                        <dd>{roomPrivacyPolicy.local_only_processing ? "Local only" : "Brokered"}</dd>
                        <dt>Paid AI</dt>
                        <dd>Disabled in v1</dd>
                        <dt>Approval before sharing</dt>
                        <dd>Required</dd>
                        <dt>Service access</dt>
                        <dd>{roomPrivacyPolicy.allow_service_invocations ? "Allowed" : "Disabled"}</dd>
                      </dl>
                      <p className="tq-privacy-providers">
                        {roomPrivacyPolicy.allowed_service_providers.length > 0
                          ? `Allowed providers · ${roomPrivacyPolicy.allowed_service_providers.join(", ")}`
                          : "No external providers allowed"}
                      </p>

                      <div className="tq-privacy-memory">
                        <h3>Memory</h3>
                        <RoomMemorySettings
                          policy={roomPrivacyPolicy}
                          disabled={updatingPolicy || Boolean(policyConflict)}
                          onUpdate={onUpdateRoomPrivacyPolicy}
                        />
                      </div>

                      {roomPrivacyPolicy.temporary_room_rules ? (
                        <p style={{ margin: 0, fontSize: "var(--nw-size-note)", color: "var(--nw-accent)" }}>
                          {roomPrivacyPolicy.temporary_room_rules.survival_notice}
                        </p>
                      ) : null}
                    </>
                  ) : activeRoomId ? (
                    <p>{memoryLoading ? "Loading room policy…" : "Room policy unavailable."}</p>
                  ) : null}
                </section>

                <section
                  aria-label="Disclosure approval requests"
                  data-testid="disclosures-section"
                >
                  <div className="tq-privacy-row">
                    <h3>Sharing requests</h3>
                    <span>{pendingDisclosureCount} pending</span>
                  </div>
                  {disclosures.length === 0 ? (
                    <p>No pending or recorded disclosure approval requests for this room.</p>
                  ) : (
                    disclosures.map((proposal) => (
                      <DisclosureApprovalCard
                        key={proposal.disclosure_id}
                        proposal={proposal}
                        destinationRoomTitle={activeRoomTitle ?? undefined}
                        busy={busyDisclosureIds.has(proposal.disclosure_id)}
                        conflict={conflictByDisclosureId[proposal.disclosure_id] ?? null}
                        onDecide={onDecideDisclosure}
                        onRefreshState={onRefreshDisclosure}
                      />
                    ))
                  )}
                </section>
                {activeRoomId && (
                  <details>
                    <summary>Room details</summary>
                    <p>Room ID · {activeRoomId}</p>
                  </details>
                )}
              </div>
            ) : null}
          </div>

          <div
            id={`${baseId}-panel-deletions`}
            role="tabpanel"
            aria-labelledby={`${baseId}-tab-deletions`}
            hidden={activeTab !== "deletions"}
          >
            {activeTab === "deletions" ? (
              <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-md)" }}>
                <section
                  aria-label="Privacy exports"
                  data-testid="privacy-exports-section"
                  className="tq-privacy-exports"
                >
                  <h3>Export memories</h3>
                  <p style={{ margin: 0, fontSize: "var(--nw-size-compact)", color: "var(--nw-dim)" }}>
                    Includes saved memories and their history. Excludes forgotten entries and vault secrets.
                  </p>
                  <div style={{ display: "flex", flexWrap: "wrap", gap: "8px" }}>
                    <button
                      type="button"
                      disabled={memoryExporting}
                      style={PRIMARY_BUTTON_STYLE}
                      onClick={() => void onExportMemories({ format: "json" })}
                    >
                      {memoryExporting ? "Exporting…" : "Export JSON"}
                    </button>
                    <button
                      type="button"
                      disabled={memoryExporting}
                      style={SECONDARY_BUTTON_STYLE}
                      onClick={() => void onExportMemories({ format: "json_with_markdown" })}
                    >
                      Export JSON + Markdown
                    </button>
                    {lastExport ? (
                      <button
                        type="button"
                        style={SECONDARY_BUTTON_STYLE}
                        onClick={onClearExport}
                      >
                        Clear receipt
                      </button>
                    ) : null}
                  </div>
                  {lastExport ? (
                    <div
                      data-testid="privacy-export-receipt"
                      style={{
                        padding: "8px 10px",
                        border: "1px solid var(--nw-hairline-accent)",
                        backgroundColor: "var(--nw-card-bg)",
                        fontFamily: "var(--nw-font-ui)",
                        fontSize: "var(--nw-size-note)",
                        color: "var(--nw-ink)",
                      }}
                    >
                      Export {lastExport.export_id} · {lastExport.memory_count} items · Vault values
                      excluded: {lastExport.vault_values_excluded ? "Yes" : "No"}
                    </div>
                  ) : null}
                </section>

                <DeletionStatusPanel
                  deletions={deletions}
                  outstandingCount={outstandingDeletionCount}
                  completedCount={completedDeletionCount}
                  backupRetentionDays={backupRetentionDays}
                  backupRetentionNotice={backupRetentionNotice}
                  lastForgetResult={lastForgetResult}
                  roomPolicy={roomPrivacyPolicy}
                  roomRevision={effectiveRevision}
                  roomExpiresAt={effectiveExpiresAt}
                  loading={memoryLoading}
                  promotingRoom={promotingRoom}
                  renewingRoom={renewingRoom}
                  roomLifecycleConflict={roomLifecycleConflict}
                  errorMessage={memoryErrorDetail}
                  announcement={memoryAnnouncement}
                  onRefreshDeletions={onRefreshDeletions}
                  onPromoteTemporaryRoom={onPromoteTemporaryRoom}
                  onRenewTemporaryRoom={onRenewTemporaryRoom}
                  onRefreshRoomPolicy={onRefreshPolicy}
                />
              </div>
            ) : null}
          </div>
        </div>
      </div>
    </aside>
  );
}

export function AppPrivacyDrawerView(props: AppPrivacyDrawerViewProps) {
  const baseId = useId();
  const drawerHeadingId = useId();
  const drawerContainerRef = useRef<HTMLElement | null>(null);
  const tabRefs = useRef<Partial<Record<PrivacyDrawerTab, HTMLButtonElement | null>>>({});

  const { onPendingDisclosureCountChange, pendingDisclosureCount, onCloseDrawer } = props;
  useEffect(() => {
    onPendingDisclosureCountChange?.(pendingDisclosureCount);
  }, [onPendingDisclosureCountChange, pendingDisclosureCount]);

  const handleDrawerContainerRef = useCallback((node: HTMLElement | null) => {
    drawerContainerRef.current = node;
  }, []);

  const handleDrawerKeyDown = useCallback(
    (event: KeyboardEvent<HTMLElement>) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onCloseDrawer();
        return;
      }
      if (event.key === "Tab") {
        const container = drawerContainerRef.current;
        if (!container) {
          return;
        }
        const focusables = Array.from(
          container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR),
        ).filter(isVisibleFocusable);
        if (focusables.length === 0) {
          event.preventDefault();
          return;
        }
        const first = focusables[0]!;
        const last = focusables[focusables.length - 1]!;
        const active =
          document.activeElement instanceof HTMLElement ? document.activeElement : null;
        if (event.shiftKey) {
          if (!active || active === first || !container.contains(active)) {
            event.preventDefault();
            last.focus();
          }
        } else if (!active || active === last || !container.contains(active)) {
          event.preventDefault();
          first.focus();
        }
      }
    },
    [onCloseDrawer],
  );

  const handleTabButtonRef = useCallback(
    (tab: PrivacyDrawerTab, node: HTMLButtonElement | null) => {
      tabRefs.current[tab] = node;
    },
    [],
  );

  const handleTabKeyDown = (index: number) => (event: KeyboardEvent<HTMLButtonElement>) => {
    let nextIndex = index;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") {
      nextIndex = (index + 1) % PRIVACY_TABS.length;
    } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
      nextIndex = (index - 1 + PRIVACY_TABS.length) % PRIVACY_TABS.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = PRIVACY_TABS.length - 1;
    } else {
      return;
    }
    event.preventDefault();
    const nextTab = PRIVACY_TABS[nextIndex];
    if (!nextTab) {
      return;
    }
    props.onSelectTab(nextTab.id);
    tabRefs.current[nextTab.id]?.focus();
  };

  return (
    <AppPrivacyDrawerInner
      {...props}
      baseId={baseId}
      drawerHeadingId={drawerHeadingId}
      onDrawerContainerRef={handleDrawerContainerRef}
      onDrawerKeyDown={handleDrawerKeyDown}
      onTabButtonRef={handleTabButtonRef}
      onTabKeyDown={handleTabKeyDown}
    />
  );
}

export interface AppPrivacyControllerProps {
  readonly drawerOpen: boolean;
  readonly drawerPanelId: string;
  readonly activeTab: PrivacyDrawerTab;
  readonly privacyRoomId: string | null;
  readonly activeRoomTitle: string | null;
  readonly privacyBaseUrl?: string;
  readonly activeCitations: readonly PanelMemoryCitation[];
  readonly roomRevision: number;
  readonly roomExpiresAt: string | null;
  readonly onPendingDisclosureCountChange?: (count: number) => void;
  readonly onAuthorizationLost?: (reason: PrivacyControllerAuthLossReason) => void;
  readonly onCloseDrawer: () => void;
  readonly onSelectTab: (tab: PrivacyDrawerTab) => void;
  readonly onCloseButtonRef: (element: HTMLButtonElement | null) => void;
}

export function AppPrivacyController({
  drawerOpen,
  drawerPanelId,
  activeTab,
  privacyRoomId,
  activeRoomTitle,
  privacyBaseUrl,
  activeCitations,
  roomRevision,
  roomExpiresAt,
  onPendingDisclosureCountChange,
  onAuthorizationLost,
  onCloseDrawer,
  onSelectTab,
  onCloseButtonRef,
}: AppPrivacyControllerProps) {
  const servicesState = usePrivacyServices({
    baseUrl: privacyBaseUrl,
    roomId: privacyRoomId,
    autoLoad: drawerOpen,
    onAuthorizationLost,
  });
  const memoryState = useMemoryControls({
    baseUrl: privacyBaseUrl,
    roomId: privacyRoomId,
    autoLoad: drawerOpen,
    onAuthorizationLost,
  });

  return (
    <AppPrivacyDrawerView
      drawerOpen={drawerOpen}
      drawerPanelId={drawerPanelId}
      activeTab={activeTab}
      activeRoomId={privacyRoomId}
      activeRoomTitle={activeRoomTitle}
      roomRevision={roomRevision}
      roomExpiresAt={roomExpiresAt}
      activeCitations={activeCitations}
      services={servicesState.services}
      selectedBindingId={servicesState.selectedBindingId}
      disclosures={servicesState.disclosures}
      pendingDisclosureCount={servicesState.pendingDisclosureCount}
      onPendingDisclosureCountChange={onPendingDisclosureCountChange}
      servicesLoading={servicesState.loading}
      servicesConnecting={servicesState.connecting}
      busyBindingIds={servicesState.busyBindingIds}
      busyDisclosureIds={servicesState.busyDisclosureIds}
      servicesErrorDetail={servicesState.error?.detail ?? null}
      conflictByBindingId={servicesState.conflictByBindingId}
      conflictByDisclosureId={servicesState.conflictByDisclosureId}
      servicesAnnouncement={servicesState.announcement}
      onSelectService={servicesState.selectService}
      onInspectService={servicesState.inspectService}
      onConnectService={servicesState.connectService}
      onUpdateService={servicesState.updateService}
      onRevokeService={servicesState.revokeService}
      onRefreshService={servicesState.refreshService}
      onDecideDisclosure={servicesState.decideDisclosure}
      onRefreshDisclosure={servicesState.refreshDisclosure}
      onRefreshServicesAll={servicesState.refresh}
      memories={memoryState.memories}
      selectedMemoryId={memoryState.selectedMemoryId}
      selectedMemory={memoryState.selectedMemory}
      suggestions={memoryState.suggestions}
      pendingSuggestionCount={memoryState.pendingSuggestionCount}
      deletions={memoryState.deletions}
      outstandingDeletionCount={memoryState.outstandingDeletionCount}
      completedDeletionCount={memoryState.completedDeletionCount}
      backupRetentionDays={memoryState.backupRetentionDays}
      backupRetentionNotice={memoryState.backupRetentionNotice}
      roomPrivacyPolicy={memoryState.roomPrivacyPolicy}
      promotedRoomRevision={memoryState.promotedRoomDetail?.room.revision ?? null}
      promotedRoomExpiresAt={memoryState.promotedRoomDetail?.policy.expires_at ?? null}
      lastForgetResult={memoryState.lastForgetResult}
      lastExport={memoryState.lastExport}
      scopeFilter={memoryState.scopeFilter}
      confirmationFilter={memoryState.confirmationFilter}
      includeSuperseded={memoryState.includeSuperseded}
      includeExcluded={memoryState.includeExcluded}
      searchQuery={memoryState.searchQuery}
      memoryLoading={memoryState.loading}
      memoryCreating={memoryState.creating}
      memoryExporting={memoryState.exporting}
      updatingPolicy={memoryState.updatingPolicy}
      promotingRoom={memoryState.promotingRoom}
      renewingRoom={memoryState.renewingRoom}
      busyMemoryIds={memoryState.busyMemoryIds}
      busySuggestionIds={memoryState.busySuggestionIds}
      memoryErrorDetail={memoryState.error?.detail ?? null}
      conflictByMemoryId={memoryState.conflictByMemoryId}
      conflictBySuggestionId={memoryState.conflictBySuggestionId}
      policyConflict={memoryState.policyConflict}
      roomLifecycleConflict={memoryState.roomLifecycleConflict}
      memoryAnnouncement={memoryState.announcement}
      onSelectMemory={memoryState.selectMemory}
      onInspectMemory={memoryState.inspectMemory}
      onScopeFilterChange={memoryState.setScopeFilter}
      onConfirmationFilterChange={memoryState.setConfirmationFilter}
      onIncludeSupersededChange={memoryState.setIncludeSuperseded}
      onIncludeExcludedChange={memoryState.setIncludeExcluded}
      onSearchQueryChange={memoryState.setSearchQuery}
      onSaveMemory={memoryState.saveMemory}
      onUpdateMemory={memoryState.updateMemory}
      onCorrectMemory={memoryState.correctMemory}
      onForgetMemory={memoryState.forgetMemory}
      onDecideSuggestion={memoryState.decideSuggestion}
      onExportMemories={memoryState.exportMemories}
      onClearExport={memoryState.clearExport}
      onUpdateRoomPrivacyPolicy={memoryState.updateRoomPrivacyPolicy}
      onPromoteTemporaryRoom={memoryState.promoteTemporaryRoom}
      onRenewTemporaryRoom={memoryState.renewTemporaryRoom}
      onRefreshMemory={memoryState.refreshMemory}
      onRefreshSuggestion={memoryState.refreshSuggestion}
      onRefreshPolicy={memoryState.refreshPolicy}
      onRefreshDeletions={memoryState.refreshDeletions}
      onRefreshMemoryAll={memoryState.refresh}
      onCloseDrawer={onCloseDrawer}
      onSelectTab={onSelectTab}
      onCloseButtonRef={onCloseButtonRef}
    />
  );
}
