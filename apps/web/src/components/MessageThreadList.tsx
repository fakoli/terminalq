import { Fragment, useCallback, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent, KeyboardEventHandler } from "react";

import {
  DisclosureApprovalCard,
  type CardDisclosureDecisionInput,
  type CardDisclosureProposal,
} from "./DisclosureApprovalCard";
import {
  HandoffCard,
  type HandoffCardData,
  type HandoffPrincipalSummary,
} from "./HandoffCard";
import type {
  InspectorBriefingData,
  InspectorToolReceipt,
  InspectorVerdictData,
} from "./RoomInspector";
import {
  ToolApprovalCard,
  type CardApprovalDecisionInput,
  type CardApprovalRequestSummary,
} from "./ToolApprovalCard";
import { TurnActivityBar, type TurnActivityData } from "./TurnActivityBar";

export interface ThreadParentSummary {
  readonly contribution_id: string;
  readonly root_contribution_id: string;
  readonly restricted_by_history_boundary: boolean;
  readonly author?: HandoffPrincipalSummary;
  readonly excerpt?: string | null;
}

export interface ThreadContribution {
  readonly contribution_id: string;
  readonly room_id: string;
  readonly order: number;
  readonly author: HandoffPrincipalSummary;
  readonly kind: "message" | "dispatch" | "synthesis";
  readonly title: string;
  readonly summary: string;
  readonly body: string;
  readonly status: "filing" | "filed" | "superseded";
  readonly stance?: "supports" | "challenges" | "neutral" | null;
  readonly revision: number;
  readonly created_at: string;
  readonly evidence_ids: readonly string[];
  readonly linked_contribution_ids?: readonly string[];
  readonly latency_ms?: number | null;
  readonly latency_display?: string | null;
  readonly dissent?: boolean;
  readonly root_contribution_id?: string | null;
  readonly parent_contribution_id?: string | null;
  readonly parent_summary?: ThreadParentSummary;
  readonly turn_id?: string | null;
  readonly bot_run_id?: string | null;
  readonly handoff?: HandoffCardData;
  readonly pinned_by_me?: boolean;
  readonly pinned_in_room?: boolean;
  /** True when this specialist dispatch tucks inside a Slack-style collapsed turn thread by default. */
  readonly in_collapsed_thread?: boolean;
  /** Linked BriefingArtifact rendered inline as a compact Brief card inside this chat turn. */
  readonly linked_briefing_artifact_id?: string | null;
  readonly linked_approval_ids?: readonly string[];
  readonly linked_disclosure_ids?: readonly string[];
  readonly linked_tool_call_ids?: readonly string[];
}

export interface MessageThreadListProps {
  readonly contributions: readonly ThreadContribution[];
  readonly turns?: readonly TurnActivityData[];
  readonly parentSummariesById?: Readonly<Record<string, ThreadParentSummary>>;
  readonly participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>;
  readonly briefingsById?: Readonly<Record<string, InspectorBriefingData>>;
  readonly verdictsByArtifactId?: Readonly<Record<string, InspectorVerdictData>>;
  readonly defaultVerdict?: InspectorVerdictData | null;
  readonly approvalsById?: Readonly<Record<string, CardApprovalRequestSummary>>;
  readonly disclosuresById?: Readonly<Record<string, CardDisclosureProposal>>;
  readonly toolReceiptsById?: Readonly<Record<string, InspectorToolReceipt>>;
  readonly roomTitle?: string | null;
  readonly highlightedContributionId?: string | null;
  readonly highlightedArtifactId?: string | null;
  readonly historyVisibleFromSeq?: number;
  /** Presentation-only filter by principal ID; never alters execution or addressing. */
  readonly filterPrincipalIds?: readonly string[];
  readonly canCancelTurns?: boolean;
  readonly cancellingTurnId?: string | null;
  readonly cancellingRunIds?: ReadonlySet<string>;
  readonly onReply?: (contribution: ThreadContribution) => void;
  readonly onSelectEvidence?: (evidenceId: string, contributionId: string) => void;
  readonly onStopBranch?: (runId: string, turnId: string) => void;
  readonly onCancelTurn?: (turnId: string) => void;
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
  readonly onInspectBriefing?: (artifactId: string) => void;
}

interface ThreadGroup {
  readonly root: ThreadContribution;
  readonly replies: readonly ThreadContribution[];
}

interface PartitionedThreadStream {
  readonly visibleById: ReadonlyMap<string, ThreadContribution>;
  readonly turnById: ReadonlyMap<string, TurnActivityData>;
  readonly turnsByTriggerId: ReadonlyMap<string, readonly TurnActivityData[]>;
  readonly tuckedByTurnId: ReadonlyMap<string, readonly ThreadContribution[]>;
  readonly tuckedContributionIds: ReadonlySet<string>;
  readonly mainContributions: readonly ThreadContribution[];
}

const DESK_MENTION_RE = /\B@desk\b/i;
const MENTION_SPLIT_RE = /(@[A-Za-z0-9_-]+)/g;

const LIST_CONTAINER_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-lg)",
  color: "var(--nw-bone)",
  fontFamily: "var(--nw-font-ui)",
};

const GROUP_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
};

const HUMAN_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "6px",
  padding: "8px 12px",
  backgroundColor: "var(--nw-rail-bg)",
  border: "1px solid var(--nw-hairline)",
  borderLeft: "2px solid var(--nw-dim-strong)",
  borderRadius: "var(--nw-radius)",
};

const DISPATCH_CARD_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "8px",
  padding: "var(--nw-space-md)",
  backgroundColor: "var(--nw-card-bg)",
  border: "1px solid var(--nw-hairline)",
  borderLeft: "3px solid var(--nw-amber)",
  borderRadius: "var(--nw-radius)",
};

const DISSENT_CARD_STYLE: CSSProperties = {
  ...DISPATCH_CARD_STYLE,
  borderLeft: "3px solid var(--nw-dissent-red)",
  backgroundColor: "var(--nw-dissent-card-tint)",
};

