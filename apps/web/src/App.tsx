import { useCallback, useId, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent } from "react";

import { TerminalQApp } from "./TerminalQApp";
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
import { useMemoryControls } from "./hooks/useMemoryControls";
import { usePrivacyServices } from "./hooks/usePrivacyServices";

export type PrivacyDrawerTab = "memory" | "services" | "disclosures" | "deletions";

export interface AppProps {
  readonly productName: string;
  readonly privacyRoomId?: string | null;
  readonly privacyBaseUrl?: string;
  readonly initialPrivacyOpen?: boolean;
  readonly initialPrivacyTab?: PrivacyDrawerTab;
  readonly activeCitations?: readonly PanelMemoryCitation[];
  readonly roomRevision?: number;
  readonly roomExpiresAt?: string | null;
}

export interface AppPrivacyDrawerViewProps {
  readonly drawerOpen: boolean;
  readonly activeTab: PrivacyDrawerTab;
  readonly toggleFocused: boolean;
  readonly activeRoomId: string | null;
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
  readonly onToggleDrawer: () => void;
  readonly onCloseDrawer: () => void;
  readonly onSelectTab: (tab: PrivacyDrawerTab) => void;
  readonly onToggleFocusChange: (focused: boolean) => void;
  readonly onToggleButtonRef: (element: HTMLButtonElement | null) => void;
  readonly onCloseButtonRef: (element: HTMLButtonElement | null) => void;
}

const PRIVACY_TABS: ReadonlyArray<{
  readonly id: PrivacyDrawerTab;
  readonly label: string;
}> = [
  { id: "memory", label: "Memory" },
  { id: "services", label: "Services" },
  { id: "disclosures", label: "Disclosures" },
  { id: "deletions", label: "Deletions & Rooms" },
];

const TOGGLE_HIDDEN_STYLE: CSSProperties = {
  position: "fixed",
  left: "-9999px",
  top: "6px",
  width: "1px",
  height: "1px",
  overflow: "hidden",
  padding: 0,
  margin: 0,
  border: 0,
  backgroundColor: "var(--nw-amber)",
  color: "var(--nw-masthead-ink)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
};

const TOGGLE_VISIBLE_STYLE: CSSProperties = {
  position: "fixed",
  right: "12px",
  bottom: "12px",
  zIndex: 120,
  backgroundColor: "var(--nw-amber)",
  color: "var(--nw-masthead-ink)",
  border: "1px solid var(--nw-mast-rule)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 14px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 600,
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const DRAWER_CONTAINER_STYLE: CSSProperties = {
  position: "fixed",
  top: 0,
  right: 0,
  bottom: 0,
  zIndex: 130,
  width: "min(760px, 100vw)",
  maxWidth: "100%",
  minWidth: 0,
  backgroundColor: "var(--nw-carbon)",
  color: "var(--nw-bone)",
  borderLeft: "1px solid var(--nw-hairline-amber)",
  display: "flex",
  flexDirection: "column",
  boxSizing: "border-box",
  overflowWrap: "anywhere",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

const DRAWER_HEADER_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  padding: "var(--nw-space-md) var(--nw-space-lg)",
  backgroundColor: "var(--nw-panel-bg)",
  borderBottom: "1px solid var(--nw-hairline-amber)",
  minWidth: 0,
};

const DRAWER_TITLE_STYLE: CSSProperties = {
  margin: 0,
  fontFamily: "var(--nw-font-editorial)",
  fontSize: "var(--nw-size-question)",
  fontWeight: 600,
  color: "var(--nw-bone)",
  lineHeight: 1.25,
};

const DRAWER_TABLIST_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "6px",
  padding: "var(--nw-space-sm) var(--nw-space-lg)",
  backgroundColor: "var(--nw-rail-bg)",
  borderBottom: "1px solid var(--nw-hairline)",
  minWidth: 0,
};

