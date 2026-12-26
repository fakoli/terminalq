import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { KeyboardEvent, KeyboardEventHandler } from "react";

import "../styles/rooms.css";
import {
  MessageThreadList,
  type ThreadContribution,
  type ThreadParentSummary,
} from "./MessageThreadList";
import type { RebriefComparisonProps } from "./RebriefComparison";
import {
  RoomComposer,
  type ComposerMember,
  type ComposerMessageCreated,
  type ComposerParentSummary,
  type ComposerPolicy,
  type ComposerPreviewTransport,
  type ComposerScenarioStarter,
} from "./RoomComposer";
import {
  InspectorAlertsBanner,
  RoomInspector,
  type InspectorBookData,
  type InspectorBriefingData,
  type InspectorClaimLink,
  type InspectorEvidenceItem,
  type InspectorLedgerData,
  type InspectorMissingVoice,
  type InspectorSelectedMessage,
  type InspectorTab,
  type InspectorToolReceipt,
  type InspectorVerdictData,
} from "./RoomInspector";
import type { RoomSearchPinsPanelProps } from "./RoomSearchPinsPanel";
import {
  RoomsRail,
  type BotDissentNote,
  type RailPresenceSnapshot,
  type RailRoomMember,
  type RailRoomSummary,
  type RailUnreadCounts,
} from "./RoomsRail";
import type { TurnActivityData } from "./TurnActivityBar";

export type WorkspaceViewportMode = "desktop" | "intermediate" | "mobile";

export type WorkspaceStreamStatus =
  | "idle"
  | "connecting"
  | "open"
  | "polling"
  | "unauthorized"
  | "error";

export interface WorkspaceReadingPosition {
  readonly contributionId: string | null;
  readonly scrollTop: number;
  readonly lastReadSeq: number;
}

export interface WorkspaceLiveAnnouncement {
  readonly id: string;
  readonly text: string;
}

export interface RoomsWorkspaceLayoutProps {
  readonly productName?: string;
  readonly rooms: readonly RailRoomSummary[];
  readonly activeRoomId: string | null;
  readonly activeRoomTitle: string;
  readonly activeRoomProfile: "night_wire" | "general";
  readonly activeRoomKind?: "persistent" | "temporary";
  readonly activeRoomStatus?: "active" | "archived" | "expired";
  readonly activeRoomMode?: "synthetic" | "live";
  readonly historyVisibleFromSeq?: number;
  readonly unreadByRoomId?: Readonly<Record<string, RailUnreadCounts>>;
  readonly hasUnsentDraftByRoomId?: Readonly<Record<string, boolean>>;
  readonly members: readonly RailRoomMember[];
  readonly presence?: RailPresenceSnapshot | null;
  readonly botDissentNotes?: readonly BotDissentNote[];
  readonly contributions: readonly ThreadContribution[];
  readonly turns?: readonly TurnActivityData[];
  readonly parentSummariesById?: Readonly<Record<string, ThreadParentSummary>>;
  readonly briefing?: InspectorBriefingData | null;
  readonly verdict?: InspectorVerdictData | null;
  readonly claims?: readonly InspectorClaimLink[];
  readonly evidence: readonly InspectorEvidenceItem[];
  readonly ledger?: InspectorLedgerData | null;
  readonly missingVoices?: readonly InspectorMissingVoice[];
  readonly book?: InspectorBookData | null;
  readonly toolReceipts?: readonly InspectorToolReceipt[];
  readonly rebriefProps?: RebriefComparisonProps | null;
  readonly searchPinsProps?: RoomSearchPinsPanelProps | null;
  readonly composerPolicy?: ComposerPolicy | null;
  readonly composerMembers?: readonly ComposerMember[];
  readonly composerStarters?: readonly ComposerScenarioStarter[];
  readonly composerTransport?: ComposerPreviewTransport;
  readonly composerBaseUrl?: string;
  readonly draftValue?: string;
  readonly onDraftChange?: (roomId: string, nextBody: string) => void;
  readonly onMessageSent?: (result: ComposerMessageCreated) => void;
  readonly readingPosition?: WorkspaceReadingPosition | null;
  readonly onSaveReadingPosition?: (
    roomId: string,
    position: { readonly contributionId?: string | null; readonly scrollTop?: number },
  ) => void;
  readonly onAdvanceReadState?: (
    roomId: string,
    lastReadSeq: number,
    options?: { readonly contributionId?: string | null; readonly markAllRead?: boolean },
  ) => Promise<void> | void;
  readonly streamStatus?: WorkspaceStreamStatus;
  readonly liveAnnouncements?: readonly WorkspaceLiveAnnouncement[];
  readonly announcementBatchMs?: number;
  readonly viewportMode?: WorkspaceViewportMode;
  readonly onSelectRoom: (roomId: string) => void;
  readonly onOpenCreateRoom?: () => void;
  readonly onOpenPromoteRoom?: (roomId: string) => void;
  readonly onOpenInvite?: () => void;
  readonly onStopBranch?: (runId: string, turnId: string) => void;
  readonly onCancelTurn?: (turnId: string) => void;
}