const BRIEF_TURN_CARD_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "10px",
  padding: "var(--nw-space-md)",
  backgroundColor: "var(--nw-card-bg)",
  border: "1px solid var(--nw-hairline-amber)",
  borderLeft: "3px solid var(--nw-amber)",
  borderRadius: "var(--nw-radius)",
};

const HIGHLIGHT_OUTLINE_STYLE: CSSProperties = {
  borderColor: "var(--nw-amber)",
  backgroundColor: "var(--nw-agent-selected-bg)",
};

const REPLY_LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  paddingLeft: "var(--nw-space-lg)",
  borderLeft: "1px solid var(--nw-hairline)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
};

const PARENT_LINK_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  border: "none",
  padding: 0,
  color: "var(--nw-amber)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textDecoration: "underline",
  cursor: "pointer",
  textAlign: "left",
};

const RESTRICTED_PARENT_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  color: "var(--nw-dim)",
  fontStyle: "italic",
};

const ACTION_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  color: "var(--nw-amber)",
  border: "1px solid var(--nw-hairline-amber)",
  borderRadius: "var(--nw-radius)",
  padding: "2px 8px",
  minHeight: "26px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
  opacity: 1,
};

const SIGIL_STYLE: CSSProperties = {
  width: "24px",
  height: "24px",
  flexShrink: 0,
  display: "inline-flex",
  alignItems: "center",
  justifyContent: "center",
  backgroundColor: "var(--nw-mark-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  fontWeight: 600,
  lineHeight: 1,
};

const RECEIPT_BUTTON_STYLE: CSSProperties = {
  width: "100%",
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "8px",
  padding: "6px 8px",
  backgroundColor: "var(--nw-rail-bg)",
  color: "var(--nw-bone-2)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  cursor: "pointer",
  textAlign: "left",
};

const RECEIPT_DL_STYLE: CSSProperties = {
  margin: 0,
  padding: "8px",
  backgroundColor: "var(--nw-panel-bg)",
  borderLeft: "1px solid var(--nw-hairline)",
  borderRight: "1px solid var(--nw-hairline)",
  borderBottom: "1px solid var(--nw-hairline)",
  display: "grid",
  gridTemplateColumns: "auto minmax(0, 1fr)",
  gap: "4px 12px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
};

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function formatUtcTimestamp(iso: string): string {
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) {
    return "— UTC";
  }
  const date = new Date(parsed);
  return `${pad2(date.getUTCHours())}:${pad2(date.getUTCMinutes())} UTC`;
}

function compareFilingOrder(a: ThreadContribution, b: ThreadContribution): number {
  if (a.order !== b.order) {
    return a.order - b.order;
  }
  if (a.created_at !== b.created_at) {
    return a.created_at.localeCompare(b.created_at);
  }
  return a.contribution_id.localeCompare(b.contribution_id);
}

function isHumanMessageRow(contribution: ThreadContribution): boolean {
  return contribution.kind === "message" && contribution.author.kind === "human";
}

function isSynthesisOrBriefContribution(
  contribution: ThreadContribution,
  turn?: TurnActivityData,
): boolean {
  if (contribution.kind === "synthesis") {
    return true;
  }
  if (Boolean(contribution.linked_briefing_artifact_id)) {
    return true;
  }
  if (
    turn &&
    (turn.thread_summary?.synthesis_contribution_id === contribution.contribution_id ||
      turn.coordinator_synthesis_contribution_id === contribution.contribution_id)
  ) {
    return true;
  }
  return false;
}

function isDeskPrompt(contribution: ThreadContribution | undefined): boolean {
  if (!contribution || !isHumanMessageRow(contribution)) {
    return false;
  }
  return DESK_MENTION_RE.test(contribution.body);
}

function truncateExcerpt(text: string, maxLength = 96): string {
  const trimmed = text.trim();
  if (trimmed.length <= maxLength) {
    return trimmed;
  }
  return `${trimmed.slice(0, maxLength - 1)}…`;
}

function authorSigilText(author: HandoffPrincipalSummary): string {
  const words = author.display_name.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) {
    return "?";
  }
  if (author.kind === "human" && words.length >= 2) {
    return `${words[0]!.slice(0, 1)}${words[1]!.slice(0, 1)}`.toUpperCase();
  }
  return words[0]!.slice(0, 1).toUpperCase();
}

function formatReceiptCost(receipt: InspectorToolReceipt): string {
  const amount = (receipt.cost.estimated_cost_micros / 1_000_000).toFixed(2);
  const currency = receipt.cost.currency || "USD";
  return `${amount} ${currency}`;
}

function renderFormattedText(text: string) {
  const parts = text.split(MENTION_SPLIT_RE);
  if (parts.length <= 1) {
    return text;
  }
  return parts.map((part, index) => {
    if (!part.startsWith("@")) {
      return <Fragment key={index}>{part}</Fragment>;
    }
    const isDesk = part.toLowerCase() === "@desk";
    return (
      <span
        key={index}
        data-mention-token={part}
        style={{
          fontFamily: "var(--nw-font-mono)",
          fontSize: "var(--nw-size-compact)",
          color: isDesk ? "var(--nw-amber)" : "var(--nw-system-blue)",
          border: `1px solid ${isDesk ? "var(--nw-hairline-amber)" : "var(--nw-system-blue-border)"}`,
          padding: "0 4px",
        }}
      >
        {part}
      </span>
    );
  });
}

/**
 * Classifies visible contributions into main-stream items vs. specialist dispatches tucked
 * inside Slack-style collapsed turn threads (`D001`). Synthesis/Brief cards ALWAYS remain
 * inline in main chat; direct 1-on-1 `@BOT` replies also remain inline in main chat.
 */