const DRAWER_BODY_STYLE: CSSProperties = {
  flex: "1 1 auto",
  minHeight: 0,
  minWidth: 0,
  overflowY: "auto",
  padding: "var(--nw-space-lg)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-md)",
  boxSizing: "border-box",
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

const CITATION_STRIP_STYLE: CSSProperties = {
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

function tabButtonStyle(selected: boolean): CSSProperties {
  return {
    backgroundColor: selected ? "var(--nw-amber)" : "var(--nw-card-bg)",
    color: selected ? "var(--nw-masthead-ink)" : "var(--nw-bone)",
    border: selected ? "1px solid var(--nw-mast-rule)" : "1px solid var(--nw-hairline)",
    borderRadius: "var(--nw-radius)",
    padding: "6px 10px",
    minHeight: "34px",
    fontFamily: "var(--nw-font-mono)",
    fontSize: "var(--nw-size-note)",
    fontWeight: selected ? 600 : 400,
    textTransform: "uppercase",
    letterSpacing: "0.06em",
    cursor: "pointer",
  };
}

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

interface AppPrivacyDrawerInnerProps extends AppPrivacyDrawerViewProps {
  readonly drawerHeadingId: string;
  readonly drawerPanelId: string;
  readonly onTabButtonRef: (tab: PrivacyDrawerTab, element: HTMLButtonElement | null) => void;
  readonly onTabKeyDown: (index: number) => (event: KeyboardEvent<HTMLButtonElement>) => void;
}

function AppPrivacyDrawerInner({
  drawerHeadingId,
  drawerPanelId,
  drawerOpen,
  activeTab,
  toggleFocused,
  activeRoomId,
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
  onToggleDrawer,
  onCloseDrawer,
  onSelectTab,
  onToggleFocusChange,
  onToggleButtonRef,
  onCloseButtonRef,
  onTabButtonRef,
  onTabKeyDown,
}: AppPrivacyDrawerInnerProps) {
  const citationsToRender: readonly PanelMemoryCitation[] =
    activeCitations.length > 0
      ? activeCitations
      : selectedMemory
        ? [buildCitationFromMemory(selectedMemory)]
        : [];

  return (
    <aside
      aria-label="Privacy and memory controls"
      style={{
        position: "fixed",
        width: 0,
        height: 0,
        overflow: "visible",
        zIndex: 120,
      }}
    >
      <button
        ref={onToggleButtonRef}
        type="button"
        aria-expanded={drawerOpen}
        aria-controls={drawerOpen ? drawerPanelId : undefined}
        onClick={onToggleDrawer}
        onFocus={() => onToggleFocusChange(true)}
        onBlur={() => onToggleFocusChange(false)}
        style={drawerOpen || toggleFocused ? TOGGLE_VISIBLE_STYLE : TOGGLE_HIDDEN_STYLE}
      >
        {drawerOpen ? "Close Privacy & Memory" : "Privacy & Memory"}
      </button>

      {drawerOpen ? (
        <div
          id={drawerPanelId}
          role="dialog"
          aria-modal="false"
          aria-labelledby={drawerHeadingId}
          data-testid="privacy-drawer"
          style={DRAWER_CONTAINER_STYLE}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              onCloseDrawer();
            }
          }}
        >
          <div style={DRAWER_HEADER_STYLE}>
            <div style={{ minWidth: 0 }}>
              <h2 id={drawerHeadingId} style={DRAWER_TITLE_STYLE}>
                Privacy, Services &amp; Memory Controls
              </h2>
            </div>
            <button
              ref={onCloseButtonRef}
              type="button"
              style={SECONDARY_BUTTON_STYLE}
              onClick={onCloseDrawer}
            >
              Close drawer
            </button>
          </div>

          <div
            role="tablist"
            aria-label="Privacy control sections"
            style={DRAWER_TABLIST_STYLE}
          >
            {PRIVACY_TABS.map((tab, index) => {
              const selected = activeTab === tab.id;
              return (
                <button
                  key={tab.id}
                  ref={(node) => onTabButtonRef(tab.id, node)}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  tabIndex={selected ? 0 : -1}
                  style={tabButtonStyle(selected)}
                  onClick={() => onSelectTab(tab.id)}
                  onKeyDown={onTabKeyDown(index)}
                >
                  {tab.label}
                  {tab.id === "disclosures" && pendingDisclosureCount > 0
                    ? ` (${pendingDisclosureCount})`
                    : ""}
                  {tab.id === "memory" && pendingSuggestionCount > 0
                    ? ` (${pendingSuggestionCount})`
                    : ""}
                </button>
              );
            })}
          </div>

          <div role="tabpanel" aria-label={`${activeTab} panel`} style={DRAWER_BODY_STYLE}>
            {activeTab === "memory" ? (
              <>
                {citationsToRender.length > 0 ? (
                  <div
                    role="region"
                    aria-label="Active memory citations"
                    style={CITATION_STRIP_STYLE}
                    data-testid="active-memory-citations"
                  >
                    <strong
                      style={{
                        fontFamily: "var(--nw-font-mono)",
                        fontSize: "var(--nw-size-label)",
                        textTransform: "uppercase",
                        letterSpacing: "0.06em",
                        color: "var(--nw-dim)",
                      }}
                    >
                      Recall provenance citations
                    </strong>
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
              </>
            ) : null}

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

            {activeTab === "disclosures" ? (
              <section
                aria-label="Disclosure approval requests"
                style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-md)" }}
                data-testid="disclosures-section"
              >
                {disclosures.length === 0 ? (
                  <div style={CITATION_STRIP_STYLE}>
                    <p style={{ margin: 0, color: "var(--nw-dim)" }}>
                      No pending or recorded disclosure approval requests.
                    </p>
                  </div>
                ) : (
                  disclosures.map((proposal) => (
                    <DisclosureApprovalCard
                      key={proposal.disclosure_id}
                      proposal={proposal}
                      busy={busyDisclosureIds.has(proposal.disclosure_id)}
                      conflict={conflictByDisclosureId[proposal.disclosure_id] ?? null}
                      onDecide={onDecideDisclosure}
                      onRefreshState={onRefreshDisclosure}
                    />
                  ))
                )}
              </section>
            ) : null}

            {activeTab === "deletions" ? (
              <DeletionStatusPanel
                deletions={deletions}
                outstandingCount={outstandingDeletionCount}
                completedCount={completedDeletionCount}
                backupRetentionDays={backupRetentionDays}
                backupRetentionNotice={backupRetentionNotice}
                lastForgetResult={lastForgetResult}
                roomPolicy={roomPrivacyPolicy}
                roomRevision={promotedRoomRevision ?? roomRevision}
                roomExpiresAt={promotedRoomExpiresAt ?? roomExpiresAt}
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
            ) : null}
          </div>
        </div>
      ) : null}
    </aside>
  );
}

