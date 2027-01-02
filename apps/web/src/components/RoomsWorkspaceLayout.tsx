import { MarketChartButton, type MarketChartExternalRequest } from "./MarketChart";
import { PortfolioCapsButton } from "./PortfolioCapsDrawer";
import { MarketTickerRibbon } from "./MarketTickerRibbon";
import { AccountButton } from "../accounts/AccountButton";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent, KeyboardEventHandler } from "react";
import { wrapDialogTab } from "./dialogFocus";

import "../styles/rooms.css";
import type { MastheadPrivacyTriggerProps } from "../AppPrivacyController";
import type { BotCharacterId } from "./BotAvatar";
import type {
  BadgeBotSummary,
  BadgeCancelConflictNotice,
  BadgeRuntimeBotRun,
} from "./BotCapabilityBadge";
import type {
  CardDisclosureDecisionInput,
  CardDisclosureProposal,
} from "./DisclosureApprovalCard";
import {
  BotIcon,
  ChevronIcon,
  CloseIcon,
  LockIcon,
  TerminalMark,
  MenuIcon,
  PanelLeftIcon,
  PanelRightIcon,
  RebriefIcon,
  SearchPinIcon,
  ShieldIcon,
} from "./Icons";
import {
  MessageThreadList,
  type ThreadContribution,
  type ThreadParentSummary,
} from "./MessageThreadList";
import { partitionCollapsedThreadContributions } from "./threadPartition";
import type {
  RebriefArtifactFocusRequest,
  RebriefComparisonProps,
  RebriefPendingRetryKey,
} from "./RebriefComparison";
import {
  RoomComposer,
  type ComposerMember,
  type ComposerMessageCreated,
  type ComposerParentSummary,
  type ComposerPolicy,
  type ComposerPreviewTransport,
  type ComposerScenarioStarter,
} from "./RoomComposer";
import { useCatalysts } from "../hooks/useCatalysts";
import { useCitationJump } from "../hooks/useCitationJump";
import { useThesisJournal } from "../hooks/useThesisJournal";
import { useCompiledBrief } from "../hooks/useCompiledBrief";
import type { CatalystsPanelProps } from "./CatalystsPanel";
import type { ThesisJournalPanelProps } from "./ThesisJournalPanel";
import {
  CompiledBriefView,
  type CompiledBriefViewProps,
} from "./CompiledBriefView";
import { parseDocumentCitationString } from "./citationParser";
import {
  InspectorAlertsBanner,
  RoomInspector,
  type InspectorBookData,
  type InspectorBriefingData,
  type InspectorCitedDocumentState,
  type InspectorClaimLink,
  type InspectorEvidenceItem,
  type InspectorLedgerData,
  type InspectorMissingVoice,
  type InspectorSelectedMessage,
  type InspectorTab,
  type InspectorToolReceipt,
  type InspectorVerdictData,
} from "./RoomInspector";
import type {
  PinPanelItem,
  PinPanelScope,
  RoomSearchPinsPanelProps,
  SearchPanelQuery,
} from "./RoomSearchPinsPanel";
import {
  RoomsRail,
  type BotDissentNote,
  type RailPresenceSnapshot,
  type RailRoomMember,
  type RailRoomSummary,
  type RailUnreadCounts,
} from "./RoomsRail";
import type {
  CardApprovalDecisionInput,
  CardApprovalRequestSummary,
} from "./ToolApprovalCard";
import type { TurnActivityData } from "./TurnActivityBar";

export interface WorkspaceRoomPin {
  readonly pin_id: string;
  readonly room_id: string;
  readonly scope: PinPanelScope;
  readonly target_kind: "contribution" | "artifact";
  readonly target_id: string;
  readonly target_seq: number;
  readonly revision: number;
  readonly label?: string | null;
  readonly created_by_principal_id: string;
  readonly created_at: string;
  readonly summary_pill?: string | null;
}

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
  readonly sharedRole?: "member" | "viewer";
  // A member feed is filtered by event sequence in storage. Contribution order is a separate counter.
  readonly sharedHistoryStart?: number;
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
  readonly briefingsById?: Readonly<Record<string, InspectorBriefingData>>;
  readonly verdict?: InspectorVerdictData | null;
  readonly verdictsByArtifactId?: Readonly<Record<string, InspectorVerdictData>>;
  readonly pins?: readonly WorkspaceRoomPin[];
  readonly approvalsById?: Readonly<Record<string, CardApprovalRequestSummary>>;
  readonly disclosuresById?: Readonly<Record<string, CardDisclosureProposal>>;
  readonly claims?: readonly InspectorClaimLink[];
  readonly evidence: readonly InspectorEvidenceItem[];
  readonly ledger?: InspectorLedgerData | null;
  readonly missingVoices?: readonly InspectorMissingVoice[];
  readonly book?: InspectorBookData | null;
  readonly toolReceipts?: readonly InspectorToolReceipt[];
  readonly onDecideApproval?: (
    approvalId: string,
    request: CardApprovalDecisionInput,
  ) => Promise<unknown> | void;
  readonly onRefreshApproval?: (approvalId: string) => Promise<unknown> | void;
  readonly onDecideDisclosure?: (
    disclosureId: string,
    request: CardDisclosureDecisionInput,
  ) => Promise<unknown> | void;
  readonly onRefreshDisclosure?: (disclosureId: string) => Promise<unknown> | void;
  readonly rebriefProps?: RebriefComparisonProps | null;
  readonly searchPinsProps?: RoomSearchPinsPanelProps | null;
  readonly catalystsProps?: CatalystsPanelProps | null;
  readonly thesisJournalProps?: ThesisJournalPanelProps | null;
  readonly compiledBriefProps?: CompiledBriefViewProps | null;
  readonly compiledBriefOpen?: boolean;
  readonly onOpenCompiledBrief?: () => void;
  readonly onCloseCompiledBrief?: () => void;
  readonly onCompiledBriefTriggerElement?: (element: HTMLButtonElement | null) => void;
  readonly onCompiledBriefDialogElement?: (element: HTMLElement | null) => void;
  readonly onCompiledBriefDialogKeyDown?: KeyboardEventHandler<HTMLElement>;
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
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly dualModeRail?: boolean;
  readonly bots?: readonly BadgeBotSummary[];
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly botLoadoutBadgesByPrincipalId?: Readonly<
    Record<string, { readonly internet: boolean; readonly heartbeat: boolean }>
  >;
  readonly onConfigureBot?: (principalId: string) => void;
  readonly activeRuns?: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshRuntimeState?: () => Promise<unknown> | void;
  readonly onSelectRoom: (roomId: string) => void;
  readonly onOpenCreateRoom?: () => void;
  readonly onOpenAddBot?: () => void;
  readonly onOpenPromoteRoom?: (roomId: string) => void;
  readonly onOpenInvite?: () => void;
  readonly onUpdateReplyPolicy?: (replyPolicy: {
    readonly mode: "explicit_only" | "coordinator_opt_in";
    readonly coordinator_principal_id: string | null;
    readonly allow_broadcast: boolean;
    readonly allow_handoffs: boolean;
  }) => Promise<void> | void;
  readonly onStopBranch?: (runId: string, turnId: string) => void;
  readonly onCancelTurn?: (turnId: string) => void;
}

export interface RoomsWorkspaceLayoutViewProps extends RoomsWorkspaceLayoutProps {
  readonly baseId: string;
  readonly detectedViewport: WorkspaceViewportMode;
  readonly railCollapsed: boolean;
  readonly inspectorCollapsed: boolean;
  readonly openMobileDrawer: "rooms" | "inspector" | null;
  readonly mobileMenuOpen: boolean;
  readonly inspectorTab: InspectorTab;
  readonly highlightedEvidenceId: string | null;
  readonly citedDocument?: InspectorCitedDocumentState | null;
  readonly missingEvidenceId?: string | null;
  readonly citationFocusRequestId?: number;
  readonly highlightedContributionId: string | null;
  readonly highlightedArtifactId: string | null;
  readonly contributionFocusRequest: {
    readonly contributionId: string;
    readonly requestId: number;
  } | null;
  readonly showNewReplyPill: boolean;
  readonly focusedArtifactRequest: RebriefArtifactFocusRequest | null;
  readonly pendingRebriefKeyByScope: Readonly<Record<string, RebriefPendingRetryKey | null>>;
  readonly successfulSearchQueryByScope: Readonly<Record<string, SearchPanelQuery | null>>;
  readonly selectedPrincipalId: string | null;
  readonly inspectedBotPrincipalId: string | null;
  readonly selectedMessage: InspectorSelectedMessage | null;
  readonly replyParent: ThreadContribution | null;
  readonly batchedLiveText: string;
  readonly markingRead: boolean;
  readonly readStateError: string | null;
  readonly chartRequest: MarketChartExternalRequest | null;
  readonly onSelectTickerSymbol: (symbol: string) => void;
  readonly onShellElement: (element: HTMLElement | null) => void;
  readonly onMainElement: (element: HTMLElement | null) => void;
  readonly onWireScrollElement: (element: HTMLElement | null) => void;
  readonly onRoomsTriggerElement: (element: HTMLButtonElement | null) => void;
  readonly onInspectorTriggerElement: (element: HTMLButtonElement | null) => void;
  readonly onMobileMenuTriggerElement: (element: HTMLButtonElement | null) => void;
  readonly onDrawerContainerElement: (element: HTMLElement | null) => void;
  readonly onDrawerCloseElement: (element: HTMLButtonElement | null) => void;
  readonly onSkipToMain: () => void;
  readonly onToggleRail: () => void;
  readonly onCollapseRail: () => void;
  readonly onToggleInspector: () => void;
  readonly onCollapseInspector: () => void;
  readonly onToggleMobileMenu: () => void;
  readonly onCloseMobileMenu: () => void;
  readonly onOpenRoomsDrawer: () => void;
  readonly onOpenInspectorDrawer: (tab?: InspectorTab) => void;
  readonly onCloseDrawer: () => void;
  readonly onDrawerKeyDown: KeyboardEventHandler<HTMLElement>;
  readonly onSelectRoomFromWorkspace: (roomId: string) => void;
  readonly onSelectPrincipal: (principalId: string | null) => void;
  readonly onInspectBotSpec: (principalId: string) => void;
  readonly onSelectInspectorTab: (tab: InspectorTab) => void;
  readonly onOpenInspectorToTab: (tab: InspectorTab) => void;
  readonly onHighlightEvidence: (evidenceId: string | null) => void;
  readonly onSelectEvidenceFromWire: (evidenceId: string, contributionId?: string) => void;
  readonly onJumpToTarget: (targetKind: "contribution" | "artifact", targetId: string) => void;
  readonly onJumpToPin: (targetKind: "contribution" | "artifact", targetId: string) => void;
  readonly onJumpToLatestReply: () => void;
  readonly onWireScroll: () => void;
  readonly onReply: (contribution: ThreadContribution) => void;
  readonly onClearReplyParent: () => void;
  readonly onMarkAllRead: (roomId: string, highestVisibleSeq: number) => void;
  readonly onConsumeFocusedArtifactRequest: (requestId: number) => void;
  readonly onUpdatePendingRebriefKey: (
    scopeKey: string,
    entry: RebriefPendingRetryKey | null,
    clearedKey?: string,
  ) => void;
  readonly onBeginSearchEpoch: (scopeKey: string) => number;
  readonly onUpdateSuccessfulSearchQuery: (
    scopeKey: string,
    query: SearchPanelQuery | null,
    epoch?: number,
  ) => void;
}