function partitionCollapsedThreadContributions(
  contributions: readonly ThreadContribution[],
  turns: readonly TurnActivityData[],
  historyVisibleFromSeq = 0,
): PartitionedThreadStream {
  const visibleById = new Map<string, ThreadContribution>();
  for (const item of contributions) {
    if (item.order >= historyVisibleFromSeq) {
      visibleById.set(item.contribution_id, item);
    }
  }

  const turnsByTriggerId = new Map<string, TurnActivityData[]>();
  const turnById = new Map<string, TurnActivityData>();
  const dispatchIdToTurnId = new Map<string, string>();
  for (const turn of turns) {
    turnById.set(turn.turn_id, turn);
    const existing = turnsByTriggerId.get(turn.trigger_contribution_id) ?? [];
    existing.push(turn);
    turnsByTriggerId.set(turn.trigger_contribution_id, existing);

    if (turn.thread_summary) {
      for (const dispatchId of turn.thread_summary.dispatch_contribution_ids) {
        dispatchIdToTurnId.set(dispatchId, turn.turn_id);
      }
    }
  }

  const sorted = [...visibleById.values()].sort(compareFilingOrder);
  const tuckedByTurnId = new Map<string, ThreadContribution[]>();
  const tuckedContributionIds = new Set<string>();
  const mainContributions: ThreadContribution[] = [];

  for (const item of sorted) {
    const summaryTurnId = dispatchIdToTurnId.get(item.contribution_id);
    const directTurn = item.turn_id ? turnById.get(item.turn_id) : undefined;
    const summaryTurn = summaryTurnId ? turnById.get(summaryTurnId) : undefined;
    const associatedTurn = summaryTurn ?? directTurn;

    // Synthesis / inline Brief cards ALWAYS render directly in the main chat stream.
    if (isSynthesisOrBriefContribution(item, associatedTurn)) {
      mainContributions.push(item);
      continue;
    }

    let resolvedTuckTurnId: string | null = null;
    if (summaryTurnId && turnById.has(summaryTurnId)) {
      resolvedTuckTurnId = summaryTurnId;
    } else if (item.in_collapsed_thread) {
      if (item.turn_id && turnById.has(item.turn_id)) {
        resolvedTuckTurnId = item.turn_id;
      } else {
        const triggerCandidate = item.root_contribution_id ?? item.parent_contribution_id;
        const triggerTurns = triggerCandidate ? turnsByTriggerId.get(triggerCandidate) : undefined;
        if (triggerTurns && triggerTurns.length > 0) {
          resolvedTuckTurnId = triggerTurns[0]!.turn_id;
        }
      }
    }

    if (resolvedTuckTurnId !== null) {
      const list = tuckedByTurnId.get(resolvedTuckTurnId) ?? [];
      list.push(item);
      tuckedByTurnId.set(resolvedTuckTurnId, list);
      tuckedContributionIds.add(item.contribution_id);
    } else {
      mainContributions.push(item);
    }
  }

  return {
    visibleById,
    turnById,
    turnsByTriggerId,
    tuckedByTurnId,
    tuckedContributionIds,
    mainContributions,
  };
}

export interface MessageThreadListViewProps extends MessageThreadListProps {
  readonly expandedTurnIds?: ReadonlySet<string>;
  readonly expandedReceiptIds?: ReadonlySet<string>;
  readonly onToggleTurnExpand?: (turnId: string) => void;
  readonly onToggleReceiptExpand?: (receiptKey: string) => void;
  readonly onItemElement?: (contributionId: string) => (element: HTMLElement | null) => void;
  readonly onFocusContribution?: (contributionId: string) => void;
  readonly onItemKeyDown?: (
    contributionId: string,
    orderedIds: readonly string[],
  ) => KeyboardEventHandler<HTMLElement>;
}