export function AppPrivacyDrawerView(props: AppPrivacyDrawerViewProps) {
  const drawerHeadingId = useId();
  const drawerPanelId = useId();
  const tabRefs = useRef<Partial<Record<PrivacyDrawerTab, HTMLButtonElement | null>>>({});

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
      drawerHeadingId={drawerHeadingId}
      drawerPanelId={drawerPanelId}
      onTabButtonRef={handleTabButtonRef}
      onTabKeyDown={handleTabKeyDown}
    />
  );
}

interface AppPrivacyControllerProps {
  readonly drawerOpen: boolean;
  readonly activeTab: PrivacyDrawerTab;
  readonly toggleFocused: boolean;
  readonly privacyRoomId: string | null;
  readonly privacyBaseUrl?: string;
  readonly activeCitations: readonly PanelMemoryCitation[];
  readonly roomRevision: number;
  readonly roomExpiresAt: string | null;
  readonly onToggleDrawer: () => void;
  readonly onCloseDrawer: () => void;
  readonly onSelectTab: (tab: PrivacyDrawerTab) => void;
  readonly onToggleFocusChange: (focused: boolean) => void;
  readonly onToggleButtonRef: (element: HTMLButtonElement | null) => void;
  readonly onCloseButtonRef: (element: HTMLButtonElement | null) => void;
}