export interface RoomsWorkspaceLayoutViewProps extends RoomsWorkspaceLayoutProps {
  readonly baseId: string;
  readonly detectedViewport: WorkspaceViewportMode;
  readonly inspectorCollapsed: boolean;
  readonly openMobileDrawer: "rooms" | "inspector" | null;
  readonly inspectorTab: InspectorTab;
  readonly highlightedEvidenceId: string | null;
  readonly selectedPrincipalId: string | null;
  readonly selectedMessage: InspectorSelectedMessage | null;
  readonly replyParent: ThreadContribution | null;
  readonly batchedLiveText: string;
  readonly onMainElement: (element: HTMLElement | null) => void;
  readonly onWireScrollElement: (element: HTMLElement | null) => void;
  readonly onRoomsTriggerElement: (element: HTMLButtonElement | null) => void;
  readonly onInspectorTriggerElement: (element: HTMLButtonElement | null) => void;
  readonly onDrawerCloseElement: (element: HTMLButtonElement | null) => void;
  readonly onSkipToMain: () => void;
  readonly onToggleInspector: () => void;
  readonly onCollapseInspector: () => void;
  readonly onOpenRoomsDrawer: () => void;
  readonly onOpenInspectorDrawer: (tab?: InspectorTab) => void;
  readonly onCloseDrawer: () => void;
  readonly onDrawerKeyDown: KeyboardEventHandler<HTMLElement>;
  readonly onSelectRoomFromWorkspace: (roomId: string) => void;
  readonly onSelectPrincipal: (principalId: string | null) => void;
  readonly onSelectInspectorTab: (tab: InspectorTab) => void;
  readonly onOpenInspectorToTab: (tab: InspectorTab) => void;
  readonly onHighlightEvidence: (evidenceId: string | null) => void;
  readonly onSelectEvidenceFromWire: (evidenceId: string, contributionId?: string) => void;
  readonly onJumpToTarget: (targetKind: "contribution" | "artifact", targetId: string) => void;
  readonly onWireScroll: () => void;
  readonly onReply: (contribution: ThreadContribution) => void;
  readonly onClearReplyParent: () => void;
}

function detectViewportMode(): WorkspaceViewportMode {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return "desktop";
  }
  if (window.matchMedia("(max-width: 768px)").matches) {
    return "mobile";
  }
  if (window.matchMedia("(max-width: 1120px)").matches) {
    return "intermediate";
  }
  return "desktop";
}

function streamStatusWords(status: WorkspaceStreamStatus): string {
  switch (status) {
    case "open":
      return "Live stream connected";
    case "connecting":
      return "Connecting to room stream";
    case "polling":
      return "Reconnecting · polling snapshots";
    case "unauthorized":
      return "Authorization required";
    case "error":
      return "Stream paused · retry pending";
    case "idle":
      return "Standby";
  }
}

function mergeMissingVoices(
  missingVoices: readonly InspectorMissingVoice[],
  turns: readonly TurnActivityData[],
): readonly InspectorMissingVoice[] {
  const merged: InspectorMissingVoice[] = [...missingVoices];
  const seen = new Set(merged.map((v) => `${v.principal_id}:${v.reason}`));
  for (const turn of turns) {
    for (const item of turn.missing_contributions) {
      const key = `${item.principal_id}:${item.reason}`;
      if (!seen.has(key)) {
        seen.add(key);
        merged.push({
          principal_id: item.principal_id,
          display_name: item.display_name,
          reason: item.reason,
          detail: item.detail,
        });
      }
    }
  }
  return merged;
}

function mapParticipantsById(members: readonly RailRoomMember[]) {
  const map: Record<
    string,
    {
      readonly principal_id: string;
      readonly kind: "human" | "bot";
      readonly display_name: string;
      readonly handle?: string;
    }
  > = {};
  for (const member of members) {
    map[member.principal_id] = {
      principal_id: member.principal_id,
      kind: member.kind,
      display_name: member.display_name,
      ...(member.handle ? { handle: member.handle } : {}),
    };
  }
  return map;
}

function mapComposerMembers(
  composerMembers: readonly ComposerMember[] | undefined,
  members: readonly RailRoomMember[],
): readonly ComposerMember[] {
  if (composerMembers) {
    return composerMembers;
  }
  return members.map((member) => ({
    principal_id: member.principal_id,
    kind: member.kind,
    display_name: member.display_name,
    ...(member.handle ? { handle: member.handle } : {}),
    room_role: member.room_role,
    status: member.status,
  }));
}