export function MessageThreadListView({
  contributions,
  turns = [],
  parentSummariesById = {},
  participantsById,
  briefingsById = {},
  verdictsByArtifactId = {},
  defaultVerdict = null,
  approvalsById = {},
  disclosuresById = {},
  toolReceiptsById = {},
  roomTitle = null,
  highlightedContributionId = null,
  highlightedArtifactId = null,
  historyVisibleFromSeq = 0,
  filterPrincipalIds = [],
  canCancelTurns = true,
  cancellingTurnId = null,
  cancellingRunIds,
  expandedTurnIds,
  expandedReceiptIds,
  onReply,
  onSelectEvidence,
  onStopBranch,
  onCancelTurn,
  onDecideApproval,
  onRefreshApproval,
  onDecideDisclosure,
  onRefreshDisclosure,
  onInspectBriefing,
  onToggleTurnExpand,
  onToggleReceiptExpand,
  onItemElement,
  onFocusContribution,
  onItemKeyDown,
}: MessageThreadListViewProps) {
  const {
    visibleById,
    turnById,
    turnsByTriggerId,
    tuckedByTurnId,
    mainContributions,
  } = partitionCollapsedThreadContributions(contributions, turns, historyVisibleFromSeq);

  const filterSet = new Set(filterPrincipalIds);

  // Group main-stream contributions into one-level threads:
  // Level 0 = root human messages, inline synthesis/Brief cards, and top-level messages.
  // Level 1 = direct non-tucked replies sharing root/trigger in strict filing order.
  const roots: ThreadContribution[] = [];
  const repliesByRoot = new Map<string, ThreadContribution[]>();

  for (const item of mainContributions) {
    const linkedTurn = item.turn_id ? turnById.get(item.turn_id) : undefined;
    if (isSynthesisOrBriefContribution(item, linkedTurn)) {
      roots.push(item);
      continue;
    }

    const candidateRootId =
      item.root_contribution_id ??
      (linkedTurn && linkedTurn.trigger_contribution_id !== item.contribution_id
        ? linkedTurn.root_contribution_id
        : null) ??
      item.parent_contribution_id ??
      null;

    const isReplyUnderVisibleRoot =
      candidateRootId !== null &&
      candidateRootId !== item.contribution_id &&
      visibleById.has(candidateRootId) &&
      mainContributions.some((entry) => entry.contribution_id === candidateRootId);

    if (isReplyUnderVisibleRoot) {
      const list = repliesByRoot.get(candidateRootId) ?? [];
      list.push(item);
      repliesByRoot.set(candidateRootId, list);
    } else {
      roots.push(item);
    }
  }

  const threadGroups: readonly ThreadGroup[] = roots.map((root) => ({
    root,
    replies: (repliesByRoot.get(root.contribution_id) ?? []).sort(compareFilingOrder),
  }));

  const turnMatchesFilter = (turn: TurnActivityData): boolean => {
    if (filterSet.size === 0) {
      return true;
    }
    const tucked = tuckedByTurnId.get(turn.turn_id) ?? [];
    if (tucked.some((entry) => filterSet.has(entry.author.principal_id))) {
      return true;
    }
    if (turn.runs.some((run) => filterSet.has(run.bot_principal_id))) {
      return true;
    }
    if (
      turn.handoffs.some(
        (handoff) =>
          filterSet.has(handoff.requester_principal_id) ||
          filterSet.has(handoff.target_principal_id),
      )
    ) {
      return true;
    }
    return false;
  };

  const filteredGroups = threadGroups
    .map((group) => {
      const visibleReplies =
        filterSet.size === 0
          ? group.replies
          : group.replies.filter((reply) => filterSet.has(reply.author.principal_id));
      const rootTurns = turnsByTriggerId.get(group.root.contribution_id) ?? [];
      const hasMatchingTurn = rootTurns.some(turnMatchesFilter);
      const showRoot =
        filterSet.size === 0 ||
        filterSet.has(group.root.author.principal_id) ||
        visibleReplies.length > 0 ||
        hasMatchingTurn;
      return showRoot ? { group, visibleReplies } : null;
    })
    .filter(
      (entry): entry is { readonly group: ThreadGroup; readonly visibleReplies: readonly ThreadContribution[] } =>
        entry !== null,
    );

  const orderedRenderedIds: string[] = [];
  for (const { group, visibleReplies } of filteredGroups) {
    orderedRenderedIds.push(group.root.contribution_id);
    for (const reply of visibleReplies) {
      orderedRenderedIds.push(reply.contribution_id);
    }
  }

  const focusContribution = (contributionId: string) => {
    onFocusContribution?.(contributionId);
  };

  const registerItemRef = (contributionId: string) =>
    onItemElement ? onItemElement(contributionId) : undefined;

  const handleItemKeyDown = (contributionId: string) =>
    onItemKeyDown ? onItemKeyDown(contributionId, orderedRenderedIds) : undefined;

  const renderParentReference = (item: ThreadContribution) => {
    const parentId = item.parent_contribution_id;
    if (!parentId) {
      return null;
    }

    const summary =
      item.parent_summary ??
      (Object.hasOwn(parentSummariesById, parentId) ? parentSummariesById[parentId] : undefined);
    const visibleParent = visibleById.get(parentId);
    const isRestricted =
      Boolean(summary?.restricted_by_history_boundary) ||
      (!visibleParent && !summary && historyVisibleFromSeq > 0);

    if (isRestricted) {
      return (
        <div
          style={RESTRICTED_PARENT_STYLE}
          data-parent-restricted="true"
          data-parent-contribution-id={parentId}
        >
          In reply to earlier message (restricted by history boundary)
        </div>
      );
    }

    if (!visibleParent) {
      const summaryAuthor = summary?.author?.display_name;
      const summaryExcerpt = summary?.excerpt ? truncateExcerpt(summary.excerpt) : null;
      return (
        <div
          style={RESTRICTED_PARENT_STYLE}
          data-parent-restricted="false"
          data-parent-contribution-id={parentId}
        >
          {summaryAuthor
            ? `In reply to ${summaryAuthor}${summaryExcerpt ? `: ${summaryExcerpt}` : ""}`
            : "In reply to earlier message (not loaded in current view)"}
        </div>
      );
    }

    const parentAuthor = visibleParent.author.display_name;
    const excerpt = truncateExcerpt(
      summary?.excerpt ?? (visibleParent.title || visibleParent.body),
    );

    return (
      <div data-parent-restricted="false" data-parent-contribution-id={parentId}>
        <button
          type="button"
          style={PARENT_LINK_STYLE}
          onClick={() => focusContribution(parentId)}
        >
          In reply to {parentAuthor}: {excerpt}
        </button>
      </div>
    );
  };

  const renderInlineReceipts = (item: ThreadContribution) => {
    const receiptIds = item.linked_tool_call_ids ?? [];
    if (receiptIds.length === 0) {
      return null;
    }
    const receipts = receiptIds
      .map((id) => (Object.hasOwn(toolReceiptsById, id) ? toolReceiptsById[id] : undefined))
      .filter((entry): entry is InspectorToolReceipt => entry !== undefined);
    if (receipts.length === 0) {
      return null;
    }

    return (
      <div style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
        {receipts.map((receipt) => {
          const receiptKey = `${item.contribution_id}:${receipt.tool_call_id}`;
          const isOpen = Boolean(expandedReceiptIds?.has(receiptKey));
          const costDisplay = formatReceiptCost(receipt);
          return (
            <div key={receipt.tool_call_id} data-inline-receipt-id={receipt.tool_call_id}>
              <button
                type="button"
                aria-expanded={isOpen}
                style={RECEIPT_BUTTON_STYLE}
                onClick={() => onToggleReceiptExpand?.(receiptKey)}
              >
                <span style={{ display: "inline-flex", flexWrap: "wrap", gap: "8px" }}>
                  <span style={{ color: "var(--nw-dim)" }}>RECEIPT</span>
                  <span style={{ color: "var(--nw-bone)", overflowWrap: "anywhere" }}>
                    {receipt.tool_id}
                  </span>
                  <span
                    style={{
                      color:
                        receipt.status === "completed"
                          ? "var(--nw-positive-green)"
                          : "var(--nw-amber)",
                      textTransform: "uppercase",
                    }}
                  >
                    {receipt.status}
                  </span>
                  <span style={{ color: "var(--nw-dim)" }}>
                    {costDisplay} · {receipt.cost.duration_ms}ms
                  </span>
                </span>
                <span aria-hidden="true" style={{ color: "var(--nw-dim)" }}>
                  {isOpen ? "−" : "+"}
                </span>
              </button>
              {isOpen ? (
                <dl style={RECEIPT_DL_STYLE}>
                  <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Isolation</dt>
                  <dd style={{ margin: 0, color: "var(--nw-bone-2)", overflowWrap: "anywhere" }}>
                    {receipt.isolation.backend} · {receipt.isolation.network_egress} · read-only root
                  </dd>
                  <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Safe Args</dt>
                  <dd style={{ margin: 0, color: "var(--nw-bone-2)", overflowWrap: "anywhere" }}>
                    {receipt.safe_input_summary}
                  </dd>
                  <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Digest</dt>
                  <dd style={{ margin: 0, color: "var(--nw-bone-2)", overflowWrap: "anywhere" }}>
                    {receipt.canonical_args_digest}
                  </dd>
                  <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Cost</dt>
                  <dd style={{ margin: 0, color: "var(--nw-bone-2)" }}>{costDisplay}</dd>
                </dl>
              ) : null}
            </div>
          );
        })}
      </div>
    );
  };

  const renderInlineApprovalsAndDisclosures = (item: ThreadContribution) => {
    const approvalIds = item.linked_approval_ids ?? [];
    const disclosureIds = item.linked_disclosure_ids ?? [];
    const approvals = approvalIds
      .map((id) => (Object.hasOwn(approvalsById, id) ? approvalsById[id] : undefined))
      .filter((entry): entry is CardApprovalRequestSummary => entry !== undefined);
    const disclosures = disclosureIds
      .map((id) => (Object.hasOwn(disclosuresById, id) ? disclosuresById[id] : undefined))
      .filter((entry): entry is CardDisclosureProposal => entry !== undefined);

    if (approvals.length === 0 && disclosures.length === 0) {
      return null;
    }

    return (
      <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)" }}>
        {approvals.map((approval) => (
          <ToolApprovalCard
            key={approval.approval_id}
            approval={approval}
            roomTitle={roomTitle}
            onDecide={onDecideApproval}
            onRefreshState={onRefreshApproval}
          />
        ))}
        {disclosures.map((proposal) => (
          <DisclosureApprovalCard
            key={proposal.disclosure_id}
            proposal={proposal}
            destinationRoomTitle={roomTitle}
            onDecide={onDecideDisclosure}
            onRefreshState={onRefreshDisclosure}
          />
        ))}
      </div>
    );
  };

  const renderInlineBriefCard = (item: ThreadContribution, brief: InspectorBriefingData) => {
    const headingId = `thread-item-${item.contribution_id}`;
    const isPinned = Boolean(item.pinned_in_room || item.pinned_by_me);
    const isHighlighted =
      highlightedContributionId === item.contribution_id ||
      highlightedArtifactId === brief.artifact_id;
    const verdict =
      (Object.hasOwn(verdictsByArtifactId, brief.artifact_id)
        ? verdictsByArtifactId[brief.artifact_id]
        : undefined) ?? defaultVerdict;
    const allEvidenceIds = Array.from(new Set([...brief.evidence_ids, ...item.evidence_ids]));

    return (
      <article
        ref={registerItemRef(item.contribution_id)}
        tabIndex={0}
        aria-labelledby={headingId}
        data-contribution-id={item.contribution_id}
        data-row-kind="brief-artifact"
        data-contribution-kind={item.kind}
        data-briefing-artifact-id={brief.artifact_id}
        data-pinned={isPinned ? "true" : "false"}
        data-highlighted={isHighlighted ? "true" : "false"}
        data-reply-level={0}
        style={
          isHighlighted
            ? { ...BRIEF_TURN_CARD_STYLE, ...HIGHLIGHT_OUTLINE_STYLE }
            : BRIEF_TURN_CARD_STYLE
        }
        onKeyDown={handleItemKeyDown(item.contribution_id)}
      >
        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: "8px",
            borderBottom: "1px solid var(--nw-hairline)",
            paddingBottom: "6px",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
            <span style={{ ...SIGIL_STYLE, borderColor: "var(--nw-hairline-amber)", color: "var(--nw-amber)" }} aria-hidden="true">
              {authorSigilText(item.author)}
            </span>
            <span
              style={{
                fontWeight: 600,
                color: "var(--nw-amber)",
                fontSize: "var(--nw-size-compact)",
              }}
            >
              {item.author.display_name}
            </span>
            <span
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                letterSpacing: "0.08em",
                textTransform: "uppercase",
                color: "var(--nw-amber)",
              }}
            >
              {isPinned ? "BRIEF ARTIFACT · PINNED" : "BRIEF ARTIFACT"}
            </span>
            <span
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                color: "var(--nw-dim)",
              }}
            >
              BRIEF v{brief.version}
              {verdict ? ` · ${verdict.confidence_label}` : ""}
            </span>
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
            <span
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                color: "var(--nw-dim)",
              }}
            >
              {formatUtcTimestamp(brief.created_at || item.created_at)}
            </span>
            {onInspectBriefing ? (
              <button
                type="button"
                style={ACTION_BUTTON_STYLE}
                onClick={() => onInspectBriefing(brief.artifact_id)}
              >
                Inspect brief
              </button>
            ) : null}
            {onReply ? (
              <button
                type="button"
                style={ACTION_BUTTON_STYLE}
                onClick={() => onReply(item)}
              >
                Reply
              </button>
            ) : null}
          </div>
        </div>

        <h3
          id={headingId}
          style={{
            margin: 0,
            fontFamily: "var(--nw-font-editorial)",
            fontSize: "var(--nw-size-question)",
            fontWeight: 600,
            color: "var(--nw-bone)",
          }}
        >
          {brief.title}
        </h3>

        <p
          style={{
            margin: 0,
            fontFamily: "var(--nw-font-editorial)",
            fontSize: "var(--nw-size-body)",
            lineHeight: 1.55,
            color: "var(--nw-bone-2)",
          }}
        >
          {brief.lede}
        </p>

        {verdict ? (
          <div className="tq-verdict-box" data-testid={`inline-brief-verdict-${brief.artifact_id}`}>
            <div className="tq-verdict-grid">
              <div className="tq-verdict-cell">
                <span className="tq-verdict-label">Stance</span>
                <span className="tq-verdict-value tq-verdict-value--amber">
                  {verdict.stance_label ?? verdict.verdict}
                </span>
              </div>
              {verdict.move_summary ? (
                <div className="tq-verdict-cell">
                  <span className="tq-verdict-label">The Move</span>
                  <span className="tq-verdict-value">{verdict.move_summary}</span>
                </div>
              ) : null}
              {verdict.window_label ? (
                <div className="tq-verdict-cell">
                  <span className="tq-verdict-label">Window</span>
                  <span className="tq-verdict-value">{verdict.window_label}</span>
                </div>
              ) : (
                <div className="tq-verdict-cell">
                  <span className="tq-verdict-label">Confidence</span>
                  <span className="tq-verdict-value">{verdict.confidence_label}</span>
                </div>
              )}
            </div>

            {verdict.dissent.length > 0 ? (
              <ul className="tq-dissent-list" aria-label="Brief dissent">
                {verdict.dissent.map((entry) => (
                  <li key={entry.dissent_id} className="tq-dissent-item">
                    <div className="tq-dissent-head">
                      <span className="tq-dissent-badge">DISSENT</span>
                      <strong>{entry.contributor.display_name}</strong>
                      <span className="tq-meta-line">{entry.label}</span>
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

        {allEvidenceIds.length > 0 ? (
          <div style={{ display: "flex", flexWrap: "wrap", gap: "6px" }}>
            {allEvidenceIds.map((evidenceId) =>
              onSelectEvidence ? (
                <button
                  key={evidenceId}
                  type="button"
                  style={ACTION_BUTTON_STYLE}
                  onClick={() => onSelectEvidence(evidenceId, item.contribution_id)}
                >
                  Evidence: {evidenceId}
                </button>
              ) : (
                <span
                  key={evidenceId}
                  style={{
                    fontFamily: "var(--nw-font-mono)",
                    fontSize: "var(--nw-size-label)",
                    color: "var(--nw-amber-dim)",
                  }}
                >
                  Evidence: {evidenceId}
                </span>
              ),
            )}
          </div>
        ) : null}
      </article>
    );
  };

  const renderContributionItem = (
    item: ThreadContribution,
    level: 0 | 1,
    options?: { readonly insideCollapsedThread?: boolean },
  ) => {
    const isHuman = isHumanMessageRow(item);
    const isDissent = Boolean(item.dissent || item.stance === "challenges");
    const headingId = `thread-item-${item.contribution_id}`;
    const isHighlighted = highlightedContributionId === item.contribution_id;

    if (
      item.linked_briefing_artifact_id &&
      Object.hasOwn(briefingsById, item.linked_briefing_artifact_id)
    ) {
      const linkedBrief = briefingsById[item.linked_briefing_artifact_id]!;
      return renderInlineBriefCard(item, linkedBrief);
    }

    if (isHuman) {
      return (
        <article
          ref={registerItemRef(item.contribution_id)}
          tabIndex={0}
          aria-labelledby={headingId}
          data-contribution-id={item.contribution_id}
          data-row-kind="human-message"
          data-reply-level={level}
          data-highlighted={isHighlighted ? "true" : "false"}
          style={
            isHighlighted
              ? { ...HUMAN_ROW_STYLE, ...HIGHLIGHT_OUTLINE_STYLE }
              : HUMAN_ROW_STYLE
          }
          onKeyDown={handleItemKeyDown(item.contribution_id)}
        >
          {renderParentReference(item)}
          <div
            style={{
              display: "flex",
              flexWrap: "wrap",
              alignItems: "center",
              justifyContent: "space-between",
              gap: "8px",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
              <span style={SIGIL_STYLE} aria-hidden="true">
                {authorSigilText(item.author)}
              </span>
              <span
                id={headingId}
                style={{ fontWeight: 600, fontSize: "var(--nw-size-compact)", color: "var(--nw-bone)" }}
              >
                {item.author.display_name}
              </span>
              {item.author.handle ? (
                <span
                  style={{
                    fontFamily: "var(--nw-font-mono)",
                    fontSize: "var(--nw-size-label)",
                    color: "var(--nw-dim)",
                  }}
                >
                  {item.author.handle}
                </span>
              ) : null}
              <span
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-micro)",
                }}
              >
                {formatUtcTimestamp(item.created_at)}
              </span>
            </div>
            {onReply ? (
              <button
                type="button"
                style={ACTION_BUTTON_STYLE}
                onClick={() => onReply(item)}
              >
                Reply
              </button>
            ) : null}
          </div>
          <p
            style={{
              margin: 0,
              fontSize: "var(--nw-size-body)",
              color: "var(--nw-bone-2)",
            }}
          >
            {renderFormattedText(item.body)}
          </p>
        </article>
      );
    }

    const baseCardStyle = isDissent ? DISSENT_CARD_STYLE : DISPATCH_CARD_STYLE;

    return (
      <article
        ref={registerItemRef(item.contribution_id)}
        tabIndex={0}
        aria-labelledby={headingId}
        data-contribution-id={item.contribution_id}
        data-row-kind="bot-dispatch"
        data-contribution-kind={item.kind}
        data-reply-level={level}
        data-dissent={isDissent ? "true" : "false"}
        data-in-collapsed-thread={options?.insideCollapsedThread ? "true" : "false"}
        data-highlighted={isHighlighted ? "true" : "false"}
        style={
          isHighlighted
            ? { ...baseCardStyle, ...HIGHLIGHT_OUTLINE_STYLE }
            : baseCardStyle
        }
        onKeyDown={handleItemKeyDown(item.contribution_id)}
      >
        {renderParentReference(item)}
        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: "8px",
            borderBottom: "1px solid var(--nw-hairline)",
            paddingBottom: "6px",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
            <span
              style={
                isDissent
                  ? {
                      ...SIGIL_STYLE,
                      color: "var(--nw-dissent-red)",
                      borderColor: "var(--nw-dissent-border)",
                    }
                  : SIGIL_STYLE
              }
              aria-hidden="true"
            >
              {authorSigilText(item.author)}
            </span>
            <span
              style={{
                fontWeight: 600,
                color: "var(--nw-bone)",
                fontSize: "var(--nw-size-compact)",
              }}
            >
              {item.author.display_name}
            </span>
            {item.author.handle ? (
              <span
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-amber)",
                }}
              >
                {item.author.handle}
              </span>
            ) : null}
            <span
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                textTransform: "uppercase",
                color: "var(--nw-dim)",
              }}
            >
              {item.kind}
            </span>
            {isDissent ? (
              <span
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  textTransform: "uppercase",
                  color: "var(--nw-dissent-red)",
                  border: "1px solid var(--nw-dissent-red)",
                  padding: "1px 6px",
                }}
              >
                DISSENT
              </span>
            ) : null}
            {item.stance ? (
              <span
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-micro)",
                }}
              >
                {item.stance}
              </span>
            ) : null}
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
            {item.latency_display ? (
              <span
                style={{
                  fontFamily: "var(--nw-font-mono)",
                  fontSize: "var(--nw-size-label)",
                  color: "var(--nw-micro)",
                }}
              >
                {item.latency_display}
              </span>
            ) : null}
            <span
              style={{
                fontFamily: "var(--nw-font-mono)",
                fontSize: "var(--nw-size-label)",
                color: "var(--nw-dim)",
              }}
            >
              {formatUtcTimestamp(item.created_at)}
            </span>
            {onReply ? (
              <button
                type="button"
                style={ACTION_BUTTON_STYLE}
                onClick={() => onReply(item)}
              >
                Reply
              </button>
            ) : null}
          </div>
        </div>

        <h3
          id={headingId}
          style={{
            margin: 0,
            fontFamily: "var(--nw-font-editorial)",
            fontSize: "var(--nw-size-dispatch-head)",
            color: "var(--nw-bone)",
          }}
        >
          {item.title}
        </h3>

        {item.summary && item.summary !== item.body ? (
          <p
            style={{
              margin: 0,
              fontSize: "var(--nw-size-note)",
              color: "var(--nw-dim)",
            }}
          >
            {item.summary}
          </p>
        ) : null}

        <p
          style={{
            margin: 0,
            fontFamily: "var(--nw-font-editorial)",
            fontSize: "var(--nw-size-body)",
            color: "var(--nw-bone-2)",
          }}
        >
          {renderFormattedText(item.body)}
        </p>

        {renderInlineApprovalsAndDisclosures(item)}
        {renderInlineReceipts(item)}

        {item.evidence_ids.length > 0 ? (
          <div style={{ display: "flex", flexWrap: "wrap", gap: "6px" }}>
            {item.evidence_ids.map((evidenceId) =>
              onSelectEvidence ? (
                <button
                  key={evidenceId}
                  type="button"
                  style={ACTION_BUTTON_STYLE}
                  onClick={() => onSelectEvidence(evidenceId, item.contribution_id)}
                >
                  Evidence: {evidenceId}
                </button>
              ) : (
                <span
                  key={evidenceId}
                  style={{
                    fontFamily: "var(--nw-font-mono)",
                    fontSize: "var(--nw-size-label)",
                    color: "var(--nw-amber-dim)",
                  }}
                >
                  Evidence: {evidenceId}
                </span>
              ),
            )}
          </div>
        ) : null}

        {item.handoff ? (
          <HandoffCard
            handoff={item.handoff}
            idPrefix={`contrib-${item.contribution_id}`}
            participantsById={participantsById}
            onSelectMessage={focusContribution}
            onSelectResult={focusContribution}
          />
        ) : null}
      </article>
    );
  };

  const renderTurnBar = (turn: TurnActivityData, triggerContribution: ThreadContribution) => {
    const tuckedItems = tuckedByTurnId.get(turn.turn_id) ?? [];
    const visibleTuckedItems =
      filterSet.size === 0
        ? tuckedItems
        : tuckedItems.filter((entry) => filterSet.has(entry.author.principal_id));
    const isCollapsible =
      Boolean(turn.thread_summary) ||
      tuckedItems.length > 0 ||
      isDeskPrompt(triggerContribution);

    if (!isCollapsible) {
      return (
        <TurnActivityBar
          key={turn.turn_id}
          turn={turn}
          canCancel={canCancelTurns}
          cancellingTurnId={cancellingTurnId}
          cancellingRunIds={cancellingRunIds}
          onStopBranch={onStopBranch}
          onCancelTurn={onCancelTurn}
          showHandoffs={true}
          participantsById={participantsById}
          onSelectMessage={focusContribution}
          onSelectResult={focusContribution}
        />
      );
    }

    // Build chronological entries inside the expanded amber-rail thread:
    // tucked specialist dispatches + turn-level handoffs not already attached to a tucked contribution.
    const attachedHandoffIds = new Set<string>();
    for (const entry of visibleTuckedItems) {
      if (entry.handoff) {
        attachedHandoffIds.add(entry.handoff.handoff_id);
      }
    }
    const standaloneHandoffs = turn.handoffs.filter(
      (handoff) => !attachedHandoffIds.has(handoff.handoff_id),
    );

    type ThreadEntry =
      | { readonly kind: "contribution"; readonly created_at: string; readonly tieOrder: number; readonly item: ThreadContribution }
      | { readonly kind: "handoff"; readonly created_at: string; readonly tieOrder: number; readonly handoff: HandoffCardData };

    const timeline: ThreadEntry[] = [
      ...visibleTuckedItems.map((item, idx) => ({
        kind: "contribution" as const,
        created_at: item.created_at,
        tieOrder: idx * 2,
        item,
      })),
      ...standaloneHandoffs.map((handoff, idx) => ({
        kind: "handoff" as const,
        created_at: handoff.created_at,
        tieOrder: idx * 2 + 1,
        handoff,
      })),
    ].sort((a, b) => {
      if (a.created_at !== b.created_at) {
        return a.created_at.localeCompare(b.created_at);
      }
      return a.tieOrder - b.tieOrder;
    });

    const threadDissentCount = tuckedItems.filter((entry) =>
      Boolean(entry.dissent || entry.stance === "challenges"),
    ).length;

    const threadContent =
      timeline.length > 0 ? (
        <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)" }}>
          {timeline.map((entry) =>
            entry.kind === "contribution" ? (
              <div key={entry.item.contribution_id}>
                {renderContributionItem(entry.item, 1, { insideCollapsedThread: true })}
              </div>
            ) : (
              <HandoffCard
                key={entry.handoff.handoff_id}
                handoff={entry.handoff}
                maxHandoffHops={turn.budget_usage.max_handoff_hops}
                idPrefix={`turn-${turn.turn_id}`}
                participantsById={participantsById}
                onSelectMessage={focusContribution}
                onSelectResult={focusContribution}
              />
            ),
          )}
        </div>
      ) : null;

    return (
      <TurnActivityBar
        key={turn.turn_id}
        turn={turn}
        canCancel={canCancelTurns}
        cancellingTurnId={cancellingTurnId}
        cancellingRunIds={cancellingRunIds}
        onStopBranch={onStopBranch}
        onCancelTurn={onCancelTurn}
        showHandoffs={false}
        participantsById={participantsById}
        onSelectMessage={focusContribution}
        onSelectResult={focusContribution}
        collapsible={true}
        expanded={expandedTurnIds ? expandedTurnIds.has(turn.turn_id) : undefined}
        onToggleExpand={onToggleTurnExpand}
        threadContent={threadContent}
        threadReplyCount={tuckedItems.length}
        threadDissentCount={threadDissentCount}
      />
    );
  };

  return (
    <section aria-label="Room message threads" style={LIST_CONTAINER_STYLE}>
      {filterSet.size > 0 ? (
        <div
          role="status"
          style={{
            fontFamily: "var(--nw-font-mono)",
            fontSize: "var(--nw-size-label)",
            color: "var(--nw-amber)",
            border: "1px solid var(--nw-hairline-amber)",
            padding: "4px 8px",
          }}
        >
          Display filter active (presentation only — does not change audience or execution)
        </div>
      ) : null}

      {filteredGroups.length === 0 ? (
        <p style={{ margin: 0, color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
          No visible messages in this room yet.
        </p>
      ) : (
        filteredGroups.map(({ group, visibleReplies }) => {
          const linkedTurns = turnsByTriggerId.get(group.root.contribution_id) ?? [];

          return (
            <div
              key={group.root.contribution_id}
              style={GROUP_STYLE}
              data-thread-root={group.root.contribution_id}
            >
              {renderContributionItem(group.root, 0)}

              {linkedTurns.map((turn) => renderTurnBar(turn, group.root))}

              {visibleReplies.length > 0 ? (
                <ol
                  style={REPLY_LIST_STYLE}
                  aria-label={`Replies to ${group.root.author.display_name}`}
                  data-reply-list-level="1"
                >
                  {visibleReplies.map((reply) => {
                    const replyTurns = turnsByTriggerId.get(reply.contribution_id) ?? [];
                    return (
                      <li
                        key={reply.contribution_id}
                        style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)" }}
                      >
                        {renderContributionItem(reply, 1)}
                        {replyTurns.map((turn) => renderTurnBar(turn, reply))}
                      </li>
                    );
                  })}
                </ol>
              ) : null}
            </div>
          );
        })
      )}
    </section>
  );
}