function AppPrivacyController({
  drawerOpen,
  activeTab,
  toggleFocused,
  privacyRoomId,
  privacyBaseUrl,
  activeCitations,
  roomRevision,
  roomExpiresAt,
  onToggleDrawer,
  onCloseDrawer,
  onSelectTab,
  onToggleFocusChange,
  onToggleButtonRef,
  onCloseButtonRef,
}: AppPrivacyControllerProps) {
  const servicesState = usePrivacyServices({
    baseUrl: privacyBaseUrl,
    roomId: privacyRoomId,
    autoLoad: drawerOpen,
  });
  const memoryState = useMemoryControls({
    baseUrl: privacyBaseUrl,
    roomId: privacyRoomId,
    autoLoad: drawerOpen,
  });

  return (
    <AppPrivacyDrawerView
      drawerOpen={drawerOpen}
      activeTab={activeTab}
      toggleFocused={toggleFocused}
      activeRoomId={privacyRoomId}
      roomRevision={roomRevision}
      roomExpiresAt={roomExpiresAt}
      activeCitations={activeCitations}
      services={servicesState.services}
      selectedBindingId={servicesState.selectedBindingId}
      disclosures={servicesState.disclosures}
      pendingDisclosureCount={servicesState.pendingDisclosureCount}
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
      onToggleDrawer={onToggleDrawer}
      onCloseDrawer={onCloseDrawer}
      onSelectTab={onSelectTab}
      onToggleFocusChange={onToggleFocusChange}
      onToggleButtonRef={onToggleButtonRef}
      onCloseButtonRef={onCloseButtonRef}
    />
  );
}

export function App({
  productName,
  privacyRoomId = null,
  privacyBaseUrl,
  initialPrivacyOpen = false,
  initialPrivacyTab = "memory",
  activeCitations = [],
  roomRevision = 1,
  roomExpiresAt = null,
}: AppProps) {
  const [drawerOpen, setDrawerOpen] = useState(initialPrivacyOpen);
  const [activeTab, setActiveTab] = useState<PrivacyDrawerTab>(initialPrivacyTab);
  const [toggleFocused, setToggleFocused] = useState(false);

  const toggleButtonRef = useRef<HTMLButtonElement | null>(null);
  const closeButtonRef = useRef<HTMLButtonElement | null>(null);

  const handleToggleButtonRef = useCallback((node: HTMLButtonElement | null) => {
    toggleButtonRef.current = node;
  }, []);

  const handleCloseButtonRef = useCallback((node: HTMLButtonElement | null) => {
    if (node && node !== closeButtonRef.current) {
      node.focus();
    }
    closeButtonRef.current = node;
  }, []);

  const closeDrawer = () => {
    setDrawerOpen(false);
    toggleButtonRef.current?.focus();
  };

  return (
    <>
      <TerminalQApp productName={productName} />
      <AppPrivacyController
        drawerOpen={drawerOpen}
        activeTab={activeTab}
        toggleFocused={toggleFocused}
        privacyRoomId={privacyRoomId}
        privacyBaseUrl={privacyBaseUrl}
        activeCitations={activeCitations}
        roomRevision={roomRevision}
        roomExpiresAt={roomExpiresAt}
        onToggleDrawer={() => {
          if (drawerOpen) {
            closeDrawer();
          } else {
            setDrawerOpen(true);
          }
        }}
        onCloseDrawer={closeDrawer}
        onSelectTab={setActiveTab}
        onToggleFocusChange={setToggleFocused}
        onToggleButtonRef={handleToggleButtonRef}
        onCloseButtonRef={handleCloseButtonRef}
      />
    </>
  );
}