function resolveReplyParentSummary(
  replyParent: ThreadContribution | null,
  parentSummariesById: Readonly<Record<string, ThreadParentSummary>>,
): ComposerParentSummary | null {
  if (!replyParent) {
    return null;
  }
  return (
    parentSummariesById[replyParent.contribution_id] ?? {
      contribution_id: replyParent.contribution_id,
      root_contribution_id: replyParent.root_contribution_id ?? replyParent.contribution_id,
      restricted_by_history_boundary: false,
      author: replyParent.author,
      excerpt: replyParent.summary || replyParent.body,
    }
  );
}

function toSelectedInspectorMessage(found: ThreadContribution): InspectorSelectedMessage {
  return {
    contribution_id: found.contribution_id,
    title: found.title,
    summary: found.summary,
    body: found.body,
    author_display_name: found.author.display_name,
    created_at: found.created_at,
    evidence_ids: found.evidence_ids,
    dissent: found.dissent,
  };
}

export function RoomsWorkspaceLayoutView({
  baseId,
  productName = "TerminalQ",
  rooms,
  activeRoomId,
  activeRoomTitle,
  activeRoomProfile,
  activeRoomKind = "persistent",
  activeRoomStatus = "active",
  activeRoomMode = "synthetic",
  historyVisibleFromSeq = 0,
  unreadByRoomId = {},
  hasUnsentDraftByRoomId = {},
  members,
  presence = null,
  botDissentNotes = [],
  contributions,
  turns = [],
  parentSummariesById = {},
  briefing = null,
  verdict = null,
  claims = [],
  evidence,
  ledger = null,
  missingVoices = [],
  book = null,
  toolReceipts = [],
  rebriefProps = null,
  searchPinsProps = null,
  composerPolicy = null,
  composerMembers,
  composerStarters = [],
  composerTransport,
  composerBaseUrl,
  draftValue,
  readingPosition = null,
  streamStatus = "open",
  viewportMode,
  detectedViewport,
  inspectorCollapsed,
  openMobileDrawer,
  inspectorTab,
  highlightedEvidenceId,
  selectedPrincipalId,
  selectedMessage,
  replyParent,
  batchedLiveText,
  onMainElement,
  onWireScrollElement,
  onRoomsTriggerElement,
  onInspectorTriggerElement,
  onDrawerCloseElement,
  onSkipToMain,
  onToggleInspector,
  onCollapseInspector,
  onOpenRoomsDrawer,
  onOpenInspectorDrawer,
  onCloseDrawer,
  onDrawerKeyDown,
  onSelectRoomFromWorkspace,
  onSelectPrincipal,
  onSelectInspectorTab,
  onOpenInspectorToTab,
  onHighlightEvidence,
  onSelectEvidenceFromWire,
  onJumpToTarget,
  onWireScroll,
  onReply,
  onClearReplyParent,
  onDraftChange,
  onMessageSent,
  onAdvanceReadState,
  onOpenCreateRoom,
  onOpenPromoteRoom,
  onOpenInvite,
  onStopBranch,
  onCancelTurn,
}: RoomsWorkspaceLayoutViewProps) {
  const effectiveViewport = viewportMode ?? detectedViewport;
  const mainLandmarkId = `${baseId}-main`;
  const railLandmarkId = `${baseId}-rail`;
  const inspectorLandmarkId = `${baseId}-inspector`;

  const highestVisibleSeq = contributions.reduce((max, item) => Math.max(max, item.order), 0);
  const activeUnread = activeRoomId ? unreadByRoomId[activeRoomId] : undefined;
  const totalUnread =
    (activeUnread?.unread_replies ?? 0) +
    (activeUnread?.unread_mentions ?? 0) +
    (activeUnread?.unread_approvals ?? 0);

  const allMissingVoices = mergeMissingVoices(missingVoices, turns);
  const participantsById = mapParticipantsById(members);
  const resolvedComposerMembers = mapComposerMembers(composerMembers, members);
  const replyParentSummary = resolveReplyParentSummary(replyParent, parentSummariesById);

  const enhancedSearchPinsProps: RoomSearchPinsPanelProps | null = searchPinsProps
    ? {
        ...searchPinsProps,
        onJumpToTarget: (kind, targetId, seq) => {
          searchPinsProps.onJumpToTarget?.(kind, targetId, seq);
          onJumpToTarget(kind, targetId);
        },
      }
    : null;

  const inspectorNode = (
    <RoomInspector
      roomProfile={activeRoomProfile}
      briefing={briefing}
      verdict={verdict}
      selectedMessage={selectedMessage}
      claims={claims}
      evidence={evidence}
      ledger={ledger}
      missingVoices={allMissingVoices}
      book={activeRoomProfile === "night_wire" ? book : null}
      toolReceipts={toolReceipts}
      highlightedEvidenceId={highlightedEvidenceId}
      activeTab={inspectorTab}
      onSelectTab={onSelectInspectorTab}
      onSelectEvidence={(evidenceId) => onHighlightEvidence(evidenceId)}
      onJumpToQuestion={(contributionId) => onJumpToTarget("contribution", contributionId)}
      rebriefProps={rebriefProps}
      searchPinsProps={enhancedSearchPinsProps}
      onClose={effectiveViewport === "mobile" ? onCloseDrawer : onCollapseInspector}
      closeLabel={effectiveViewport === "mobile" ? "Close inspector drawer" : "Collapse inspector"}
    />
  );

  const railNode = (
    <RoomsRail
      rooms={rooms}
      activeRoomId={activeRoomId}
      onSelectRoom={onSelectRoomFromWorkspace}
      unreadByRoomId={unreadByRoomId}
      hasUnsentDraftByRoomId={hasUnsentDraftByRoomId}
      members={members}
      presence={presence}
      selectedPrincipalId={selectedPrincipalId}
      onSelectPrincipal={onSelectPrincipal}
      botDissentNotes={botDissentNotes}
      onOpenCreateRoom={onOpenCreateRoom}
      onOpenPromoteRoom={onOpenPromoteRoom}
      onOpenInvite={onOpenInvite}
    />
  );

  const showDesktopInspector = effectiveViewport !== "mobile" && !inspectorCollapsed;
  const gridClassName =
    effectiveViewport === "mobile"
      ? "tq-rooms-grid tq-rooms-grid--mobile"
      : inspectorCollapsed
        ? "tq-rooms-grid tq-rooms-grid--inspector-collapsed"
        : "tq-rooms-grid";

  return (
    <div
      className="tq-rooms-shell"
      data-testid="rooms-workspace-layout"
      data-viewport-mode={effectiveViewport}
      data-room-profile={activeRoomProfile}
      data-inspector-collapsed={effectiveViewport !== "mobile" && inspectorCollapsed ? "true" : "false"}
    >
      <div className="tq-skip-links">
        <a className="tq-skip-link" href={`#${mainLandmarkId}`} onClick={onSkipToMain}>
          Skip to conversation
        </a>
        {effectiveViewport !== "mobile" ? (
          <a className="tq-skip-link" href={`#${railLandmarkId}`}>
            Skip to rooms rail
          </a>
        ) : null}
        {showDesktopInspector ? (
          <a className="tq-skip-link" href={`#${inspectorLandmarkId}`}>
            Skip to inspector
          </a>
        ) : null}
      </div>

      <header className="tq-rooms-masthead">
        <div className="tq-rooms-masthead-left">
          <h1 className="tq-rooms-wordmark">{productName}</h1>
          <span className="tq-rooms-mast-badge" data-testid="room-profile-badge">
            {activeRoomProfile === "night_wire" ? "Night Wire" : "General Room"}
          </span>
          <span className="tq-rooms-mast-badge">
            {activeRoomMode === "synthetic" ? "Synthetic Demo" : "Live Workspace"}
          </span>
        </div>

        <div className="tq-rooms-masthead-right">
          <span className="tq-rooms-mast-status" data-stream-status={streamStatus}>
            {streamStatusWords(streamStatus)}
          </span>

          {effectiveViewport === "mobile" ? (
            <>
              <button
                ref={onRoomsTriggerElement}
                type="button"
                className="tq-rooms-mast-button"
                aria-expanded={openMobileDrawer === "rooms"}
                aria-controls={`${baseId}-drawer-rooms`}
                onClick={onOpenRoomsDrawer}
              >
                Rooms
              </button>
              <button
                ref={onInspectorTriggerElement}
                type="button"
                className="tq-rooms-mast-button"
                aria-expanded={openMobileDrawer === "inspector"}
                aria-controls={`${baseId}-drawer-inspector`}
                onClick={() => onOpenInspectorDrawer()}
              >
                Inspector
              </button>
            </>
          ) : (
            <button
              type="button"
              className="tq-rooms-mast-button"
              aria-expanded={!inspectorCollapsed}
              aria-controls={inspectorLandmarkId}
              onClick={onToggleInspector}
            >
              {inspectorCollapsed ? "Show inspector" : "Hide inspector"}
            </button>
          )}
        </div>
      </header>

      <div className={gridClassName}>
        {effectiveViewport !== "mobile" ? (
          <div id={railLandmarkId} className="tq-rooms-rail-pane">
            {railNode}
          </div>
        ) : null}

        <main
          id={mainLandmarkId}
          ref={onMainElement}
          tabIndex={-1}
          className="tq-rooms-main"
          aria-label={`${activeRoomTitle} conversation`}
        >
          <div className="tq-rooms-main-header">
            <div className="tq-rooms-main-title-block">
              <h2 className="tq-rooms-main-title">{activeRoomTitle}</h2>
              <div className="tq-rooms-main-meta">
                <span>
                  {activeRoomKind === "temporary" ? "Temporary room" : "Persistent room"} ·{" "}
                  {activeRoomStatus}
                </span>
                {historyVisibleFromSeq > 0 ? (
                  <span data-history-boundary-notice="true">
                    Visible history from seq #{historyVisibleFromSeq}
                  </span>
                ) : null}
                {readingPosition?.contributionId ? (
                  <span data-reading-anchor={readingPosition.contributionId}>
                    Reading position: {readingPosition.contributionId}
                  </span>
                ) : null}
              </div>
            </div>

            <div className="tq-rooms-main-actions">
              {activeRoomId && onAdvanceReadState && totalUnread > 0 ? (
                <button
                  type="button"
                  className="tq-button"
                  onClick={() =>
                    void onAdvanceReadState(activeRoomId, highestVisibleSeq, {
                      markAllRead: true,
                    })
                  }
                >
                  Mark all read ({totalUnread})
                </button>
              ) : null}
              {rebriefProps ? (
                <button
                  type="button"
                  className="tq-button"
                  onClick={() => onOpenInspectorToTab("rebrief")}
                >
                  Re-briefs
                </button>
              ) : null}
              {enhancedSearchPinsProps ? (
                <button
                  type="button"
                  className="tq-button"
                  onClick={() => onOpenInspectorToTab("search")}
                >
                  Search &amp; Pins
                </button>
              ) : null}
            </div>
          </div>

          <div
            ref={onWireScrollElement}
            className="tq-rooms-wire-scroll"
            data-testid="rooms-wire-scroll"
            onScroll={onWireScroll}
          >
            <InspectorAlertsBanner
              ledger={ledger}
              missingVoices={allMissingVoices}
              inspectorCollapsed={effectiveViewport === "mobile" || inspectorCollapsed}
              onInspectConflicts={() => onOpenInspectorToTab("overview")}
              onInspectMissingVoices={() => onOpenInspectorToTab("overview")}
              onSelectEvidence={(evidenceId) => onSelectEvidenceFromWire(evidenceId)}
            />

            {briefing ? (
              <section
                className="tq-synthesis-card"
                aria-label="Current room synthesis"
                data-testid="workspace-synthesis-lede"
              >
                <div className="tq-synthesis-slug">
                  <span>
                    LEDE · v{briefing.version}
                    {briefing.mandate_version ? ` · Mandate v${briefing.mandate_version}` : ""}
                  </span>
                  <button
                    type="button"
                    className="tq-button"
                    onClick={() => onOpenInspectorToTab("overview")}
                  >
                    Inspect synthesis
                  </button>
                </div>
                <h3 className="tq-synthesis-title">{briefing.title}</h3>
                <p className="tq-synthesis-lede">{briefing.lede}</p>
                {verdict ? (
                  <div className="tq-verdict-box" data-testid="workspace-verdict-summary">
                    <div className="tq-verdict-grid">
                      <div className="tq-verdict-cell">
                        <span className="tq-verdict-label">Verdict</span>
                        <span className="tq-verdict-value">{verdict.verdict}</span>
                      </div>
                      {verdict.stance_label ? (
                        <div className="tq-verdict-cell">
                          <span className="tq-verdict-label">Stance</span>
                          <span className="tq-verdict-value tq-verdict-value--amber">
                            {verdict.stance_label}
                          </span>
                        </div>
                      ) : null}
                      <div className="tq-verdict-cell">
                        <span className="tq-verdict-label">Confidence</span>
                        <span className="tq-verdict-value">{verdict.confidence_label}</span>
                      </div>
                    </div>
                    {verdict.dissent.length > 0 ? (
                      <ul className="tq-dissent-list" aria-label="Synthesis dissent">
                        {verdict.dissent.map((entry) => (
                          <li key={entry.dissent_id} className="tq-dissent-item">
                            <div className="tq-dissent-head">
                              <span className="tq-dissent-badge">DISSENT</span>
                              <span className="tq-meta-line">{entry.label}</span>
                              <strong>{entry.contributor.display_name}</strong>
                            </div>
                            <p className="tq-dissent-body">
                              {entry.position} — {entry.rationale}
                            </p>
                          </li>
                        ))}
                      </ul>
                    ) : null}
                  </div>
                ) : null}
              </section>
            ) : null}

            <MessageThreadList
              contributions={contributions}
              turns={turns}
              parentSummariesById={parentSummariesById}
              participantsById={participantsById}
              historyVisibleFromSeq={historyVisibleFromSeq}
              filterPrincipalIds={selectedPrincipalId ? [selectedPrincipalId] : []}
              onReply={onReply}
              onSelectEvidence={onSelectEvidenceFromWire}
              onStopBranch={onStopBranch}
              onCancelTurn={onCancelTurn}
            />
          </div>

          {activeRoomId && composerPolicy ? (
            <div className="tq-rooms-composer-dock">
              <RoomComposer
                roomId={activeRoomId}
                roomTitle={activeRoomTitle}
                roomKind={activeRoomKind}
                policy={composerPolicy}
                members={resolvedComposerMembers}
                starters={composerStarters}
                value={draftValue}
                onValueChange={
                  onDraftChange ? (nextBody) => onDraftChange(activeRoomId, nextBody) : undefined
                }
                parentContributionId={replyParent?.contribution_id ?? null}
                parentSummary={replyParentSummary}
                onClearParent={onClearReplyParent}
                activeDisplayFilterPrincipalIds={selectedPrincipalId ? [selectedPrincipalId] : []}
                baseUrl={composerBaseUrl}
                transport={composerTransport}
                onMessageSent={onMessageSent}
              />
            </div>
          ) : null}
        </main>

        {showDesktopInspector ? (
          <div id={inspectorLandmarkId} className="tq-rooms-inspector-pane">
            {inspectorNode}
          </div>
        ) : null}
      </div>

      {effectiveViewport === "mobile" && openMobileDrawer !== null ? (
        <div
          className={`tq-drawer-backdrop ${
            openMobileDrawer === "rooms"
              ? "tq-drawer-backdrop--left"
              : "tq-drawer-backdrop--right"
          }`}
          data-testid={`mobile-drawer-backdrop-${openMobileDrawer}`}
          onClick={(event) => {
            if (event.target === event.currentTarget) {
              onCloseDrawer();
            }
          }}
        >
          <div
            id={`${baseId}-drawer-${openMobileDrawer}`}
            className="tq-drawer"
            role="dialog"
            aria-modal="true"
            aria-label={openMobileDrawer === "rooms" ? "Rooms and roster" : "Contextual inspector"}
            data-testid={`mobile-drawer-${openMobileDrawer}`}
            onKeyDown={onDrawerKeyDown}
          >
            <div className="tq-drawer-header">
              <h2 className="tq-drawer-title">
                {openMobileDrawer === "rooms" ? "Rooms & roster" : "Contextual inspector"}
              </h2>
              <button
                ref={onDrawerCloseElement}
                type="button"
                className="tq-button"
                onClick={onCloseDrawer}
              >
                Close drawer
              </button>
            </div>
            <div className="tq-drawer-body">
              {openMobileDrawer === "rooms" ? railNode : inspectorNode}
            </div>
          </div>
        </div>
      ) : null}

      <div
        role="status"
        aria-live="polite"
        aria-atomic="true"
        className="nw-sr-only"
        data-testid="workspace-batched-live-region"
      >
        {batchedLiveText}
      </div>
    </div>
  );
}