const MAX_SEEN_ANNOUNCEMENT_IDS = 500;
const NEAR_BOTTOM_AUTO_SCROLL_THRESHOLD_PX = 120;
const PIN_PILL_STYLE: CSSProperties = {
  borderColor: "var(--nw-hairline-accent)",
  color: "var(--nw-accent)",
  backgroundColor: "var(--nw-card-bg)",
  minHeight: "28px",
  maxWidth: "100%",
  overflowWrap: "anywhere",
};

const NEW_REPLY_PILL_WRAP_STYLE: CSSProperties = {
  display: "flex",
  justifyContent: "center",
  padding: "6px 12px",
  backgroundColor: "var(--nw-canvas)",
  borderTop: "1px solid var(--nw-hairline)",
};

const NEW_REPLY_PILL_BUTTON_STYLE: CSSProperties = {
  minHeight: "36px",
  padding: "6px 14px",
  backgroundColor: "var(--nw-accent)",
  color: "var(--nw-action-ink)",
  border: "1px solid var(--nw-mast-rule)",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  fontWeight: 700,
  cursor: "pointer",
};

interface ResolvedHeaderPin {
  readonly targetKind: "contribution" | "artifact";
  readonly targetId: string;
  readonly label: string;
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

function scrollElementToBottom(element: HTMLElement, smooth: boolean): void {
  const targetTop = Math.max(0, element.scrollHeight - element.clientHeight);
  const behavior: ScrollBehavior = smooth && !prefersReducedMotion() ? "smooth" : "auto";
  if (typeof element.scrollTo === "function") {
    element.scrollTo({ top: targetTop, behavior });
  } else {
    element.scrollTop = targetTop;
  }
}

function scrollTargetIntoViewAndFocus(element: HTMLElement): void {
  const behavior: ScrollBehavior = prefersReducedMotion() ? "auto" : "smooth";
  if (typeof element.scrollIntoView === "function") {
    element.scrollIntoView({ behavior, block: "center" });
  }
  element.focus();
}

function findElementByDataAttr(
  root: HTMLElement | null,
  attributeName: string,
  expectedValue: string,
): HTMLElement | null {
  if (!root) {
    return null;
  }
  const candidates = root.querySelectorAll<HTMLElement>(`[${attributeName}]`);
  for (const candidate of candidates) {
    if (candidate.getAttribute(attributeName) === expectedValue) {
      return candidate;
    }
  }
  return null;
}

function formatPinPillText(pin: WorkspaceRoomPin | (PinPanelItem & { readonly summary_pill?: string | null })): string {
  if ("summary_pill" in pin && typeof pin.summary_pill === "string" && pin.summary_pill.trim().length > 0) {
    return pin.summary_pill.trim();
  }
  if (pin.label && pin.label.trim().length > 0) {
    const trimmed = pin.label.trim();
    return /^pinned\b/i.test(trimmed) ? trimmed : `Pinned · ${trimmed}`;
  }
  return "Pinned";
}

function resolvePrimaryHeaderPin(
  pins: readonly WorkspaceRoomPin[] | undefined,
  searchPinsProps: RoomSearchPinsPanelProps | null | undefined,
  contributions: readonly ThreadContribution[],
  briefingsById: Readonly<Record<string, InspectorBriefingData>>,
  historyVisibleFromSeq: number,
): ResolvedHeaderPin | null {
  if (pins && pins.length > 0) {
    const visiblePins = pins.filter((pin) => pin.target_seq >= historyVisibleFromSeq);
    if (visiblePins.length > 0) {
      const preferred = visiblePins.find((pin) => pin.scope === "room") ?? visiblePins[0]!;
      return {
        targetKind: preferred.target_kind,
        targetId: preferred.target_id,
        label: formatPinPillText(preferred),
      };
    }
  }

  const visibleRoomPanelPin = searchPinsProps?.roomPins.find(
    (pin) => pin.target_seq >= historyVisibleFromSeq,
  );
  const visiblePersonalPanelPin = searchPinsProps?.personalPins.find(
    (pin) => pin.target_seq >= historyVisibleFromSeq,
  );
  const fallbackPanelPin = visibleRoomPanelPin ?? visiblePersonalPanelPin ?? null;
  if (fallbackPanelPin) {
    return {
      targetKind: fallbackPanelPin.target_kind,
      targetId: fallbackPanelPin.target_id,
      label: formatPinPillText(fallbackPanelPin),
    };
  }

  const pinnedContribution = contributions.find(
    (entry) =>
      entry.order >= historyVisibleFromSeq &&
      Boolean(entry.pinned_in_room || entry.pinned_by_me),
  );
  if (pinnedContribution) {
    if (pinnedContribution.linked_briefing_artifact_id) {
      const linkedBrief = Object.hasOwn(
        briefingsById,
        pinnedContribution.linked_briefing_artifact_id,
      )
        ? briefingsById[pinnedContribution.linked_briefing_artifact_id]
        : undefined;
      const briefTitle = linkedBrief
        ? `Pinned · ${linkedBrief.title} (v${linkedBrief.version})`
        : `Pinned · ${pinnedContribution.title}`;
      return {
        targetKind: "artifact",
        targetId: pinnedContribution.linked_briefing_artifact_id,
        label: briefTitle,
      };
    }
    return {
      targetKind: "contribution",
      targetId: pinnedContribution.contribution_id,
      label: `Pinned · ${pinnedContribution.title || pinnedContribution.summary}`,
    };
  }

  return null;
}

function contributionVisibleUnderPrincipalFilter(
  contribution: ThreadContribution,
  principalId: string | null,
  turns: readonly TurnActivityData[],
  tuckedByTurnId: ReadonlyMap<string, readonly ThreadContribution[]>,
): boolean {
  if (!principalId) {
    return true;
  }
  if (contribution.author.principal_id === principalId) {
    return true;
  }
  if (!contribution.turn_id) {
    return false;
  }
  const turn = turns.find((entry) => entry.turn_id === contribution.turn_id);
  if (!turn) {
    return false;
  }
  const tucked = tuckedByTurnId.get(turn.turn_id) ?? [];
  if (tucked.some((entry) => entry.author.principal_id === principalId)) {
    return true;
  }
  if (turn.runs.some((run) => run.bot_principal_id === principalId)) {
    return true;
  }
  return turn.handoffs.some(
    (handoff) =>
      handoff.requester_principal_id === principalId ||
      handoff.target_principal_id === principalId,
  );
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
      return "Connecting…";
    case "polling":
      return "Reconnecting…";
    case "unauthorized":
      return "Authorization required";
    case "error":
      return "Room updates paused";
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

function formatBotMentionDescription(
  member: RailRoomMember,
  bot: BadgeBotSummary | undefined,
): string | null {
  if (bot) {
    const role = bot.definition.role.trim();
    const summary = bot.definition.instructions_summary.trim();
    if (role && summary) {
      const compactSummary = summary.length > 96 ? `${summary.slice(0, 95)}…` : summary;
      return `${role} — ${compactSummary}`;
    }
    if (role) {
      return role;
    }
    if (summary) {
      return summary.length > 110 ? `${summary.slice(0, 109)}…` : summary;
    }
  }
  return member.specialty?.trim() || null;
}

function mapComposerMembers(
  composerMembers: readonly ComposerMember[] | undefined,
  members: readonly RailRoomMember[],
  bots: readonly BadgeBotSummary[] | undefined,
): readonly ComposerMember[] {
  const botByPrincipalId = new Map<string, BadgeBotSummary>();
  for (const bot of bots ?? []) {
    botByPrincipalId.set(bot.principal_id, bot);
  }
  const memberByPrincipalId = new Map<string, RailRoomMember>();
  for (const member of members) {
    memberByPrincipalId.set(member.principal_id, member);
  }

  if (composerMembers) {
    return composerMembers.map((member) => {
      if (member.description) {
        return member;
      }
      const railMember = memberByPrincipalId.get(member.principal_id);
      const description = formatBotMentionDescription(
        railMember ?? member,
        botByPrincipalId.get(member.principal_id),
      );
      return description ? { ...member, description } : member;
    });
  }
  return members.map((member) => {
    const description = formatBotMentionDescription(
      member,
      botByPrincipalId.get(member.principal_id),
    );
    return {
      principal_id: member.principal_id,
      kind: member.kind,
      display_name: member.display_name,
      ...(member.handle ? { handle: member.handle } : {}),
      room_role: member.room_role,
      status: member.status,
      ...(description ? { description } : {}),
    };
  });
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

function resolveArtifactTargetTab(
  targetId: string,
  briefing: InspectorBriefingData | null,
  verdict: InspectorVerdictData | null,
  ledger: InspectorLedgerData | null,
  book: InspectorBookData | null,
  rebriefProps: RebriefComparisonProps | null,
): InspectorTab | null {
  if (
    targetId === briefing?.artifact_id ||
    targetId === verdict?.artifact_id ||
    targetId === ledger?.artifact_id ||
    targetId === book?.artifact_id
  ) {
    return "overview";
  }
  if (
    rebriefProps &&
    (rebriefProps.mandateVersions.some((m) => m.artifact_id === targetId) ||
      rebriefProps.syntheses.some((s) => s.artifact_id === targetId))
  ) {
    return "rebrief";
  }
  return null;
}

function extractNewAnnouncements(
  liveAnnouncements: readonly WorkspaceLiveAnnouncement[],
  seenIds: Set<string>,
  lastProcessedId: string | null,
): { readonly newlyArrived: readonly string[]; readonly nextLastId: string | null } {
  if (liveAnnouncements.length === 0) {
    return { newlyArrived: [], nextLastId: lastProcessedId };
  }
  // Scan backwards from tail to skip already-processed prefix without replaying evicted IDs (F33).
  let startIndex = 0;
  if (lastProcessedId !== null) {
    for (let idx = liveAnnouncements.length - 1; idx >= 0; idx -= 1) {
      if (liveAnnouncements[idx]?.id === lastProcessedId) {
        startIndex = idx + 1;
        break;
      }
    }
  }
  const newlyArrived: string[] = [];
  for (let idx = startIndex; idx < liveAnnouncements.length; idx += 1) {
    const item = liveAnnouncements[idx]!;
    if (!seenIds.has(item.id)) {
      seenIds.add(item.id);
      while (seenIds.size > MAX_SEEN_ANNOUNCEMENT_IDS) {
        const oldest = seenIds.values().next().value;
        if (oldest === undefined) {
          break;
        }
        seenIds.delete(oldest);
      }
      const trimmed = item.text.trim();
      if (trimmed.length > 0) {
        newlyArrived.push(trimmed);
      }
    }
  }
  return {
    newlyArrived,
    nextLastId: liveAnnouncements[liveAnnouncements.length - 1]?.id ?? lastProcessedId,
  };
}

export function RoomsWorkspaceLayoutView({
  baseId,
  productName = "TerminalQ",
  sharedRole,
  sharedHistoryStart,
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
  briefingsById,
  verdict = null,
  verdictsByArtifactId,
  pins,
  approvalsById,
  disclosuresById,
  claims = [],
  evidence,
  ledger = null,
  missingVoices = [],
  book = null,
  toolReceipts = [],
  rebriefProps = null,
  searchPinsProps = null,
  catalystsProps = null,
  thesisJournalProps = null,
  compiledBriefProps = null,
  compiledBriefOpen = false,
  onOpenCompiledBrief,
  onCloseCompiledBrief,
  onCompiledBriefTriggerElement,
  onCompiledBriefDialogElement,
  onCompiledBriefDialogKeyDown,
  composerPolicy = null,
  composerMembers,
  composerStarters = [],
  composerTransport,
  composerBaseUrl,
  draftValue,
  readingPosition = null,
  streamStatus = "open",
  viewportMode,
  privacyTrigger,
  dualModeRail = false,
  bots,
  botAvatarByPrincipalId,
  botLoadoutBadgesByPrincipalId,
  onConfigureBot,
  activeRuns,
  busyRunIds,
  cancelConflictByRunId,
  onCancelRun,
  onRefreshRuntimeState,
  detectedViewport,
  railCollapsed,
  inspectorCollapsed,
  openMobileDrawer,
  mobileMenuOpen,
  inspectorTab,
  highlightedEvidenceId,
  citedDocument = null,
  missingEvidenceId = null,
  citationFocusRequestId = 0,
  highlightedContributionId,
  highlightedArtifactId,
  contributionFocusRequest,
  showNewReplyPill,
  focusedArtifactRequest,
  pendingRebriefKeyByScope,
  successfulSearchQueryByScope,
  selectedPrincipalId,
  inspectedBotPrincipalId,
  selectedMessage,
  replyParent,
  batchedLiveText,
  markingRead,
  readStateError,
  chartRequest,
  onSelectTickerSymbol,
  onShellElement,
  onMainElement,
  onWireScrollElement,
  onRoomsTriggerElement,
  onInspectorTriggerElement,
  onMobileMenuTriggerElement,
  onDrawerContainerElement,
  onDrawerCloseElement,
  onSkipToMain,
  onToggleRail,
  onCollapseRail,
  onToggleInspector,
  onCollapseInspector,
  onToggleMobileMenu,
  onCloseMobileMenu,
  onOpenRoomsDrawer,
  onOpenInspectorDrawer,
  onCloseDrawer,
  onDrawerKeyDown,
  onSelectRoomFromWorkspace,
  onSelectPrincipal,
  onInspectBotSpec,
  onSelectInspectorTab,
  onOpenInspectorToTab,
  onHighlightEvidence,
  onSelectEvidenceFromWire,
  onJumpToTarget,
  onJumpToPin,
  onJumpToLatestReply,
  onWireScroll,
  onReply,
  onClearReplyParent,
  onMarkAllRead,
  onConsumeFocusedArtifactRequest,
  onUpdatePendingRebriefKey,
  onBeginSearchEpoch,
  onUpdateSuccessfulSearchQuery,
  onDraftChange,
  onMessageSent,
  onAdvanceReadState,
  onOpenCreateRoom,
  onOpenAddBot,
  onOpenPromoteRoom,
  onOpenInvite,
  onUpdateReplyPolicy,
  onStopBranch,
  onCancelTurn,
  onDecideApproval,
  onRefreshApproval,
  onDecideDisclosure,
  onRefreshDisclosure,
}: RoomsWorkspaceLayoutViewProps) {
  const effectiveViewport = viewportMode ?? detectedViewport;
  const isMobileDrawerOpen = effectiveViewport === "mobile" && openMobileDrawer !== null;
  const filteredMember = members.find(member => member.principal_id === selectedPrincipalId && member.status !== "removed");
  const participantCount = members.filter((member) => member.status !== "removed").length;
  const mainLandmarkId = `${baseId}-main`;
  const railLandmarkId = `${baseId}-rail`;
  const inspectorLandmarkId = `${baseId}-inspector`;

  const highestVisibleSeq = contributions.reduce((max, item) => Math.max(max, item.order), 0);
  const activeUnread = activeRoomId ? unreadByRoomId[activeRoomId] : undefined;
  // Never sum overlapping server unread categories into an invented total (F22).
  const hasAnyUnread =
    (activeUnread?.unread_replies ?? 0) > 0 ||
    (activeUnread?.unread_mentions ?? 0) > 0 ||
    (activeUnread?.unread_approvals ?? 0) > 0;

  const allMissingVoices = mergeMissingVoices(missingVoices, turns);
  const participantsById = mapParticipantsById(members);
  const resolvedComposerMembers = mapComposerMembers(composerMembers, members, bots);
  const replyParentSummary = resolveReplyParentSummary(replyParent, parentSummariesById);

  const mergedBriefingsById: Record<string, InspectorBriefingData> = {
    ...(briefingsById ?? {}),
  };
  if (briefing) {
    mergedBriefingsById[briefing.artifact_id] = briefing;
  }

  const toolReceiptsById: Record<string, InspectorToolReceipt> = {};
  for (const receipt of toolReceipts) {
    toolReceiptsById[receipt.tool_call_id] = receipt;
  }

  const { tuckedByTurnId } = partitionCollapsedThreadContributions(
    contributions,
    turns,
    historyVisibleFromSeq,
  );

  // F05: Only suppress top synthesis banner when an inline Brief is actually visible
  // within historyVisibleFromSeq and the active display filter.
  const hasInlineBriefContribution = Boolean(
    briefing &&
      contributions.some(
        (item) =>
          item.order >= historyVisibleFromSeq &&
          item.linked_briefing_artifact_id === briefing.artifact_id &&
          contributionVisibleUnderPrincipalFilter(
            item,
            selectedPrincipalId,
            turns,
            tuckedByTurnId,
          ),
      ),
  );

  const primaryHeaderPin = resolvePrimaryHeaderPin(
    pins,
    searchPinsProps,
    contributions,
    mergedBriefingsById,
    historyVisibleFromSeq,
  );

  // Only offer local jump buttons for individually resolvable targets when no external handler is supplied (F08).
  const canResolveTargetLocally = (
    targetKind: "contribution" | "artifact",
    targetId: string,
  ): boolean => {
    if (targetKind === "contribution") {
      return contributions.some((item) => item.contribution_id === targetId);
    }
    return (
      resolveArtifactTargetTab(targetId, briefing, verdict, ledger, book, rebriefProps) !== null
    );
  };

  // Scope inspector, retry keys, and search pagination strictly to active room AND principal identity (F06, F19, F31, F32).
  const inspectorScopeKey = `${activeRoomId ?? "no-room"}::${searchPinsProps?.currentPrincipalId ?? "anon"}`;

  const enhancedRebriefProps: RebriefComparisonProps | null = rebriefProps
    ? {
        ...rebriefProps,
        focusedArtifactRequest:
          focusedArtifactRequest ?? rebriefProps.focusedArtifactRequest ?? null,
        onConsumeFocusedArtifactRequest: (requestId) => {
          rebriefProps.onConsumeFocusedArtifactRequest?.(requestId);
          onConsumeFocusedArtifactRequest(requestId);
        },
        pendingRetryKey:
          rebriefProps.pendingRetryKey !== undefined
            ? rebriefProps.pendingRetryKey
            : (pendingRebriefKeyByScope[inspectorScopeKey] ?? null),
        onPendingRetryKeyChange: (entry, clearedKey) => {
          rebriefProps.onPendingRetryKeyChange?.(entry, clearedKey);
          onUpdatePendingRebriefKey(inspectorScopeKey, entry, clearedKey);
        },
      }
    : null;

  const enhancedSearchPinsProps: RoomSearchPinsPanelProps | null = searchPinsProps
    ? {
        ...searchPinsProps,
        initialSuccessfulQuery:
          searchPinsProps.initialSuccessfulQuery !== undefined
            ? searchPinsProps.initialSuccessfulQuery
            : searchPinsProps.searchResult?.room_id === activeRoomId
              ? (successfulSearchQueryByScope[inspectorScopeKey] ?? null)
              : null,
        onBeginSearchEpoch:
          searchPinsProps.onBeginSearchEpoch !== undefined
            ? searchPinsProps.onBeginSearchEpoch
            : () => onBeginSearchEpoch(inspectorScopeKey),
        onSuccessfulQueryChange: (query, epoch) => {
          searchPinsProps.onSuccessfulQueryChange?.(query, epoch);
          if (searchPinsProps.onBeginSearchEpoch === undefined) {
            onUpdateSuccessfulSearchQuery(inspectorScopeKey, query, epoch);
          }
        },
        canJumpToTarget:
          searchPinsProps.onJumpToTarget !== undefined
            ? searchPinsProps.canJumpToTarget
            : canResolveTargetLocally,
        onJumpToTarget: (kind, targetId, seq) => {
          searchPinsProps.onJumpToTarget?.(kind, targetId, seq);
          onJumpToTarget(kind, targetId);
        },
      }
    : null;

  const inspectorNode = (
    <RoomInspector
      key={inspectorScopeKey}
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
      bots={bots}
      botAvatarByPrincipalId={botAvatarByPrincipalId}
      selectedBotPrincipalId={inspectedBotPrincipalId}
      activeRuns={activeRuns}
      busyRunIds={busyRunIds}
      cancelConflictByRunId={cancelConflictByRunId}
      onCancelRun={onCancelRun}
      onRefreshRuntimeState={onRefreshRuntimeState}
      highlightedEvidenceId={highlightedEvidenceId}
      citedDocument={citedDocument}
      missingEvidenceId={missingEvidenceId}
      citationFocusRequestId={citationFocusRequestId}
      activeTab={inspectorTab}
      onSelectTab={onSelectInspectorTab}
      onSelectEvidence={(evidenceId) => onHighlightEvidence(evidenceId)}
      onJumpToQuestion={(contributionId) => onJumpToTarget("contribution", contributionId)}
      rebriefProps={enhancedRebriefProps}
      searchPinsProps={enhancedSearchPinsProps}
      catalystsProps={catalystsProps}
      thesisJournalProps={thesisJournalProps}
      onClose={effectiveViewport === "mobile" ? undefined : onCollapseInspector}
      closeLabel="Collapse inspector"
    />
  );

  // Focus the persistent menu trigger before the dialog captures its return target.
  const openFromRail = <Args extends string[]>(open: ((...args: Args) => void) | undefined) =>
    open && isMobileDrawerOpen ? (...args: Args) => {
      onCloseDrawer();
      open(...args);
    } : open;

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
      onInspectBotSpec={bots !== undefined || dualModeRail ? onInspectBotSpec : undefined}
      onConfigureBot={openFromRail(onConfigureBot)}
      botLoadoutBadgesByPrincipalId={botLoadoutBadgesByPrincipalId}
      inspectedBotPrincipalId={inspectedBotPrincipalId}
      deskChiefPrincipalId={composerPolicy?.reply_policy.coordinator_principal_id ?? null}
      dualModeTabs={dualModeRail}
      botDissentNotes={botDissentNotes}
      botAvatarByPrincipalId={botAvatarByPrincipalId}
      onOpenCreateRoom={openFromRail(onOpenCreateRoom)}
      onOpenAddBot={openFromRail(onOpenAddBot)}
      onOpenPromoteRoom={openFromRail(onOpenPromoteRoom)}
      onOpenInvite={openFromRail(onOpenInvite)}
      onCollapse={effectiveViewport === "mobile" ? undefined : onCollapseRail}
      collapseLabel="Collapse rooms and bots"
    />
  );

  const showDesktopRail = effectiveViewport !== "mobile" && !railCollapsed;
  const showRailPeek = effectiveViewport !== "mobile" && railCollapsed;
  const showDesktopInspector = effectiveViewport !== "mobile" && !inspectorCollapsed;
  const showInspectorPeek = !sharedRole && effectiveViewport !== "mobile" && inspectorCollapsed;
  const peekBotCount = members.filter(
    (member) => member.kind === "bot" && member.status !== "removed",
  ).length;
  const railPeekSummaryParts: string[] = [];
  if (rooms.length > 0) railPeekSummaryParts.push(`${rooms.length} ${rooms.length === 1 ? "room" : "rooms"}`);
  if (peekBotCount > 0) railPeekSummaryParts.push(`${peekBotCount} ${peekBotCount === 1 ? "bot" : "bots"}`);
  const railPeekSummary = railPeekSummaryParts.join(", ");
  const peekSummaryParts: string[] = [];
  if (peekBotCount > 0) peekSummaryParts.push(`${peekBotCount} ${peekBotCount === 1 ? "bot" : "bots"}`);
  if (evidence.length > 0) peekSummaryParts.push(`${evidence.length} ${evidence.length === 1 ? "source" : "sources"}`);
  const peekSummary = peekSummaryParts.join(", ");
  const desktopGridBase = showInspectorPeek
    ? "tq-rooms-grid tq-rooms-grid--inspector-collapsed tq-rooms-grid--inspector-peek"
    : inspectorCollapsed
      ? "tq-rooms-grid tq-rooms-grid--inspector-collapsed"
      : "tq-rooms-grid";
  const gridClassName =
    effectiveViewport === "mobile"
      ? "tq-rooms-grid tq-rooms-grid--mobile"
      : showRailPeek
        ? `${desktopGridBase} tq-rooms-grid--rail-collapsed`
        : desktopGridBase;

  return (
    <div
      ref={onShellElement}
      className="tq-rooms-shell"
      data-testid="rooms-workspace-layout"
      data-viewport-mode={effectiveViewport}
      data-room-profile={activeRoomProfile}
      data-rail-collapsed={showRailPeek ? "true" : "false"}
      data-inspector-collapsed={effectiveViewport !== "mobile" && inspectorCollapsed ? "true" : "false"}
    >
      <div
        className="tq-skip-links"
        aria-hidden={isMobileDrawerOpen || undefined}
      >
        <a className="tq-skip-link" href={`#${mainLandmarkId}`} onClick={onSkipToMain}>
          Skip to conversation
        </a>
        {showDesktopRail ? (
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

      <header
        className="tq-rooms-masthead"
        aria-hidden={isMobileDrawerOpen || undefined}
      >
        <div className="tq-rooms-masthead-left">
          {effectiveViewport === "mobile" ? (
            <button
              ref={(node) => {
                onMobileMenuTriggerElement(node);
                privacyTrigger?.buttonRef(node);
              }}
              type="button"
              className={`tq-rooms-mast-button tq-mobile-menu-btn${mobileMenuOpen ? " is-open" : ""}`}
              data-testid="mobile-menu-button"
              aria-label={
                privacyTrigger && privacyTrigger.pendingCount > 0
                  ? `Open navigation menu (${privacyTrigger.pendingCount} pending privacy ${privacyTrigger.pendingCount === 1 ? "item" : "items"})`
                  : "Open navigation menu"
              }
              aria-expanded={mobileMenuOpen}
              aria-controls={mobileMenuOpen ? `${baseId}-mobile-nav-menu` : undefined}
              onClick={onToggleMobileMenu}
            >
              <MenuIcon size={17} />
              {privacyTrigger && privacyTrigger.pendingCount > 0 ? (
                <span
                  className="tq-mobile-menu-dot"
                  data-testid="mobile-menu-pending-badge"
                  aria-hidden="true"
                >
                  {privacyTrigger.pendingCount}
                </span>
              ) : null}
            </button>
          ) : null}
          <TerminalMark className="tq-mark" />
          <h1 className="tq-rooms-wordmark">{productName}</h1>
        </div>
          <div className="tq-rooms-main-header">
            <div className="tq-rooms-main-title-block">
              <h2 className="tq-rooms-main-title">
                {filteredMember ? (
                  <button type="button" className="tq-room-filter-clear"
                    onClick={() => onSelectPrincipal(null)}>
                    {activeRoomTitle}
                    <span>{filteredMember.display_name} · Show all messages</span>
                  </button>
                ) : effectiveViewport === "mobile" ? (
                  <button
                    type="button"
                    className="tq-mobile-room-switcher"
                    data-testid="mobile-room-switcher"
                    aria-haspopup="dialog"
                    aria-expanded={openMobileDrawer === "rooms"}
                    aria-label={`${activeRoomTitle} — switch rooms and view participants`}
                    onClick={onOpenRoomsDrawer}
                  >
                    <span className="tq-mobile-room-switcher-label">{activeRoomTitle}</span>
                    <ChevronIcon size={13} direction="down" />
                  </button>
                ) : activeRoomTitle}
              </h2>
              <div className="tq-rooms-main-meta" hidden={Boolean(filteredMember)}>
                <span>
                  {sharedRole ? (sharedRole === "viewer" ? "Read only" : "Member") :
                    <>{activeRoomKind === "temporary" ? "Temporary room" : "Persistent room"} · {activeRoomStatus}</>}
                </span>
              </div>
            </div>
            <div className="tq-rooms-main-actions">
              {activeRoomId && onOpenCompiledBrief && (
                <button
                  ref={onCompiledBriefTriggerElement}
                  type="button"
                  className="tq-button"
                  data-testid="open-compiled-brief-button"
                  onClick={onOpenCompiledBrief}
                >
                  {effectiveViewport === "mobile"
                    ? "Briefs"
                    : sharedRole === "viewer"
                      ? "View briefs"
                      : "Compile brief"}
                </button>
              )}
              {!sharedRole && (
                <PortfolioCapsButton
                  compact={effectiveViewport === "mobile"}
                  roomId={activeRoomId}
                  roomTitle={activeRoomTitle}
                  mode={activeRoomMode}
                />
              )}
              {!sharedRole && activeRoomMode === "live" && (
                <MarketChartButton
                  compact={effectiveViewport === "mobile"}
                  externalRequest={chartRequest}
                  roomId={activeRoomId}
                  isOwner={!sharedRole}
                />
              )}
              {primaryHeaderPin ? (
                <button
                  type="button"
                  className="tq-button"
                  style={PIN_PILL_STYLE}
                  data-testid="pinned-jump-pill"
                  data-pin-target-kind={primaryHeaderPin.targetKind}
                  data-pin-target-id={primaryHeaderPin.targetId}
                  onClick={() =>
                    onJumpToPin(primaryHeaderPin.targetKind, primaryHeaderPin.targetId)
                  }
                >
                  {primaryHeaderPin.label}
                </button>
              ) : null}
              {activeRoomId && onAdvanceReadState && hasAnyUnread ? (
                <button
                  type="button"
                  className="tq-button"
                  disabled={markingRead}
                  aria-busy={markingRead || undefined}
                  onClick={() => onMarkAllRead(activeRoomId, highestVisibleSeq)}
                >
                  {markingRead ? "Marking read…" : "Mark all read"}
                </button>
              ) : null}
              {onOpenAddBot && effectiveViewport === "mobile" ? (
                <button
                  type="button"
                  className="tq-bots-cta-btn"
                  data-testid="header-add-bot-button"
                  aria-label="Bots: add or manage"
                  title="Add or create a bot"
                  onClick={onOpenAddBot}
                >
                  <BotIcon size={16} />
                  <span>Bots</span>
                </button>
              ) : null}
              {rebriefProps ? (
                <button
                  type="button"
                  className="tq-icon-btn"
                  aria-label="Re-briefs"
                  title="Re-briefs"
                  data-tooltip="Re-briefs"
                  onClick={() => onOpenInspectorToTab("rebrief")}
                >
                  <RebriefIcon size={14} />
                </button>
              ) : null}
              {enhancedSearchPinsProps ? (
                <button
                  type="button"
                  className="tq-icon-btn"
                  aria-label="Search & Pins"
                  title="Search & Pins"
                  data-tooltip="Search & Pins"
                  onClick={() => onOpenInspectorToTab("search")}
                >
                  <SearchPinIcon size={14} />
                </button>
              ) : null}
            </div>
          </div>

        <div className="tq-rooms-masthead-right">
          <span className="nightwire-badge">
            {activeRoomMode === "synthetic" ? "Synthetic demo" : "Live"}
          </span>
          {effectiveViewport !== "mobile" && privacyTrigger ? (
            <button
              ref={privacyTrigger.buttonRef}
              type="button"
              className="tq-rooms-mast-privacy"
              data-testid="masthead-privacy-button"
              aria-haspopup="dialog"
              aria-expanded={privacyTrigger.open}
              aria-controls={privacyTrigger.open ? privacyTrigger.controlsId : undefined}
              onClick={privacyTrigger.onToggle}
            >
              <ShieldIcon size={16} /> Privacy
              <span
                className={`tq-rooms-mast-privacy-count${privacyTrigger.pendingCount === 0 ? " is-zero" : ""}`}
                data-testid="masthead-privacy-count"
                aria-label={
                  privacyTrigger.pendingCount === 1
                    ? "1 pending item"
                    : `${privacyTrigger.pendingCount} pending items`
                }
              >
                {privacyTrigger.pendingCount}
              </span>
            </button>
          ) : null}

          <AccountButton roomId={activeRoomId} />
        </div>
      </header>

      {effectiveViewport === "mobile" && mobileMenuOpen ? (
        <div className="tq-mobile-nav-backdrop">
          <button
            type="button"
            className="tq-backdrop-dismiss"
            aria-label="Close mobile navigation menu"
            data-testid="mobile-nav-backdrop"
            tabIndex={-1}
            onClick={onCloseMobileMenu}
          />
          <nav
            id={`${baseId}-mobile-nav-menu`}
            className="tq-mobile-nav-menu"
            aria-label="Mobile workspace navigation"
            data-testid="mobile-nav-menu"
            onBlur={(event) => {
              if (
                event.relatedTarget &&
                !event.currentTarget.contains(event.relatedTarget) &&
                event.relatedTarget.getAttribute("data-testid") !== "mobile-menu-button"
              ) {
                onCloseMobileMenu();
              }
            }}
          >
            <button
              autoFocus
              ref={onRoomsTriggerElement}
              type="button"
              className="tq-mobile-nav-item"
              aria-expanded={openMobileDrawer === "rooms"}
              aria-haspopup="dialog"
              onClick={() => {
                onCloseMobileMenu();
                onOpenRoomsDrawer();
              }}
            >
              <span>Rooms</span>
              <span className="tq-mobile-nav-meta">
                {rooms.length} {rooms.length === 1 ? "room" : "rooms"}
              </span>
            </button>
            {!sharedRole && <button
              ref={onInspectorTriggerElement}
              type="button"
              className="tq-mobile-nav-item"
              aria-expanded={openMobileDrawer === "inspector"}
              aria-haspopup="dialog"
              onClick={() => {
                onCloseMobileMenu();
                onOpenInspectorDrawer();
              }}
            >
              <span>Inspector</span>
              <span className="tq-mobile-nav-meta">Details and sources</span>
            </button>}
            {privacyTrigger ? (
              <button
                type="button"
                className="tq-mobile-nav-item"
                data-testid="masthead-privacy-button"
                aria-haspopup="dialog"
                aria-expanded={privacyTrigger.open}
                aria-controls={privacyTrigger.open ? privacyTrigger.controlsId : undefined}
                onClick={() => {
                  onCloseMobileMenu();
                  privacyTrigger.onToggle();
                }}
              >
                <span style={{ display: "inline-flex", alignItems: "center", gap: "8px" }}>
                  <ShieldIcon size={14} />
                  <span>Privacy</span>
                </span>
                <span
                  className={`tq-rooms-mast-privacy-count${privacyTrigger.pendingCount === 0 ? " is-zero" : ""}`}
                  data-testid="masthead-privacy-count"
                  aria-label={
                    privacyTrigger.pendingCount === 1
                      ? "1 pending item"
                      : `${privacyTrigger.pendingCount} pending items`
                  }
                >
                  {privacyTrigger.pendingCount}
                </span>
              </button>
            ) : null}
          </nav>
        </div>
      ) : null}

      <div
        className={gridClassName}
        aria-hidden={isMobileDrawerOpen || undefined}
      >
        {showDesktopRail ? (
          <div id={railLandmarkId} className="tq-rooms-rail-pane">
            {railNode}
          </div>
        ) : showRailPeek ? (
          <button
            type="button"
            className="tq-rail-peek-tab"
            data-testid="rooms-rail-peek-tab"
            ref={onRoomsTriggerElement}
            title={railPeekSummary ? `Show rooms and bots (${railPeekSummary})` : "Show rooms and bots"}
            aria-expanded={false}
            onClick={onToggleRail}
          >
            <PanelLeftIcon size={15} />
            <span className="nw-sr-only">Show</span>{" "}
            <span className="tq-rail-peek-label">rooms</span>
            {rooms.length > 0 ? (
              <span className="tq-rail-peek-count" aria-hidden="true">
                {rooms.length}
              </span>
            ) : null}
          </button>
        ) : null}

        <main
          id={mainLandmarkId}
          ref={onMainElement}
          tabIndex={-1}
          className="tq-rooms-main"
          aria-label={`${activeRoomTitle} conversation`}
        >
          <MarketTickerRibbon
            roomId={activeRoomId}
            mode={activeRoomMode}
            canOpenChart={!sharedRole && activeRoomMode === "live"}
            onSelectSymbol={onSelectTickerSymbol}
          />
          {readStateError ? (
            <div className="tq-error-alert" role="alert" data-testid="read-state-error">
              {readStateError}
            </div>
          ) : null}

          <div
            ref={onWireScrollElement}
            className="tq-rooms-wire-scroll"
            data-testid="rooms-wire-scroll"
            onScroll={onWireScroll}
          >
            <div className="tq-room-context">
              <span data-testid="room-profile-badge">
                <LockIcon />
                {activeRoomProfile === "night_wire" ? "Night Wire" : sharedRole || members.some((member) =>
                  member.kind === "human" && member.status === "active" && member.room_role !== "owner") ?
                  "Shared room" : activeRoomKind === "temporary" ? "Temporary room" : "Private room"}
              </span>
              <span>·</span>
              {effectiveViewport === "mobile" ? (
                <button
                  type="button"
                  className="tq-mobile-participants-btn"
                  data-testid="mobile-participants-button"
                  aria-haspopup="dialog"
                  aria-expanded={openMobileDrawer === "rooms"}
                  onClick={onOpenRoomsDrawer}
                >
                  {participantCount} {participantCount === 1 ? "participant" : "participants"}
                </button>
              ) : (
                <span>{participantCount} {participantCount === 1 ? "participant" : "participants"}</span>
              )}
              {(sharedHistoryStart ?? historyVisibleFromSeq) > 0 && <span data-history-boundary-notice="true">
                {sharedRole ? "Earlier history is restricted" : `History starts at #${historyVisibleFromSeq}`}
              </span>}
              {readingPosition?.contributionId && (
                <span data-reading-anchor={readingPosition.contributionId} title={readingPosition.contributionId}>Reading position saved</span>
              )}
              <span data-stream-status={streamStatus} className={streamStatus === "open" || streamStatus === "idle" ? "nw-sr-only" : "tq-room-status"}>
                {sharedRole ? "Checking for new messages periodically" : streamStatusWords(streamStatus)}
              </span>
            </div>
            <InspectorAlertsBanner
              ledger={ledger}
              missingVoices={allMissingVoices}
              inspectorCollapsed={effectiveViewport === "mobile" || inspectorCollapsed}
              onInspectConflicts={() => onOpenInspectorToTab("overview")}
              onInspectMissingVoices={() => onOpenInspectorToTab("overview")}
              onSelectEvidence={(evidenceId) => onSelectEvidenceFromWire(evidenceId)}
            />

            {briefing && !hasInlineBriefContribution ? (
              <section
                className="tq-synthesis-card"
                aria-label="Current room synthesis"
                data-testid="workspace-synthesis-lede"
                data-briefing-artifact-id={briefing.artifact_id}
                data-highlighted={highlightedArtifactId === briefing.artifact_id ? "true" : "false"}
                tabIndex={-1}
              >
                <div className="tq-synthesis-slug">
                  <span>
                    Brief · v{briefing.version}
                    {briefing.mandate_version ? ` · Mandate v${briefing.mandate_version}` : ""}
                  </span>
                  <button
                    type="button"
                    className="tq-button"
                    onClick={() => onOpenInspectorToTab("overview")}
                  >
                    Inspect brief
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
                              <span className="tq-dissent-badge">Dissent</span>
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
              key={activeRoomId ?? "no-room"}
              contributions={contributions}
              turns={turns}
              parentSummariesById={parentSummariesById}
              participantsById={participantsById}
              botAvatarByPrincipalId={botAvatarByPrincipalId}
              briefingsById={mergedBriefingsById}
              verdictsByArtifactId={verdictsByArtifactId}
              defaultVerdict={verdict}
              approvalsById={approvalsById}
              disclosuresById={disclosuresById}
              toolReceiptsById={toolReceiptsById}
              roomTitle={activeRoomTitle}
              highlightedContributionId={highlightedContributionId}
              highlightedArtifactId={highlightedArtifactId}
              focusRequest={contributionFocusRequest}
              historyVisibleFromSeq={historyVisibleFromSeq}
              filterPrincipalIds={selectedPrincipalId ? [selectedPrincipalId] : []}
              onReply={sharedRole === "viewer" ? undefined : onReply}
              onSelectEvidence={onSelectEvidenceFromWire}
              onStopBranch={onStopBranch}
              onCancelTurn={onCancelTurn}
              onDecideApproval={onDecideApproval}
              onRefreshApproval={onRefreshApproval}
              onDecideDisclosure={onDecideDisclosure}
              onRefreshDisclosure={onRefreshDisclosure}
              onInspectBriefing={(artifactId) => onJumpToTarget("artifact", artifactId)}
            />
          </div>

          {showNewReplyPill ? (
            <div style={NEW_REPLY_PILL_WRAP_STYLE}>
              <button
                type="button"
                data-testid="new-reply-jump-pill"
                aria-label="New reply, jump to latest"
                style={NEW_REPLY_PILL_BUTTON_STYLE}
                onClick={onJumpToLatestReply}
              >
                ↓ New reply
              </button>
            </div>
          ) : null}

          {sharedRole === "viewer" && <p className="account-readonly" role="status">Read only · You can follow this conversation.</p>}
          {activeRoomId && composerPolicy ? (
            <div className="tq-rooms-composer-dock">
              <RoomComposer
                roomId={activeRoomId}
                roomTitle={activeRoomTitle}
                roomKind={activeRoomKind}
                policy={composerPolicy}
                members={resolvedComposerMembers}
                botAvatarByPrincipalId={botAvatarByPrincipalId}
                starters={composerStarters}
                value={draftValue}
                onValueChange={
                  onDraftChange ? (nextBody) => onDraftChange(activeRoomId, nextBody) : undefined
                }
                parentContributionId={replyParent?.contribution_id ?? null}
                parentSummary={replyParentSummary}
                onClearParent={onClearReplyParent}
                activeDisplayFilterPrincipalIds={selectedPrincipalId ? [selectedPrincipalId] : []}
                canManageDeskChief={Boolean(onUpdateReplyPolicy) && sharedRole === undefined}
                onUpdateReplyPolicy={onUpdateReplyPolicy}
                baseUrl={composerBaseUrl}
                transport={composerTransport}
                canAttachDocuments={sharedRole !== "viewer"}
                onMessageSent={onMessageSent}
              />
            </div>
          ) : null}
        </main>

        {showDesktopInspector ? (
          <div id={inspectorLandmarkId} className="tq-rooms-inspector-pane">
            {inspectorNode}
          </div>
        ) : showInspectorPeek ? (
          <button
            type="button"
            className="tq-inspector-peek-tab"
            data-testid="inspector-peek-tab"
            ref={onInspectorTriggerElement}
            title={peekSummary ? `Show inspector (${peekSummary})` : "Show inspector"}
            aria-expanded={false}
            onClick={onToggleInspector}
          >
            <PanelRightIcon size={15} />
            <span className="nw-sr-only">Show</span>{" "}
            <span className="tq-inspector-peek-label">inspector</span>
            {evidence.length + peekBotCount > 0 ? (
              <span className="tq-inspector-peek-count" aria-hidden="true">
                {evidence.length + peekBotCount}
              </span>
            ) : null}
          </button>
        ) : null}
      </div>

      {isMobileDrawerOpen ? (
        <div
          className={`tq-drawer-backdrop ${
            openMobileDrawer === "rooms"
              ? "tq-drawer-backdrop--left"
              : "tq-drawer-backdrop--right"
          }`}
        >
          <button
            type="button"
            className="tq-backdrop-dismiss"
            aria-label={openMobileDrawer === "rooms" ? "Close rooms drawer" : "Close inspector drawer"}
            data-testid={`mobile-drawer-backdrop-${openMobileDrawer}`}
            tabIndex={-1}
            onClick={onCloseDrawer}
          />
          <div
            ref={onDrawerContainerElement}
            id={`${baseId}-drawer-${openMobileDrawer}`}
            className="tq-drawer"
            role="dialog"
            aria-modal="true"
            aria-label={openMobileDrawer === "rooms" ? "Rooms and roster" : "Contextual inspector"}
            data-testid={`mobile-drawer-${openMobileDrawer}`}
            onKeyDown={onDrawerKeyDown}
          >
            <div className="tq-drawer-header">
              <h2 className="tq-drawer-title">{activeRoomTitle}</h2>
              <button
                ref={onDrawerCloseElement}
                type="button"
                className="tq-icon-btn"
                aria-label="Close drawer"
                title="Close drawer"
                onClick={onCloseDrawer}
              >
                <CloseIcon size={18} />
              </button>
            </div>
            <div className="tq-drawer-body">
              {openMobileDrawer === "rooms" ? railNode : inspectorNode}
            </div>
          </div>
        </div>
      ) : null}

      {compiledBriefOpen && compiledBriefProps ? (
        <div className="tq-compiled-brief-backdrop">
          <button
            type="button"
            className="tq-backdrop-dismiss tq-print-hidden"
            aria-label="Close compiled briefs"
            tabIndex={-1}
            onClick={onCloseCompiledBrief}
          />
          <div
            ref={onCompiledBriefDialogElement}
            className="tq-compiled-brief-dialog-host"
            role="dialog"
            aria-modal="true"
            aria-label="Compiled investment briefs"
            data-testid="compiled-brief-dialog"
            tabIndex={-1}
            onKeyDown={onCompiledBriefDialogKeyDown}
          >
            <CompiledBriefView
              {...compiledBriefProps}
              onClose={onCloseCompiledBrief ?? compiledBriefProps.onClose}
            />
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
  const [railCollapsed, setRailCollapsed] = useState(false);
  const [inspectorCollapsed, setInspectorCollapsed] = useState<boolean>(
    () =>
      !!props.sharedRole ||
      (props.viewportMode ?? detectViewportMode()) === "intermediate" ||
      props.activeRoomProfile !== "night_wire",
  );
  const [openMobileDrawer, setOpenMobileDrawer] = useState<"rooms" | "inspector" | null>(null);
  const [mobileMenuOpen, setMobileMenuOpen] = useState(false);
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>("overview");
  const [highlightedEvidenceId, setHighlightedEvidenceId] = useState<string | null>(null);
  const citationJump = useCitationJump({ roomId: props.activeRoomId });
  const catalysts = useCatalysts({
    roomId: props.activeRoomId,
    enabled: false,
  });
  const thesisJournal = useThesisJournal({
    roomId: props.activeRoomId,
    enabled: false,
    canMutate: props.sharedRole !== "viewer",
  });
  const [compiledBriefOpenState, setCompiledBriefOpenState] = useState(false);
  const handleOpenCompiledBrief = () => {
    if (props.onOpenCompiledBrief) {
      props.onOpenCompiledBrief();
    } else {
      setCompiledBriefOpenState(true);
    }
  };
  const handleCloseCompiledBrief = () => {
    if (props.onCloseCompiledBrief) {
      props.onCloseCompiledBrief();
    } else {
      setCompiledBriefOpenState(false);
    }
  };
  const compiledBrief = useCompiledBrief({
    roomId: props.activeRoomId,
    canCompile: props.sharedRole !== "viewer",
    enabled: false,
  });
  // Synchronize catalyst and thesis journal fetching from the single source of truth for inspector visibility and active tab.
  useEffect(() => {
    const mode = props.viewportMode ?? detectedViewport;
    const inspectorVisible =
      mode === "mobile"
        ? openMobileDrawer === "inspector"
        : !props.sharedRole && !inspectorCollapsed;
    catalysts.setActive(
      props.catalystsProps === undefined && inspectorVisible && inspectorTab === "catalysts",
    );
    thesisJournal.setActive(
      props.thesisJournalProps === undefined &&
        inspectorVisible &&
        (inspectorTab === "overview" || inspectorTab === "theses"),
    );
  });
  const [highlightedContributionId, setHighlightedContributionId] = useState<string | null>(null);
  const [highlightedArtifactId, setHighlightedArtifactId] = useState<string | null>(null);
  const [contributionFocusRequest, setContributionFocusRequest] = useState<{
    readonly contributionId: string;
    readonly requestId: number;
  } | null>(null);
  const [showNewReplyPill, setShowNewReplyPill] = useState<boolean>(false);
  const [focusedArtifactRequest, setFocusedArtifactRequest] =
    useState<RebriefArtifactFocusRequest | null>(null);
  const [pendingRebriefKeyByScope, setPendingRebriefKeyByScope] = useState<
    Readonly<Record<string, RebriefPendingRetryKey | null>>
  >({});
  const [successfulSearchQueryByScope, setSuccessfulSearchQueryByScope] = useState<
    Readonly<Record<string, SearchPanelQuery | null>>
  >({});
  const [selectedPrincipalId, setSelectedPrincipalId] = useState<string | null>(null);
  const [inspectedBotPrincipalId, setInspectedBotPrincipalId] = useState<string | null>(null);
  const [selectedMessage, setSelectedMessage] = useState<InspectorSelectedMessage | null>(null);
  const [replyParent, setReplyParent] = useState<ThreadContribution | null>(null);
  const sentReplyId = useRef<string | null>(null);
  const [batchedLiveText, setBatchedLiveText] = useState<string>("");
  const [markingRead, setMarkingRead] = useState(false);
  const [chartRequest, setChartRequest] = useState<MarketChartExternalRequest | null>(null);
  const chartRequestNonceRef = useRef(0);
  const handleSelectTickerSymbol = (symbol: string) => {
    chartRequestNonceRef.current += 1;
    setChartRequest({ symbol, nonce: chartRequestNonceRef.current });
  };
  const [readStateError, setReadStateError] = useState<string | null>(null);

  const shellRef = useRef<HTMLElement | null>(null);
  const mainRef = useRef<HTMLElement | null>(null);
  const wireScrollRef = useRef<HTMLElement | null>(null);
  const roomsTriggerRef = useRef<HTMLButtonElement | null>(null);
  const inspectorTriggerRef = useRef<HTMLButtonElement | null>(null);
  const mobileMenuTriggerRef = useRef<HTMLButtonElement | null>(null);
  const mobileMenuOpenRef = useRef<boolean>(false);
  const drawerContainerRef = useRef<HTMLElement | null>(null);
  const drawerCloseRef = useRef<HTMLButtonElement | null>(null);
  const drawerRestoreFocusRef = useRef<HTMLButtonElement | null>(null);
  const drawerNeedsInitialFocusRef = useRef(false);
  const compiledBriefTriggerRef = useRef<HTMLButtonElement | null>(null);
  const compiledBriefDialogRef = useRef<HTMLElement | null>(null);
  const wasCompiledBriefOpenRef = useRef(false);
  const prevViewportRef = useRef<WorkspaceViewportMode>(props.viewportMode ?? detectViewportMode());
  const prevRoomIdRef = useRef<string | null>(props.activeRoomId);
  const prevRoomProfileRef = useRef<RoomsWorkspaceLayoutProps["activeRoomProfile"]>(
    props.activeRoomProfile,
  );
  const prevPrincipalIdRef = useRef<string | null>(props.searchPinsProps?.currentPrincipalId ?? null);
  const artifactFocusSeqRef = useRef(0);
  const contributionFocusSeqRef = useRef(0);
  const searchEpochSeqRef = useRef(0);
  const searchGenByScopeRef = useRef<Record<string, number>>({});
  const readOpEpochRef = useRef(0);
  const localReadingPositionsRef = useRef<
    Record<string, { readonly contributionId: string | null; readonly scrollTop: number }>
  >({});

  // D004 conditional auto-scroll state
  const isNearBottomRef = useRef<boolean>(true);
  const lastScrollTopRef = useRef<number>(0);
  const lastScrollHeightRef = useRef<number>(0);
  const hasObservedScrollRef = useRef<boolean>(false);
  const programmaticScrollTargetRef = useRef<number | null>(null);
  const programmaticPrevTopRef = useRef<number>(0);
  const knownVisibleIdsRef = useRef<Set<string> | null>(null);
  const knownIdsRoomIdRef = useRef<string | null>(props.activeRoomId);

  const seenAnnouncementIdsRef = useRef<Set<string>>(new Set());
  const lastProcessedAnnouncementIdRef = useRef<string | null>(null);
  const pendingAnnouncementsRef = useRef<string[]>([]);
  const batchTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const activeBatchDelayRef = useRef<number | null>(null);

  const handleShellElement = (element: HTMLElement | null) => {
    shellRef.current = element;
  };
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
  const handleMobileMenuTriggerElement = (element: HTMLButtonElement | null) => {
    mobileMenuTriggerRef.current = element;
  };
  const handleDrawerContainerElement = (element: HTMLElement | null) => {
    drawerContainerRef.current = element;
  };
  // Focus Close drawer strictly once on drawer open, NEVER on subsequent renders (F03).
  const handleDrawerCloseElement = (element: HTMLButtonElement | null) => {
    drawerCloseRef.current = element;
    if (element && drawerNeedsInitialFocusRef.current) {
      drawerNeedsInitialFocusRef.current = false;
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
    const applyMode = (next: WorkspaceViewportMode) => {
      setDetectedViewport(next);
      if (prevViewportRef.current !== next) {
        prevViewportRef.current = next;
        // Never replay an already-consumed artifact jump across viewport-driven remounts (F38).
        setFocusedArtifactRequest(null);
        if (next === "intermediate") {
          setInspectorCollapsed(true);
          setOpenMobileDrawer(null);
          mobileMenuOpenRef.current = false;
          setMobileMenuOpen(false);
        } else if (next === "desktop") {
          setInspectorCollapsed(!!props.sharedRole || props.activeRoomProfile !== "night_wire");
          setOpenMobileDrawer(null);
          mobileMenuOpenRef.current = false;
          setMobileMenuOpen(false);
        }
      }
    };
    const update = () => {
      const containerWidth = shellRef.current?.clientWidth ?? 0;
      const fromContainer: WorkspaceViewportMode | null =
        containerWidth > 0
          ? containerWidth <= 768
            ? "mobile"
            : containerWidth <= 1120
              ? "intermediate"
              : "desktop"
          : null;
      applyMode(fromContainer ?? detectViewportMode());
    };
    const mobileQuery = window.matchMedia("(max-width: 768px)");
    const intermediateQuery = window.matchMedia("(max-width: 1120px)");
    mobileQuery.addEventListener("change", update);
    intermediateQuery.addEventListener("change", update);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver === "function" && shellRef.current) {
      observer = new ResizeObserver(update);
      observer.observe(shellRef.current);
    }
    return () => {
      mobileQuery.removeEventListener("change", update);
      intermediateQuery.removeEventListener("change", update);
      observer?.disconnect();
    };
  }, [props.viewportMode, props.sharedRole, props.activeRoomProfile]);

  useEffect(() => {
    if (props.viewportMode === undefined) {
      return;
    }
    const prev = prevViewportRef.current;
    prevViewportRef.current = props.viewportMode;
    if (prev !== props.viewportMode) {
      // Never replay an already-consumed artifact jump across viewport-driven remounts (F38).
      setFocusedArtifactRequest(null);
      if (props.viewportMode === "intermediate") {
        setInspectorCollapsed(true);
        setOpenMobileDrawer(null);
        mobileMenuOpenRef.current = false;
        setMobileMenuOpen(false);
      } else if (props.viewportMode === "desktop") {
        setInspectorCollapsed(!!props.sharedRole || props.activeRoomProfile !== "night_wire");
        setOpenMobileDrawer(null);
        mobileMenuOpenRef.current = false;
        setMobileMenuOpen(false);
      }
    }
  }, [props.viewportMode, props.sharedRole, props.activeRoomProfile]);

  useLayoutEffect(() => {
    if (prevRoomProfileRef.current === props.activeRoomProfile) {
      return;
    }
    prevRoomProfileRef.current = props.activeRoomProfile;
    const currentViewport = props.viewportMode ?? prevViewportRef.current;
    if (currentViewport === "desktop") {
      setInspectorCollapsed(!!props.sharedRole || props.activeRoomProfile !== "night_wire");
    }
  }, [props.activeRoomProfile, props.sharedRole, props.viewportMode]);

  useEffect(() => {
    const liveAnnouncements = props.liveAnnouncements ?? [];
    const batchMs = props.announcementBatchMs ?? 400;
    const { newlyArrived, nextLastId } = extractNewAnnouncements(
      liveAnnouncements,
      seenAnnouncementIdsRef.current,
      lastProcessedAnnouncementIdRef.current,
    );
    lastProcessedAnnouncementIdRef.current = nextLastId;
    if (newlyArrived.length > 0) {
      pendingAnnouncementsRef.current.push(...newlyArrived);
    }

    // Reconcile pending queue & active timer even when only announcementBatchMs changed (F25).
    if (pendingAnnouncementsRef.current.length === 0) {
      return;
    }

    const flush = () => {
      if (batchTimerRef.current !== null) {
        clearTimeout(batchTimerRef.current);
        batchTimerRef.current = null;
      }
      activeBatchDelayRef.current = null;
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

    if (batchTimerRef.current === null || activeBatchDelayRef.current !== batchMs) {
      if (batchTimerRef.current !== null) {
        clearTimeout(batchTimerRef.current);
      }
      activeBatchDelayRef.current = batchMs;
      batchTimerRef.current = setTimeout(flush, batchMs);
    }
  }, [props.announcementBatchMs, props.liveAnnouncements]);

  useEffect(() => {
    return () => {
      if (batchTimerRef.current !== null) {
        clearTimeout(batchTimerRef.current);
        batchTimerRef.current = null;
      }
    };
  }, []);

  // Reset room-scoped inspector/thread state and restore saved reading position on room change (F06).
  useLayoutEffect(() => {
    if (prevRoomIdRef.current === props.activeRoomId) {
      return;
    }
    prevRoomIdRef.current = props.activeRoomId;
    readOpEpochRef.current += 1;
    setInspectorTab("overview");
    setSelectedPrincipalId(null);
    setInspectedBotPrincipalId(null);
    setSelectedMessage(null);
    setReplyParent(null);
    sentReplyId.current = null;
    setHighlightedEvidenceId(null);
    setHighlightedContributionId(null);
    setHighlightedArtifactId(null);
    setContributionFocusRequest(null);
    setShowNewReplyPill(false);
    setFocusedArtifactRequest(null);
    searchGenByScopeRef.current = {};
    setSuccessfulSearchQueryByScope({});
    setMarkingRead(false);
    setReadStateError(null);
    hasObservedScrollRef.current = false;
    programmaticScrollTargetRef.current = null;

    const initialMain = partitionCollapsedThreadContributions(
      props.contributions,
      props.turns ?? [],
      props.historyVisibleFromSeq ?? 0,
    ).mainContributions;
    knownIdsRoomIdRef.current = props.activeRoomId;
    knownVisibleIdsRef.current = new Set(initialMain.map((entry) => entry.contribution_id));

    if (!props.activeRoomId) {
      return;
    }
    const saved =
      props.readingPosition ?? localReadingPositionsRef.current[props.activeRoomId] ?? null;
    if (wireScrollRef.current) {
      if (saved) {
        wireScrollRef.current.scrollTop = saved.scrollTop;
      }
      const distance = Math.max(
        0,
        wireScrollRef.current.scrollHeight -
          wireScrollRef.current.scrollTop -
          wireScrollRef.current.clientHeight,
      );
      isNearBottomRef.current = distance <= NEAR_BOTTOM_AUTO_SCROLL_THRESHOLD_PX;
      lastScrollTopRef.current = wireScrollRef.current.scrollTop;
      lastScrollHeightRef.current = wireScrollRef.current.scrollHeight;
    }
  }, [props.activeRoomId, props.contributions, props.historyVisibleFromSeq, props.readingPosition, props.turns]);

  // D004 + F06: Conditional auto-scroll on newly arrived main-stream replies (<= 120px near bottom)
  // or surface an accessible "↓ New reply" jump pill while preserving scroll position.
  useLayoutEffect(() => {
    const currentMain = partitionCollapsedThreadContributions(
      props.contributions,
      props.turns ?? [],
      props.historyVisibleFromSeq ?? 0,
    ).mainContributions;
    const currentIds = currentMain.map((entry) => entry.contribution_id);

    const el = wireScrollRef.current;

    // A local reply can land far above the newest thread. Reveal that exact
    // contribution once without moving keyboard focus out of the composer.
    if (sentReplyId.current && el) {
      const row = findElementByDataAttr(el, "data-contribution-id", sentReplyId.current);
      if (row) {
        knownVisibleIdsRef.current = new Set(currentIds);
        programmaticScrollTargetRef.current = null;
        row.scrollIntoView?.({ block: "nearest" });
        sentReplyId.current = null;
        setShowNewReplyPill(false);
        return;
      }
    }

    if (knownVisibleIdsRef.current === null || knownIdsRoomIdRef.current !== props.activeRoomId) {
      knownVisibleIdsRef.current = new Set(currentIds);
      knownIdsRoomIdRef.current = props.activeRoomId;
      if (el) {
        lastScrollTopRef.current = el.scrollTop;
        lastScrollHeightRef.current = el.scrollHeight;
        isNearBottomRef.current =
          Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight) <=
          NEAR_BOTTOM_AUTO_SCROLL_THRESHOLD_PX;
      }
      return;
    }

    const previousIds = knownVisibleIdsRef.current;
    let hasNewlyAdded = false;
    for (const id of currentIds) {
      if (!previousIds.has(id)) {
        hasNewlyAdded = true;
        break;
      }
    }
    knownVisibleIdsRef.current = new Set(currentIds);

    if (!hasNewlyAdded) {
      if (el) {
        lastScrollHeightRef.current = el.scrollHeight;
      }
      return;
    }

    if (!el) {
      return;
    }

    let nearBottom: boolean;
    if (programmaticScrollTargetRef.current !== null) {
      nearBottom = true;
    } else if (hasObservedScrollRef.current && el.scrollTop === lastScrollTopRef.current) {
      nearBottom = isNearBottomRef.current;
    } else if (
      !hasObservedScrollRef.current &&
      el.scrollTop === lastScrollTopRef.current &&
      lastScrollHeightRef.current > 0
    ) {
      nearBottom =
        Math.max(0, lastScrollHeightRef.current - el.scrollTop - el.clientHeight) <=
        NEAR_BOTTOM_AUTO_SCROLL_THRESHOLD_PX;
    } else {
      nearBottom =
        Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight) <=
        NEAR_BOTTOM_AUTO_SCROLL_THRESHOLD_PX;
    }

    if (nearBottom) {
      const targetTop = Math.max(0, el.scrollHeight - el.clientHeight);
      programmaticScrollTargetRef.current = targetTop;
      programmaticPrevTopRef.current = el.scrollTop;
      scrollElementToBottom(el, true);
      if (el.scrollTop >= targetTop - 1) {
        programmaticScrollTargetRef.current = null;
      }
      isNearBottomRef.current = true;
      lastScrollTopRef.current = el.scrollTop;
      lastScrollHeightRef.current = el.scrollHeight;
      hasObservedScrollRef.current = true;
      setShowNewReplyPill(false);
    } else {
      lastScrollHeightRef.current = el.scrollHeight;
      setShowNewReplyPill(true);
    }
  }, [props.activeRoomId, props.contributions, props.historyVisibleFromSeq, props.turns]);

  // Invalidate search pagination generations across principal changes (F32, F37).
  useEffect(() => {
    const nextPrincipal = props.searchPinsProps?.currentPrincipalId ?? null;
    if (prevPrincipalIdRef.current !== nextPrincipal) {
      prevPrincipalIdRef.current = nextPrincipal;
      searchGenByScopeRef.current = {};
      setSuccessfulSearchQueryByScope({});
    }
  }, [props.searchPinsProps?.currentPrincipalId]);

  useEffect(() => {
    const handleKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && mobileMenuOpenRef.current) {
        event.preventDefault();
        mobileMenuOpenRef.current = false;
        setMobileMenuOpen(false);
        mobileMenuTriggerRef.current?.focus();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);

  const handleToggleMobileMenu = () => {
    setMobileMenuOpen((prev) => {
      const next = !prev;
      mobileMenuOpenRef.current = next;
      return next;
    });
  };

  const handleCloseMobileMenu = () => {
    mobileMenuOpenRef.current = false;
    setMobileMenuOpen(false);
  };

  const handleCloseDrawer = () => {
    const restoreButton = drawerRestoreFocusRef.current ?? mobileMenuTriggerRef.current;
    drawerRestoreFocusRef.current = null;
    drawerNeedsInitialFocusRef.current = false;
    if (openMobileDrawer === "inspector") {
      setFocusedArtifactRequest(null);
    }
    setOpenMobileDrawer(null);
    restoreButton?.focus();
  };

  const handleOpenRoomsDrawer = () => {
    mobileMenuOpenRef.current = false;
    setMobileMenuOpen(false);
    drawerRestoreFocusRef.current = mobileMenuTriggerRef.current ?? roomsTriggerRef.current;
    drawerNeedsInitialFocusRef.current = true;
    setOpenMobileDrawer("rooms");
  };

  const handleOpenInspectorDrawer = (tab?: InspectorTab) => {
    mobileMenuOpenRef.current = false;
    setMobileMenuOpen(false);
    if (tab) {
      setInspectorTab(tab);
    }
    if (openMobileDrawer !== "inspector") {
      drawerRestoreFocusRef.current = mobileMenuTriggerRef.current ?? inspectorTriggerRef.current;
      drawerNeedsInitialFocusRef.current = true;
      setOpenMobileDrawer("inspector");
    }
  };

  // Escape dismissal AND strict Tab/Shift+Tab focus containment inside modal drawer (F04).
  const handleDrawerKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      handleCloseDrawer();
      return;
    }
    wrapDialogTab(event, drawerContainerRef.current);
  };

  const handleCompiledBriefTriggerElement = (element: HTMLButtonElement | null) => {
    compiledBriefTriggerRef.current = element;
  };
  const handleCompiledBriefDialogElement = (element: HTMLElement | null) => {
    compiledBriefDialogRef.current = element;
  };
  const handleCompiledBriefDialogKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      handleCloseCompiledBrief();
      return;
    }
    wrapDialogTab(event, compiledBriefDialogRef.current);
  };

  useEffect(() => {
    const isBriefOpen =
      props.compiledBriefOpen !== undefined ? props.compiledBriefOpen : compiledBriefOpenState;
    compiledBrief.setActive(props.compiledBriefProps === undefined && isBriefOpen);
    if (isBriefOpen && !wasCompiledBriefOpenRef.current) {
      const dialog = compiledBriefDialogRef.current;
      if (dialog) {
        const focusable = dialog.querySelector<HTMLElement>(
          'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
        );
        (focusable ?? dialog).focus();
      }
    } else if (!isBriefOpen && wasCompiledBriefOpenRef.current) {
      compiledBriefTriggerRef.current?.focus();
    }
    wasCompiledBriefOpenRef.current = isBriefOpen;
  });

  useEffect(() => {
    setSelectedPrincipalId(current => current && props.members?.some(member =>
      member.principal_id === current && member.status !== "removed") ? current : null);
  }, [props.members]);

  const handleSelectPrincipal = (id: string | null) => {
    setSelectedPrincipalId(id);
    if (openMobileDrawer === "rooms") handleCloseDrawer();
  };

  const handleSelectRoomFromWorkspace = (nextRoomId: string) => {
    setSelectedPrincipalId(null);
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
    if (contributionId) {
      const found = props.contributions.find((c) => c.contribution_id === contributionId);
      if (found) {
        setSelectedMessage(toSelectedInspectorMessage(found));
      }
    }
    const docCite = parseDocumentCitationString(evidenceId);
    if (docCite) {
      setHighlightedEvidenceId(null);
      citationJump.jumpToDocument(docCite.documentId, docCite.pageOrRow, docCite.citationId);
      openInspectorToTab("evidence");
      return;
    }
    const existsInEvidence = props.evidence.some((item) => item.evidence_id === evidenceId);
    if (existsInEvidence) {
      citationJump.focusEvidence();
      setHighlightedEvidenceId(evidenceId);
    } else {
      setHighlightedEvidenceId(null);
      citationJump.markMissingEvidence(evidenceId);
    }
    openInspectorToTab("evidence");
  };

  const handleJumpToTarget = (targetKind: "contribution" | "artifact", targetId: string) => {
    if (targetKind === "contribution") {
      if (openMobileDrawer === "inspector") {
        handleCloseDrawer();
      }
      setHighlightedContributionId(targetId);
      setHighlightedArtifactId(null);
      const element = findElementByDataAttr(mainRef.current, "data-contribution-id", targetId);
      if (element) {
        scrollTargetIntoViewAndFocus(element);
        return;
      }
      // F07: Contribution may be tucked inside a collapsed specialist thread -> ask MessageThreadList to expand & focus.
      contributionFocusSeqRef.current += 1;
      setContributionFocusRequest({
        contributionId: targetId,
        requestId: contributionFocusSeqRef.current,
      });
      return;
    }
    // Resolve artifact target to its matching inspector tab without closing/reopening drawer (F08).
    const resolvedTab = resolveArtifactTargetTab(
      targetId,
      props.briefing ?? null,
      props.verdict ?? null,
      props.ledger ?? null,
      props.book ?? null,
      props.rebriefProps ?? null,
    );
    if (resolvedTab !== null) {
      artifactFocusSeqRef.current += 1;
      setFocusedArtifactRequest({
        artifactId: targetId,
        requestId: artifactFocusSeqRef.current,
      });
      openInspectorToTab(resolvedTab);
    }
  };

  const handleJumpToPin = (targetKind: "contribution" | "artifact", targetId: string) => {
    if (openMobileDrawer === "inspector") {
      handleCloseDrawer();
    }
    if (targetKind === "artifact") {
      const briefEl = findElementByDataAttr(mainRef.current, "data-briefing-artifact-id", targetId);
      if (briefEl) {
        setHighlightedArtifactId(targetId);
        setHighlightedContributionId(null);
        scrollTargetIntoViewAndFocus(briefEl);
        return;
      }
      handleJumpToTarget("artifact", targetId);
      return;
    }
    handleJumpToTarget("contribution", targetId);
  };

  const handleJumpToLatestReply = () => {
    const el = wireScrollRef.current;
    if (el) {
      const targetTop = Math.max(0, el.scrollHeight - el.clientHeight);
      programmaticScrollTargetRef.current = targetTop;
      programmaticPrevTopRef.current = el.scrollTop;
      scrollElementToBottom(el, true);
      if (el.scrollTop >= targetTop - 1) {
        programmaticScrollTargetRef.current = null;
      }
      isNearBottomRef.current = true;
      lastScrollTopRef.current = el.scrollTop;
      lastScrollHeightRef.current = el.scrollHeight;
      hasObservedScrollRef.current = true;
    }
    setShowNewReplyPill(false);
  };

  const handleWireScroll = () => {
    const el = wireScrollRef.current;
    if (!el) {
      return;
    }
    const nextTop = el.scrollTop;
    const distanceFromBottom = Math.max(0, el.scrollHeight - nextTop - el.clientHeight);
    let nearBottom = distanceFromBottom <= NEAR_BOTTOM_AUTO_SCROLL_THRESHOLD_PX;

    if (programmaticScrollTargetRef.current !== null) {
      if (nearBottom || nextTop >= programmaticScrollTargetRef.current - 1) {
        programmaticScrollTargetRef.current = null;
        nearBottom = true;
      } else if (nextTop < programmaticPrevTopRef.current) {
        // User scrolled upward mid-animation -> honor user scroll immediately.
        programmaticScrollTargetRef.current = null;
      } else {
        // Intermediate frame of smooth scroll downward -> keep near-bottom guard active.
        programmaticPrevTopRef.current = nextTop;
        nearBottom = true;
      }
    }

    isNearBottomRef.current = nearBottom;
    lastScrollTopRef.current = nextTop;
    lastScrollHeightRef.current = el.scrollHeight;
    hasObservedScrollRef.current = true;
    if (nearBottom) {
      setShowNewReplyPill(false);
    }
    if (props.activeRoomId) {
      localReadingPositionsRef.current[props.activeRoomId] = {
        contributionId:
          selectedMessage?.contribution_id ?? props.readingPosition?.contributionId ?? null,
        scrollTop: nextTop,
      };
    }
  };

  const handleMarkAllRead = (roomId: string, highestVisibleSeq: number) => {
    if (!props.onAdvanceReadState || markingRead) {
      return;
    }
    const opEpoch = (readOpEpochRef.current += 1);
    setMarkingRead(true);
    setReadStateError(null);
    void (async () => {
      try {
        await props.onAdvanceReadState?.(roomId, highestVisibleSeq, {
          markAllRead: true,
        });
      } catch (error: unknown) {
        if (readOpEpochRef.current === opEpoch) {
          setReadStateError(
            error instanceof Error && error.message.trim()
              ? error.message
              : "Could not update read state. Please retry.",
          );
        }
      } finally {
        if (readOpEpochRef.current === opEpoch) {
          setMarkingRead(false);
        }
      }
    })();
  };

  const handleSkipToMain = () => {
    mainRef.current?.focus();
  };

  const handleToggleRail = () => {
    const expanding = railCollapsed;
    setRailCollapsed((prev) => !prev);
    if (expanding) {
      requestAnimationFrame(() =>
        mainRef.current?.parentElement
          ?.querySelector<HTMLButtonElement>('[data-testid="collapse-rooms-rail-button"]')
          ?.focus(),
      );
    } else {
      requestAnimationFrame(() => roomsTriggerRef.current?.focus());
    }
  };

  const handleCollapseRail = () => {
    setRailCollapsed(true);
    requestAnimationFrame(() => roomsTriggerRef.current?.focus());
  };

  const handleToggleInspector = () => {
    if (!inspectorCollapsed) {
      setFocusedArtifactRequest(null);
    }
    setInspectorCollapsed((prev) => !prev);
    if (inspectorCollapsed) {
      requestAnimationFrame(() => mainRef.current?.parentElement
        ?.querySelector<HTMLButtonElement>('.tq-inspector-tab[aria-selected="true"]')?.focus());
    }
  };

  const handleCollapseInspector = () => {
    setFocusedArtifactRequest(null);
    setInspectorCollapsed(true);
    requestAnimationFrame(() => inspectorTriggerRef.current?.focus());
  };

  const handleMessageSent = (result: ComposerMessageCreated) => {
    const reply = result.contribution;
    if (reply.parent_contribution_id) {
      setReplyParent((current) =>
        current?.contribution_id === reply.parent_contribution_id ? null : current);
      sentReplyId.current = reply.contribution_id;
      setSelectedPrincipalId(null);
    }
    props.onMessageSent?.(result);
  };

  const handleClearReplyParent = () => {
    setReplyParent(null);
  };

  const handleConsumeFocusedArtifactRequest = (requestId: number) => {
    setFocusedArtifactRequest((prev) => (prev?.requestId === requestId ? null : prev));
  };

  const handleUpdatePendingRebriefKey = (
    scopeKey: string,
    entry: RebriefPendingRetryKey | null,
    clearedKey?: string,
  ) => {
    setPendingRebriefKeyByScope((prev) => {
      if (entry === null && clearedKey !== undefined) {
        const existing = prev[scopeKey];
        if (!existing || existing.key !== clearedKey) {
          return prev;
        }
      }
      return { ...prev, [scopeKey]: entry };
    });
  };

  const handleBeginSearchEpoch = (scopeKey: string): number => {
    const nextEpoch = (searchEpochSeqRef.current += 1);
    searchGenByScopeRef.current[scopeKey] = nextEpoch;
    return nextEpoch;
  };

  const handleUpdateSuccessfulSearchQuery = (
    scopeKey: string,
    query: SearchPanelQuery | null,
    epoch?: number,
  ) => {
    if (epoch !== undefined && searchGenByScopeRef.current[scopeKey] !== epoch) {
      return;
    }
    setSuccessfulSearchQueryByScope((prev) => ({ ...prev, [scopeKey]: query }));
  };

  const handleInspectBotSpec = (principalId: string) => {
    setInspectedBotPrincipalId(principalId);
    openInspectorToTab("bot_spec");
  };

  return (
    <RoomsWorkspaceLayoutView
      {...props}
      baseId={baseId}
      detectedViewport={detectedViewport}
      railCollapsed={railCollapsed}
      inspectorCollapsed={!!props.sharedRole || inspectorCollapsed}
      openMobileDrawer={openMobileDrawer}
      mobileMenuOpen={mobileMenuOpen}
      inspectorTab={inspectorTab}
      highlightedEvidenceId={highlightedEvidenceId}
      citedDocument={citationJump.citedDocument}
      missingEvidenceId={citationJump.missingEvidenceId}
      citationFocusRequestId={citationJump.focusRequestId}
      catalystsProps={
        props.catalystsProps !== undefined ? props.catalystsProps : catalysts.panelProps
      }
      thesisJournalProps={
        props.thesisJournalProps !== undefined
          ? props.thesisJournalProps
          : thesisJournal.panelProps
      }
      compiledBriefProps={
        props.compiledBriefProps !== undefined
          ? props.compiledBriefProps
          : compiledBrief.viewProps
      }
      compiledBriefOpen={
        props.compiledBriefOpen !== undefined ? props.compiledBriefOpen : compiledBriefOpenState
      }
      onOpenCompiledBrief={handleOpenCompiledBrief}
      onCloseCompiledBrief={handleCloseCompiledBrief}
      onCompiledBriefTriggerElement={handleCompiledBriefTriggerElement}
      onCompiledBriefDialogElement={handleCompiledBriefDialogElement}
      onCompiledBriefDialogKeyDown={handleCompiledBriefDialogKeyDown}
      highlightedContributionId={highlightedContributionId}
      highlightedArtifactId={highlightedArtifactId}
      contributionFocusRequest={contributionFocusRequest}
      showNewReplyPill={showNewReplyPill}
      focusedArtifactRequest={focusedArtifactRequest}
      pendingRebriefKeyByScope={pendingRebriefKeyByScope}
      successfulSearchQueryByScope={successfulSearchQueryByScope}
      selectedPrincipalId={selectedPrincipalId}
      inspectedBotPrincipalId={inspectedBotPrincipalId}
      selectedMessage={selectedMessage}
      replyParent={replyParent}
      batchedLiveText={batchedLiveText}
      markingRead={markingRead}
      readStateError={readStateError}
      chartRequest={chartRequest}
      onSelectTickerSymbol={handleSelectTickerSymbol}
      onShellElement={handleShellElement}
      onMainElement={handleMainElement}
      onWireScrollElement={handleWireScrollElement}
      onRoomsTriggerElement={handleRoomsTriggerElement}
      onInspectorTriggerElement={handleInspectorTriggerElement}
      onMobileMenuTriggerElement={handleMobileMenuTriggerElement}
      onDrawerContainerElement={handleDrawerContainerElement}
      onDrawerCloseElement={handleDrawerCloseElement}
      onSkipToMain={handleSkipToMain}
      onToggleRail={handleToggleRail}
      onCollapseRail={handleCollapseRail}
      onToggleInspector={handleToggleInspector}
      onCollapseInspector={handleCollapseInspector}
      onToggleMobileMenu={handleToggleMobileMenu}
      onCloseMobileMenu={handleCloseMobileMenu}
      onOpenRoomsDrawer={handleOpenRoomsDrawer}
      onOpenInspectorDrawer={handleOpenInspectorDrawer}
      onCloseDrawer={handleCloseDrawer}
      onDrawerKeyDown={handleDrawerKeyDown}
      onSelectRoomFromWorkspace={handleSelectRoomFromWorkspace}
      onSelectPrincipal={handleSelectPrincipal}
      onInspectBotSpec={handleInspectBotSpec}
      onSelectInspectorTab={setInspectorTab}
      onOpenInspectorToTab={openInspectorToTab}
      onHighlightEvidence={setHighlightedEvidenceId}
      onSelectEvidenceFromWire={handleSelectEvidenceFromWire}
      onJumpToTarget={handleJumpToTarget}
      onJumpToPin={handleJumpToPin}
      onJumpToLatestReply={handleJumpToLatestReply}
      onWireScroll={handleWireScroll}
      onReply={setReplyParent}
      onMessageSent={handleMessageSent}
      onClearReplyParent={handleClearReplyParent}
      onMarkAllRead={handleMarkAllRead}
      onConsumeFocusedArtifactRequest={handleConsumeFocusedArtifactRequest}
      onUpdatePendingRebriefKey={handleUpdatePendingRebriefKey}
      onBeginSearchEpoch={handleBeginSearchEpoch}
      onUpdateSuccessfulSearchQuery={handleUpdateSuccessfulSearchQuery}
    />
  );
}