export function MessageThreadList(props: MessageThreadListProps) {
  const itemRefs = useRef<Map<string, HTMLElement>>(new Map());
  // D001: Specialist threads start collapsed by default and preserve manual expand toggles across updates.
  const [expandedTurnIds, setExpandedTurnIds] = useState<ReadonlySet<string>>(() => new Set());
  const [expandedReceiptIds, setExpandedReceiptIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  );

  const handleToggleTurnExpand = useCallback((turnId: string) => {
    setExpandedTurnIds((prev) => {
      const next = new Set(prev);
      if (next.has(turnId)) {
        next.delete(turnId);
      } else {
        next.add(turnId);
      }
      return next;
    });
  }, []);

  const handleToggleReceiptExpand = useCallback((receiptKey: string) => {
    setExpandedReceiptIds((prev) => {
      const next = new Set(prev);
      if (next.has(receiptKey)) {
        next.delete(receiptKey);
      } else {
        next.add(receiptKey);
      }
      return next;
    });
  }, []);

  const handleItemElement = useCallback(
    (contributionId: string) => (element: HTMLElement | null) => {
      if (element) {
        itemRefs.current.set(contributionId, element);
      } else {
        itemRefs.current.delete(contributionId);
      }
    },
    [],
  );

  const handleFocusContribution = useCallback((contributionId: string) => {
    itemRefs.current.get(contributionId)?.focus();
  }, []);

  const handleItemKeyDown = useCallback(
    (contributionId: string, orderedIds: readonly string[]) =>
      (event: KeyboardEvent<HTMLElement>) => {
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp") {
          return;
        }
        const index = orderedIds.indexOf(contributionId);
        if (index < 0) {
          return;
        }
        const nextIndex = event.key === "ArrowDown" ? index + 1 : index - 1;
        const nextId = orderedIds[nextIndex];
        if (nextId) {
          event.preventDefault();
          itemRefs.current.get(nextId)?.focus();
        }
      },
    [],
  );

  return (
    <MessageThreadListView
      {...props}
      expandedTurnIds={expandedTurnIds}
      expandedReceiptIds={expandedReceiptIds}
      onToggleTurnExpand={handleToggleTurnExpand}
      onToggleReceiptExpand={handleToggleReceiptExpand}
      onItemElement={handleItemElement}
      onFocusContribution={handleFocusContribution}
      onItemKeyDown={handleItemKeyDown}
    />
  );
}