export function RoomsWorkspaceLayout(props: RoomsWorkspaceLayoutProps) {
  const baseId = useId();
  const [detectedViewport, setDetectedViewport] =
    useState<WorkspaceViewportMode>(detectViewportMode);
  const [inspectorCollapsed, setInspectorCollapsed] = useState<boolean>(
    () => (props.viewportMode ?? detectViewportMode()) === "intermediate",
  );
  const [openMobileDrawer, setOpenMobileDrawer] = useState<"rooms" | "inspector" | null>(null);
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>("overview");
  const [highlightedEvidenceId, setHighlightedEvidenceId] = useState<string | null>(null);
  const [selectedPrincipalId, setSelectedPrincipalId] = useState<string | null>(null);
  const [selectedMessage, setSelectedMessage] = useState<InspectorSelectedMessage | null>(null);
  const [replyParent, setReplyParent] = useState<ThreadContribution | null>(null);
  const [batchedLiveText, setBatchedLiveText] = useState<string>("");

  const mainRef = useRef<HTMLElement | null>(null);
  const wireScrollRef = useRef<HTMLElement | null>(null);
  const roomsTriggerRef = useRef<HTMLButtonElement | null>(null);
  const inspectorTriggerRef = useRef<HTMLButtonElement | null>(null);
  const drawerCloseRef = useRef<HTMLButtonElement | null>(null);
  const drawerRestoreFocusRef = useRef<HTMLButtonElement | null>(null);
  const prevViewportRef = useRef<WorkspaceViewportMode>(props.viewportMode ?? detectViewportMode());
  const prevRoomIdRef = useRef<string | null>(props.activeRoomId);
  const localReadingPositionsRef = useRef<
    Record<string, { readonly contributionId: string | null; readonly scrollTop: number }>
  >({});

  const seenAnnouncementIdsRef = useRef<Set<string>>(new Set());
  const pendingAnnouncementsRef = useRef<string[]>([]);
  const batchTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const handleMainElement = (element: HTMLElement | null) => {
    mainRef.current = element;
  };
  const handleWireScrollElement = (element: HTMLElement | null) => {
    wireScrollRef.current = element;
  };
  const handleRoomsTriggerElement = (element: HTMLButtonElement | null) => {
    roomsTriggerRef.current = element;
  };
  const handleInspectorTriggerElement = (element: HTMLButtonElement | null) => {
    inspectorTriggerRef.current = element;
  };
  const handleDrawerCloseElement = (element: HTMLButtonElement | null) => {
    drawerCloseRef.current = element;
    if (element) {
      element.focus();
    }
  };

  useEffect(() => {
    if (props.viewportMode !== undefined) {
      return;
    }
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
      return;
    }
    const mobileQuery = window.matchMedia("(max-width: 768px)");
    const intermediateQuery = window.matchMedia("(max-width: 1120px)");
    const update = () => {
      const next = detectViewportMode();
      setDetectedViewport(next);
      if (prevViewportRef.current !== next) {
        prevViewportRef.current = next;
        if (next === "intermediate") {
          setInspectorCollapsed(true);
          setOpenMobileDrawer(null);
        } else if (next === "desktop") {
          setInspectorCollapsed(false);
          setOpenMobileDrawer(null);
        }
      }
    };
    mobileQuery.addEventListener("change", update);
    intermediateQuery.addEventListener("change", update);
    return () => {
      mobileQuery.removeEventListener("change", update);
      intermediateQuery.removeEventListener("change", update);
    };
  }, [props.viewportMode]);

  useEffect(() => {
    if (props.viewportMode === undefined) {
      return;
    }
    const prev = prevViewportRef.current;
    prevViewportRef.current = props.viewportMode;
    if (prev !== props.viewportMode) {
      if (props.viewportMode === "intermediate") {
        setInspectorCollapsed(true);
        setOpenMobileDrawer(null);
      } else if (props.viewportMode === "desktop") {
        setInspectorCollapsed(false);
        setOpenMobileDrawer(null);
      }
    }
  }, [props.viewportMode]);

  useEffect(() => {
    const liveAnnouncements = props.liveAnnouncements ?? [];
    const batchMs = props.announcementBatchMs ?? 400;
    const newlyArrived: string[] = [];
    for (const item of liveAnnouncements) {
      if (!seenAnnouncementIdsRef.current.has(item.id)) {
        seenAnnouncementIdsRef.current.add(item.id);
        const trimmed = item.text.trim();
        if (trimmed.length > 0) {
          newlyArrived.push(trimmed);
        }
      }
    }
    if (newlyArrived.length === 0) {
      return;
    }
    pendingAnnouncementsRef.current.push(...newlyArrived);

    const flush = () => {
      batchTimerRef.current = null;
      const batch = pendingAnnouncementsRef.current.splice(0);
      if (batch.length === 0) {
        return;
      }
      if (batch.length === 1) {
        setBatchedLiveText(batch[0]!);
      } else {
        setBatchedLiveText(`${batch.length} updates: ${batch.join(" · ")}`);
      }
    };

    if (batchMs <= 0) {
      flush();
      return;
    }

    if (batchTimerRef.current === null) {
      batchTimerRef.current = setTimeout(flush, batchMs);
    }
  }, [props.announcementBatchMs, props.liveAnnouncements]);

  useEffect(() => {
    return () => {
      if (batchTimerRef.current !== null) {
        clearTimeout(batchTimerRef.current);
      }
    };
  }, []);

  useLayoutEffect(() => {
    if (prevRoomIdRef.current === props.activeRoomId) {
      return;
    }
    prevRoomIdRef.current = props.activeRoomId;
    setSelectedPrincipalId(null);
    setSelectedMessage(null);
    setReplyParent(null);
    setHighlightedEvidenceId(null);

    if (!props.activeRoomId) {
      return;
    }
    const saved =
      props.readingPosition ?? localReadingPositionsRef.current[props.activeRoomId] ?? null;
    if (wireScrollRef.current && saved) {
      wireScrollRef.current.scrollTop = saved.scrollTop;
    }
  }, [props.activeRoomId, props.readingPosition]);

  const handleCloseDrawer = () => {
    const restoreButton = drawerRestoreFocusRef.current;
    drawerRestoreFocusRef.current = null;
    setOpenMobileDrawer(null);
    restoreButton?.focus();
  };

  const handleOpenRoomsDrawer = () => {
    drawerRestoreFocusRef.current = roomsTriggerRef.current;
    setOpenMobileDrawer("rooms");
  };

  const handleOpenInspectorDrawer = (tab?: InspectorTab) => {
    if (tab) {
      setInspectorTab(tab);
    }
    drawerRestoreFocusRef.current = inspectorTriggerRef.current;
    setOpenMobileDrawer("inspector");
  };

  const handleDrawerKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      handleCloseDrawer();
    }
  };

  const handleSelectRoomFromWorkspace = (nextRoomId: string) => {
    if (props.activeRoomId && props.activeRoomId !== nextRoomId) {
      const scrollTop = wireScrollRef.current?.scrollTop ?? 0;
      const snapshot = {
        contributionId:
          selectedMessage?.contribution_id ?? props.readingPosition?.contributionId ?? null,
        scrollTop,
      };
      localReadingPositionsRef.current[props.activeRoomId] = snapshot;
      props.onSaveReadingPosition?.(props.activeRoomId, snapshot);
    }
    if (openMobileDrawer === "rooms") {
      handleCloseDrawer();
    }
    props.onSelectRoom(nextRoomId);
  };

  const openInspectorToTab = (tab: InspectorTab) => {
    setInspectorTab(tab);
    const mode = props.viewportMode ?? detectedViewport;
    if (mode === "mobile") {
      handleOpenInspectorDrawer(tab);
    } else {
      setInspectorCollapsed(false);
    }
  };

  const handleSelectEvidenceFromWire = (evidenceId: string, contributionId?: string) => {
    setHighlightedEvidenceId(evidenceId);
    if (contributionId) {
      const found = props.contributions.find((c) => c.contribution_id === contributionId);
      if (found) {
        setSelectedMessage(toSelectedInspectorMessage(found));
      }
    }
    openInspectorToTab("evidence");
  };

  const handleJumpToTarget = (targetKind: "contribution" | "artifact", targetId: string) => {
    if (openMobileDrawer === "inspector") {
      handleCloseDrawer();
    }
    if (targetKind === "contribution") {
      const element = mainRef.current?.querySelector<HTMLElement>(
        `[data-contribution-id="${targetId}"]`,
      );
      element?.focus();
    } else {
      openInspectorToTab("overview");
    }
  };

  const handleWireScroll = () => {
    if (!props.activeRoomId || !wireScrollRef.current) {
      return;
    }
    const nextTop = wireScrollRef.current.scrollTop;
    localReadingPositionsRef.current[props.activeRoomId] = {
      contributionId:
        selectedMessage?.contribution_id ?? props.readingPosition?.contributionId ?? null,
      scrollTop: nextTop,
    };
  };

  const handleSkipToMain = () => {
    mainRef.current?.focus();
  };

  const handleToggleInspector = () => {
    setInspectorCollapsed((prev) => !prev);
  };

  const handleCollapseInspector = () => {
    setInspectorCollapsed(true);
  };

  const handleClearReplyParent = () => {
    setReplyParent(null);
  };

  return (
    <RoomsWorkspaceLayoutView
      {...props}
      baseId={baseId}
      detectedViewport={detectedViewport}
      inspectorCollapsed={inspectorCollapsed}
      openMobileDrawer={openMobileDrawer}
      inspectorTab={inspectorTab}
      highlightedEvidenceId={highlightedEvidenceId}
      selectedPrincipalId={selectedPrincipalId}
      selectedMessage={selectedMessage}
      replyParent={replyParent}
      batchedLiveText={batchedLiveText}
      onMainElement={handleMainElement}
      onWireScrollElement={handleWireScrollElement}
      onRoomsTriggerElement={handleRoomsTriggerElement}
      onInspectorTriggerElement={handleInspectorTriggerElement}
      onDrawerCloseElement={handleDrawerCloseElement}
      onSkipToMain={handleSkipToMain}
      onToggleInspector={handleToggleInspector}
      onCollapseInspector={handleCollapseInspector}
      onOpenRoomsDrawer={handleOpenRoomsDrawer}
      onOpenInspectorDrawer={handleOpenInspectorDrawer}
      onCloseDrawer={handleCloseDrawer}
      onDrawerKeyDown={handleDrawerKeyDown}
      onSelectRoomFromWorkspace={handleSelectRoomFromWorkspace}
      onSelectPrincipal={setSelectedPrincipalId}
      onSelectInspectorTab={setInspectorTab}
      onOpenInspectorToTab={openInspectorToTab}
      onHighlightEvidence={setHighlightedEvidenceId}
      onSelectEvidenceFromWire={handleSelectEvidenceFromWire}
      onJumpToTarget={handleJumpToTarget}
      onWireScroll={handleWireScroll}
      onReply={setReplyParent}
      onClearReplyParent={handleClearReplyParent}
    />
  );
}
